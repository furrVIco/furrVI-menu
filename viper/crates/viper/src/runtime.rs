//! The dispatcher behind the hook. VIper hooks the game's cheat-input handler to run trainer
//! actions: on the first call it sets up, then on every call it reads the keyboard, detects hotkey
//! presses and runs the actions they are bound to, before the handler itself runs.
//!
//! **Threads.** The game runs the cheat-input handler as a job on any of its worker threads (about
//! eight; measured in the game), about 30 times a second in all. Engine calls are made on one of
//! them at a time, the *home* thread: presses seen on other threads are queued and run on its next
//! call. When the home thread hasn't called for [`HOME_STALE_MS`], the next thread to call becomes
//! home, so presses don't wait while the game schedules the job elsewhere. A queued press is dropped
//! only if no thread calls for [`QUEUED_PRESS_MAX_AGE_MS`] (e.g. while the game loads).

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{RefCell, UnsafeCell};
use core::sync::atomic::{AtomicBool, Ordering};

use viper_rt::config::{Config, Settings};
use viper_rt::keys::{self, Hotkeys, Key, KeyPresses, KeyState};
use viper_rt::legacy_ui;
use viper_rt::layout::Link;
use viper_rt::{link, log, sys};

use crate::events::{Args, ExportError, ExportInfo, Export, GameEvent, ModEvent};
use crate::game::State;
use viper_rt::bus;
use crate::menu::{Event, Input, Menu, MenuHandler, Row, RowKind, View};
use crate::{Error, Game, Mod};

/// The menu movie (see `menu/Menu.hx`).
static MENU_MOVIE: &[u8] = include_bytes!("../menu/menu.gfx");

const CONFIG_FILE: &str = "viper.toml";
const LOG_FILE: &str = "viper.log";
const MAX_CONFIG_FILE: usize = 64 * 1024;
/// A press queued on another thread is dropped if the home thread doesn't come by within this.
pub const QUEUED_PRESS_MAX_AGE_MS: u64 = 2000;
/// How many home-thread moves get a log line.
const HOME_MOVES_LOGGED: u32 = 5;
/// If the home thread hasn't called for this long, the next thread to call becomes home.
pub const HOME_STALE_MS: u64 = 500;
/// How many distinct foreign thread ids get a log line.
const FOREIGN_THREADS_LOGGED: usize = 8;

/// Which calls may touch the engine: only those on the home thread.
pub(crate) struct ThreadGate {
    home: u32,
    /// When the home thread last called.
    home_seen: u64,
    /// How many times the home thread moved (for the log).
    pub(crate) moves: u32,
    /// `(action, pressed at ms)` seen on other threads.
    queued: Vec<(usize, u64)>,
    foreign_seen: Vec<u32>,
}

/// What a call should do.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Admit {
    /// On the home thread: run these actions (queued ones first) and service pending work.
    Run(Vec<usize>),
    /// On another thread: don't touch the engine. `new_thread` is set the first time a thread id is
    /// seen (up to a limit), for the log.
    Defer { new_thread: bool },
}

impl ThreadGate {
    pub(crate) fn new(home: u32) -> Self {
        Self {
            home,
            home_seen: 0,
            moves: 0,
            queued: Vec::new(),
            foreign_seen: Vec::new(),
        }
    }

    pub(crate) fn admit(&mut self, thread: u32, now: u64, fired: Vec<usize>) -> (Admit, usize) {
        let mut dropped = 0;
        if thread != self.home && now.saturating_sub(self.home_seen) > HOME_STALE_MS {
            // The game stopped running the handler on the home thread (it schedules the job on any
            // worker): this thread takes over, so presses don't wait.
            self.home = thread;
            self.moves += 1;
        }
        if thread == self.home {
            self.home_seen = now;
        }
        if thread != self.home {
            for i in fired {
                if !self.queued.iter().any(|&(q, _)| q == i) {
                    self.queued.push((i, now));
                }
            }
            let new_thread = !self.foreign_seen.contains(&thread) && self.foreign_seen.len() < FOREIGN_THREADS_LOGGED;
            if new_thread {
                self.foreign_seen.push(thread);
            }
            return (Admit::Defer { new_thread }, dropped);
        }
        let mut run = Vec::new();
        for (i, at) in self.queued.drain(..) {
            if now.saturating_sub(at) > QUEUED_PRESS_MAX_AGE_MS {
                dropped += 1;
            } else if !run.contains(&i) {
                run.push(i);
            }
        }
        for i in fired {
            if !run.contains(&i) {
                run.push(i);
            }
        }
        (Admit::Run(run), dropped)
    }
}

struct Runtime {
    m: Mod,
    handlers: crate::events::Handlers,
    watcher: crate::events::Watcher,
    hotkeys: Hotkeys,
    settings: Settings,
    gate: ThreadGate,
    state: RefCell<State>,
    /// Actions waiting for a model: `(action index, first attempt ms)`.
    retries: Vec<(usize, u64)>,
    /// The mod's start hooks, until the player is first in the game.
    on_start: Vec<crate::registry::StartFn>,
    menu: Option<MenuRuntime>,
    images: ImageRuntime,
    overlay: OverlayRuntime,
}

enum Phase {
    Uninit,
    Running(Box<Runtime>),
    Off,
}

/// Only touched inside the hook, by one thread at a time: `BUSY` keeps out concurrent and
/// re-entrant calls (its acquire/release orders the accesses).
struct MainThread(UnsafeCell<Phase>);
unsafe impl Sync for MainThread {}

static PHASE: MainThread = MainThread(UnsafeCell::new(Phase::Uninit));
static BUSY: AtomicBool = AtomicBool::new(false);

/// The mod's exports. Reached only with `BUSY` held: from the mod's own calls (inside `dispatch`)
/// or from another mod's call ([`bus_call`] takes `BUSY`). An export runs with its closure taken
/// out, so a call back into it is refused instead of re-entering it.
struct ExportTable(UnsafeCell<Vec<Export>>);
unsafe impl Sync for ExportTable {}
static EXPORTS: ExportTable = ExportTable(UnsafeCell::new(Vec::new()));

/// Runs this mod's export `name` (the caller holds `BUSY`).
pub(crate) fn run_export(g: &Game<'_>, name: &str, args: &Args) -> Result<Args, ExportError> {
    // SAFETY: BUSY is held (see `EXPORTS`); no reference into the table is kept across the call.
    let run = unsafe {
        let t = &mut *EXPORTS.0.get();
        let e = t.iter_mut().find(|e| e.name == name).ok_or(ExportError::Missing)?;
        e.run.take().ok_or(ExportError::Running)?
    };
    let mut run = run;
    let from = g.state.borrow().profiler.actions.then(crate::profile::now_us);
    let r = run(g, args);
    if let Some(t) = from {
        let us = crate::profile::now_us().saturating_sub(t);
        g.state.borrow_mut().profiler.add(&alloc::format!("command:{name}"), us);
    }
    // SAFETY: as above.
    unsafe {
        if let Some(e) = (*EXPORTS.0.get()).iter_mut().find(|e| e.name == name) {
            e.run = Some(run);
        }
    }
    r.map_err(|e| ExportError::Failed(alloc::format!("{e}")))
}

/// This mod's exports, listed as the bus lists them (for a mod without a bus).
pub(crate) fn local_exports(module: &str) -> Vec<ExportInfo> {
    // SAFETY: BUSY is held by the caller (inside an action).
    unsafe { &*EXPORTS.0.get() }
        .iter()
        .map(|e| ExportInfo {
            module: module.into(),
            kind: e.kind,
            name: e.name.clone(),
            help: e.help.clone(),
            running: true,
        })
        .collect()
}

/// This mod's entry on the bus: another mod calls one of our exports (see `viper_rt::bus::CallFn`).
unsafe extern "C" fn bus_call(_kind: u32, name: *const u8, name_len: usize, args: *const u8, args_len: usize, out: *mut u8, out_cap: usize, out_len: *mut usize) -> i32 {
    *out_len = 0;
    if BUSY.swap(true, Ordering::Acquire) {
        return bus::CALL_BUSY; // running on another thread now, or this is a call back into us
    }
    let code = (|| {
        let Phase::Running(rt) = &*PHASE.0.get() else { return (bus::CALL_NOT_RUNNING, Vec::new()) };
        let Ok(name) = core::str::from_utf8(core::slice::from_raw_parts(name, name_len)) else { return (bus::CALL_NO_EXPORT, Vec::new()) };
        let Some(args) = Args::decode(core::slice::from_raw_parts(args, args_len)) else { return (bus::CALL_BAD_ARGS, Vec::new()) };
        if rt.state.try_borrow_mut().is_err() {
            return (bus::CALL_BUSY, Vec::new());
        }
        let game = Game::new(&rt.state, sys::now_ms());
        match run_export(&game, name, &args) {
            Ok(r) => (bus::CALL_OK, r.encode()),
            Err(ExportError::Missing) => (bus::CALL_NO_EXPORT, Vec::new()),
            Err(ExportError::Running) => (bus::CALL_BUSY, Vec::new()),
            Err(ExportError::Failed(m)) => (bus::CALL_FAILED, m.into_bytes()),
        }
    })();
    BUSY.store(false, Ordering::Release);
    let (code, bytes) = code;
    if bytes.len() > out_cap {
        if code == bus::CALL_FAILED {
            let n = out_cap.min(bytes.len());
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), out, n);
            *out_len = n;
            return code;
        }
        return bus::CALL_TOO_LARGE;
    }
    core::ptr::copy_nonoverlapping(bytes.as_ptr(), out, bytes.len());
    *out_len = bytes.len();
    code
}

/// Actions asked for by name from outside the mod ([`queue_action`]), run on the home thread.
static NAMED: sys::Mutex<Vec<String>> = sys::Mutex::new(Vec::new());
/// Set when [`NAMED`] may hold something, so the hook doesn't take the lock on every call.
static NAMED_ANY: AtomicBool = AtomicBool::new(false);

/// Queues one of the mod's actions by name; it runs on the next hook call on the home thread, as
/// if its hotkey had been pressed (its errors go to the mod's log). The exported
/// `viper_queue_action` calls this. Returns 0 when queued, -1 for a name the mod didn't register,
/// -2 when the mod isn't running (not linked, or `viper.enabled = false`), -3 before the mod's
/// first hook call (nothing set up yet: try again later), -4 for a name that isn't UTF-8.
pub fn queue_action(name: &[u8]) -> i32 {
    let Ok(name) = core::str::from_utf8(name) else { return -4 };
    if !link::is_linked() {
        return -3; // also: no imports yet, so not even the lock below can be taken
    }
    if !BUSY.swap(true, Ordering::Acquire) {
        // SAFETY: BUSY is held.
        let known = match unsafe { &*PHASE.0.get() } {
            Phase::Uninit => Err(-3),
            Phase::Off => Err(-2),
            Phase::Running(rt) => Ok(rt.m.actions.iter().any(|a| a.name == name)),
        };
        BUSY.store(false, Ordering::Release);
        match known {
            Err(code) => return code,
            Ok(false) => return -1,
            Ok(true) => {}
        }
    }
    // Called from inside the hook (BUSY was taken): queue it, the name is checked when it runs.
    NAMED.lock().push(name.into());
    NAMED_ANY.store(true, Ordering::Release);
    0
}

/// Entry from the hook. `register` is the mod's registration function.
///
/// # Safety
/// `link` must be the mod's exported link block; call only from the hook entry.
/// The launcher gate at the game's entry point (see `viper_rt::sys::gate`).
///
/// # Safety
/// `link` must point at the mod's own link block.
pub unsafe fn gate(link: *const Link) {
    link::install(link);
    if link::is_linked() {
        sys::gate();
    }
}

pub unsafe fn dispatch(link: *const Link, register: fn(&mut Mod), name: &str, version: &str) {
    if BUSY.swap(true, Ordering::Acquire) {
        return; // another thread is inside, or re-entered from inside an action
    }
    let phase = &mut *PHASE.0.get();
    match phase {
        Phase::Uninit => {
            link::install(link);
            *phase = init(register, name, version);
        }
        Phase::Running(rt) => rt.step(sys::now_ms()),
        Phase::Off => {}
    }
    BUSY.store(false, Ordering::Release);
}

fn init(register: fn(&mut Mod), name: &str, version: &str) -> Phase {
    if !link::is_linked() {
        // A mod image that was never patched in: stay out of the way.
        return Phase::Off;
    }
    let mut problems: Vec<String> = Vec::new();
    let (mut cfg, p) = Config::parse(core::str::from_utf8(link::config_text()).unwrap_or(""));
    problems.extend(p.iter().map(|p| alloc::format!("embedded config {p}")));
    let dir = sys::exe_dir();
    let file = sys::read_file(&sys::WidePath::join(&[&dir], CONFIG_FILE), MAX_CONFIG_FILE);
    if let Some(text) = &file {
        let (c, p) = Config::parse(&String::from_utf8_lossy(text));
        problems.extend(p.iter().map(|p| alloc::format!("{CONFIG_FILE} {p}")));
        cfg.merge(c);
    }
    let (settings, bad) = Settings::from_config(&cfg);
    problems.extend(bad);
    // One of several mods: each logs to its own file, `mods\<name>.log`.
    let (index, count) = link::slot();
    let log_path = if count > 1 {
        sys::WidePath::join(&[&dir], &alloc::format!("mods\\{name}.log"))
    } else {
        sys::WidePath::join(&[&dir], LOG_FILE)
    };
    log::init(settings.log_file.then_some(&log_path));
    crate::log!(
        "VIper {} running {name} {version} (mod {} of {count}); game timestamp {:#010x}",
        env!("CARGO_PKG_VERSION"),
        index + 1,
        link::game_timestamp()
    );
    crate::log!(
        "config: embedded {} bytes, {CONFIG_FILE} {}",
        link::config_text().len(),
        if file.is_some() { "read" } else { "not found" }
    );
    if !settings.enabled {
        crate::log!("viper.enabled = false: not running any actions");
        return Phase::Off;
    }

    // Settings the mod saved (`mods\<package>\settings.toml`) win over the rest.
    let (saved, bad) = crate::storage::load_saved(name);
    problems.extend(bad);
    if !saved.is_empty() {
        crate::log!("config: {} saved setting(s) read from mods\\{name}\\{}", saved.len(), crate::storage::SETTINGS_FILE);
    }
    cfg.merge(saved.clone());
    let merged = cfg.clone();
    let mut m = Mod::new(cfg);
    m.info.name = name.into();
    m.info.version = version.into();
    register(&mut m);
    {
        let i = &m.info;
        let by = if i.author.is_empty() { String::new() } else { alloc::format!(" by {}", i.author) };
        let url = if i.url.is_empty() { String::new() } else { alloc::format!(" ({})", i.url) };
        crate::log!("mod: {} {}{by}{url}{}{}", i.name, i.version, if i.description.is_empty() { "" } else { ": " }, i.description);
    }
    problems.append(&mut m.problems);
    // viper.toml is read by every mod: with others linked, `[keys]` lines for their actions are
    // not this mod's mistakes.
    let (hotkeys, bad) = m.bindings(count == 1);
    problems.extend(bad);
    for p in &problems {
        crate::log!("config: {p}");
    }
    for (i, a) in m.actions.iter().enumerate() {
        match hotkeys.binding(i) {
            Some(c) => crate::log!("action `{}` on {c}", a.name),
            None => crate::log!("action `{}` (unbound)", a.name),
        }
    }
    let home = sys::thread_id();
    crate::log!("running actions on thread {home} (the thread of the first cheat-input call)");
    let mut m = m;
    let menu = m.menu.take();
    let mut state = State::with_model_wait(settings.model_wait_ms);
    state.info = m.info.clone();
    state.storage = crate::storage::Storage::new(name, merged, saved);
    state.profiler.report_ms = settings.profile_ms;
    state.profiler.actions = settings.profile_actions;
    let on_start = core::mem::take(&mut m.on_start);
    state.events.zones = core::mem::take(&mut m.zones);
    let handlers = core::mem::take(&mut m.handlers);
    let exports = core::mem::take(&mut m.exports);
    let listed: Vec<(u8, String, String)> = exports.iter().map(|e| (e.kind, e.name.clone(), e.help.clone())).collect();
    // SAFETY: BUSY is held (we are inside `dispatch`).
    unsafe { *EXPORTS.0.get() = exports };
    match bus::Bus::open() {
        Ok(mut b) => {
            match b.register(name, version, bus_call, sys::now_ms()) {
                Some((slot, generation)) => {
                    let list: Vec<(u8, &str, &str)> = listed.iter().map(|(k, n, h)| (*k, n.as_str(), h.as_str())).collect();
                    let n = b.set_exports(&list);
                    if n < list.len() {
                        crate::log!("bus: only {n} of {} exports fit", list.len());
                    }
                    let others = b.mods(sys::now_ms()).iter().filter(|(n, _, run)| *run && n != name).count();
                    crate::log!("bus: at {:#x}, mod slot {slot} (generation {generation}), {n} export(s); {others} other mod(s) running", b.address());
                    state.events.seen = b.next_seq();
                    state.events.bus = Some(b);
                }
                None => crate::log!("bus: every mod slot is taken; events and exports stay inside this mod"),
            }
        }
        Err(e) => crate::log!("bus: not available ({e:?}); events and exports stay inside this mod"),
    }
    Phase::Running(Box::new(Runtime {
        m,
        handlers,
        watcher: Default::default(),
        hotkeys,
        settings,
        gate: ThreadGate::new(home),
        state: RefCell::new(state),
        retries: Vec::new(),
        on_start,
        menu: menu.map(|(index, handler)| MenuRuntime::new(index, handler)),
        images: ImageRuntime::default(),
        overlay: OverlayRuntime::default(),
    }))
}

impl Runtime {
    fn step(&mut self, now: u64) {
        if let Some(b) = &self.state.borrow().events.bus {
            b.beat(now);
        }
        // Reading the key table is safe on any thread; edges are tracked here, so it doesn't matter
        // how often the handler runs per keyboard update.
        let table = keys::read_game_keyboard();
        let mut fired = self.hotkeys.poll_at(&table, now);
        if NAMED_ANY.swap(false, Ordering::Acquire) {
            for name in core::mem::take(&mut *NAMED.lock()) {
                match self.m.actions.iter().position(|a| a.name == name) {
                    Some(i) if !fired.contains(&i) => fired.push(i),
                    Some(_) => {}
                    None => crate::log!("no action `{name}` to run"),
                }
            }
        }
        if let Some(mr) = &mut self.menu {
            if mr.menu.is_open() {
                // The menu takes the keyboard: collect its presses (on any thread), and let only the
                // menu's own key through as a hotkey.
                let shift = table.is_down(Key::Shift);
                mr.queued.extend(mr.presses.poll(&table, now).into_iter().map(|k| (k, shift)));
                fired.retain(|&i| i == mr.index);
                // and the pad, on every pass too
                poll_pad_nav(&mut mr.pad, now);
            }
        }
        let thread = sys::thread_id();
        let moves = self.gate.moves;
        let (admit, dropped) = self.gate.admit(thread, now, fired);
        if self.gate.moves != moves && self.gate.moves <= HOME_MOVES_LOGGED {
            crate::log!("actions now run on thread {thread} (the previous one stopped calling)");
        }
        if dropped > 0 {
            crate::log!("dropped {dropped} hotkey press(es) queued on another thread for over {QUEUED_PRESS_MAX_AGE_MS} ms");
        }
        let run = match admit {
            Admit::Defer { new_thread } => {
                if new_thread {
                    crate::log!("the cheat-input handler also ran on thread {thread}; presses seen there are queued for the home thread");
                }
                return;
            }
            Admit::Run(run) => run,
        };

        self.state.borrow_mut().service(now);
        if !self.on_start.is_empty() && viper_rt::engine::local_ped() != 0 {
            let game = Game::new(&self.state, now);
            for mut f in core::mem::take(&mut self.on_start) {
                if let Err(e) = f(&game) {
                    crate::log!("start hook failed: {e}");
                }
            }
        }
        let timers_from = self.profiling().then(crate::profile::now_us);
        crate::schedule::run_due(&self.state, now);
        if !self.handlers.is_empty() {
            self.deliver(now);
        }
        if let Some(t) = timers_from {
            self.state.borrow_mut().profiler.add("timers", crate::profile::now_us().saturating_sub(t));
        }
        let retries = core::mem::take(&mut self.retries);
        for (i, since) in retries {
            self.run(i, since, now);
        }
        let menu_index = self.menu.as_ref().map(|mr| mr.index);
        for i in run {
            if Some(i) == menu_index {
                self.toggle_menu(now);
            } else if self.menu.as_ref().is_some_and(|mr| mr.menu.is_open()) {
                // A press queued before the menu opened.
            } else if !self.retries.iter().any(|&(r, _)| r == i) {
                self.run(i, now, now);
            }
        }
        self.start_prompt(now);
        if core::mem::take(&mut self.state.borrow_mut().menu_open_request) && self.menu.as_ref().is_some_and(|mr| !mr.menu.is_open()) {
            self.toggle_menu(now);
        }
        self.drive_menu(now);
        let spec = crate::textures::image_spec(&self.state.borrow());
        let vote = self.state.borrow().vote_panel.clone();
        self.images.render(spec, vote);
        let overlay = self.state.borrow().overlay.clone();
        if let Some((movie, spec)) = overlay {
            self.overlay.render(movie, spec);
        }
        let report = self.state.borrow_mut().profiler.due(now);
        if report {
            Game::new(&self.state, now).log_profile();
        }
    }

    /// Runs the event handlers: events from mods, then game events, then entity changes.
    fn deliver(&mut self, now: u64) {
        let profiling = self.profiling();
        let game = Game::new(&self.state, now);
        let Runtime { handlers, watcher, .. } = self;
        if !handlers.on.is_empty() {
            let (mut raw, lost) = {
                let mut s = game.state.borrow_mut();
                let local = core::mem::take(&mut s.events.local);
                let mut seen = s.events.seen;
                let (raw, lost) = match &s.events.bus {
                    Some(b) => b.read(&mut seen),
                    None => (Vec::new(), 0),
                };
                s.events.seen = seen;
                let mut all = local;
                all.extend(raw);
                (all, lost)
            };
            if lost > 0 {
                crate::log!("events: {lost} event(s) from other mods were overwritten before this mod read them");
            }
            for r in raw.drain(..) {
                let Some(args) = Args::decode(&r.payload) else { continue };
                let ev = ModEvent { name: r.name, sender: r.sender, args };
                for (name, f) in handlers.on.iter_mut().filter(|(n, _)| n == "*" || *n == ev.name) {
                    let from = profiling.then(crate::profile::now_us);
                    if let Err(e) = f(&game, &ev) {
                        crate::log!("event `{}` handler failed: {e}", ev.name);
                    }
                    if let Some(t) = from {
                        let label = alloc::format!("event:{name}");
                        game.state.borrow_mut().profiler.add(&label, crate::profile::now_us().saturating_sub(t));
                    }
                }
            }
        } else {
            // Nobody listens: just keep up with the bus.
            let mut s = game.state.borrow_mut();
            s.events.local.clear();
            if let Some(next) = s.events.bus.as_ref().map(|b| b.next_seq()) {
                s.events.seen = next;
            }
        }
        let (game_paused, entities_paused) = {
            let s = game.state.borrow();
            (s.events.game_paused, s.events.entities_paused)
        };
        if game_paused {
            watcher.reset_player();
        }
        if entities_paused {
            watcher.reset_entities();
        }
        if !handlers.game.is_empty() && !game_paused {
            let mut events: Vec<GameEvent<'_>> = Vec::new();
            watcher.poll(&game, now, &mut events);
            for ev in &events {
                for f in handlers.game.iter_mut() {
                    let from = profiling.then(crate::profile::now_us);
                    if let Err(e) = f(&game, ev) {
                        crate::log!("game event `{}` handler failed: {e}", ev.name());
                    }
                    if let Some(t) = from {
                        let label = alloc::format!("event:{}", ev.name());
                        game.state.borrow_mut().profiler.add(&label, crate::profile::now_us().saturating_sub(t));
                    }
                }
            }
        }
        if (!handlers.created.is_empty() || !handlers.removed.is_empty()) && !entities_paused {
            let mut kinds: Vec<crate::EntityKind> = handlers.created.iter().map(|(k, _)| *k).chain(handlers.removed.iter().map(|(k, _)| *k)).collect();
            kinds.dedup();
            kinds.sort_by_key(|k| *k as u8);
            kinds.dedup();
            let (created, removed) = watcher.scan(&game, now, &kinds);
            for e in &created {
                for (_, f) in handlers.created.iter_mut().filter(|(k, _)| *k == e.kind()) {
                    if let Err(err) = f(&game, e) {
                        crate::log!("entity created handler failed: {err}");
                    }
                }
            }
            for r in &removed {
                for (_, f) in handlers.removed.iter_mut().filter(|(k, _)| *k == r.kind) {
                    if let Err(err) = f(&game, r) {
                        crate::log!("entity removed handler failed: {err}");
                    }
                }
            }
        }
    }

    fn profiling(&self) -> bool {
        self.state.borrow().profiler.actions
    }

    fn toggle_menu(&mut self, now: u64) {
        let Some(mr) = &mut self.menu else { return };
        if mr.menu.is_open() {
            mr.menu.close();
            set_menu_lock(false, &mut mr.menulock);
            return;
        }
        let game = Game::new(&self.state, now);
        if mr.failed {
            // The menu can't be drawn: don't let an invisible menu take the keyboard.
            crate::log!("menu: not opened, it can't be shown (see the earlier `menu:` line)");
            let _ = game.notify("VIper: the menu can't be shown in this game build");
            return;
        }
        match mr.handler.open(&game) {
            Ok(page) => {
                mr.menu.open(page);
                mr.presses.sync(&keys::read_game_keyboard());
                mr.queued.clear();
            }
            Err(e) => crate::log!("menu: can't open: {e}"),
        }
    }

    /// Shows a text prompt a mod asked for ([`Game::ask_text`]).
    fn start_prompt(&mut self, now: u64) {
        let Some(req) = self.state.borrow_mut().prompt_request.take() else { return };
        let mr = self.menu.get_or_insert_with(|| MenuRuntime::new(usize::MAX, Box::new(NoMenu)));
        let game = Game::new(&self.state, now);
        if mr.failed || mr.menu.is_open() {
            let why = if mr.failed { "the menu can't be shown" } else { "the mod's menu is open" };
            crate::log!("text prompt `{}`: not shown, {why}", req.title);
            if let Err(e) = (req.done)(&game, None) {
                crate::log!("text prompt: the answer's handler failed: {e}");
            }
            return;
        }
        let (p, page) = crate::prompt::Prompt::open(req);
        mr.menu.open(page);
        mr.presses.sync(&keys::read_game_keyboard());
        mr.queued.clear();
        mr.prompt = Some(p);
        self.state.borrow_mut().prompt_open = true;
    }

    /// Applies the menu's queued key presses and shows the result.
    fn drive_menu(&mut self, now: u64) {
        let Some(mr) = &mut self.menu else { return };
        if !mr.menu.is_open() {
            if mr.menulock {
                set_menu_lock(false, &mut mr.menulock);
            }
            if mr.pad.primed {
                // just closed: larp gives the pad back to the game
                crate::pad::larp_menu(false);
            }
            mr.pad = PadNav::default();
            mr.render();
            return;
        }

        let game = Game::new(&self.state, now);
        poll_pad_nav(&mut mr.pad, now);
        let pad_inputs = core::mem::take(&mut mr.pad.queue);
        {
            let MenuRuntime { handler, menu, .. } = mr;
            handler.tick(&game, menu);
        }

        let MenuRuntime { handler, menu, queued, prompt, pad, .. } = mr;
        let mut answer: Option<Option<String>> = None;
        if core::mem::take(&mut self.state.borrow_mut().prompt_cancel) && prompt.is_some() {
            menu.close();
            answer = Some(None);
        }

        let mut inputs: Vec<(Input, Source)> = Vec::new();
        for (key, shift) in core::mem::take(queued) {
            // On pages without a search field, A/D also navigate (back / select).
            let searching = menu.page().is_some_and(|p| p.search.is_some());
            let input = match (searching, key) {
                (false, Key::A) => Some(Input::Left),
                (false, Key::D) => Some(Input::Right),
                _ => Input::from_key(key, shift),
            };
            if let Some(input) = input {
                inputs.push((input, Source::Keyboard));
            }
        }
        inputs.extend(pad_inputs.into_iter().map(|i| (i, Source::Pad)));
        let inputs = drop_repeats(inputs, &mut pad.recent, now);

        for input in inputs {
            match (menu.input(input), prompt.as_mut()) {
                (Some(event), Some(p)) => {
                    if let Some(a) = p.event(menu, event) {
                        answer = Some(a);
                    }
                }
                (None | Some(Event::Closed), None) => {}
                (Some(event), None) => {
                    let game = Game::new(&self.state, now);
                    if let Err(e) = handler.event(&game, menu, event) {
                        crate::log!("menu: {e}");
                    }
                }
                (None, Some(_)) => {}
            }
            if !menu.is_open() {
                break;
            }
        }
        if let Some(mut p) = prompt.take() {
            if answer.is_none() && menu.is_open() {
                *prompt = Some(p);
            } else {
                // Answered, or closed some other way (the menu key): cancelled.
                self.state.borrow_mut().prompt_open = false;
                let game = Game::new(&self.state, now);
                p.finish(&game, answer.flatten());
            }
        }
        mr.render();
        // Only capture game input after the movie has accepted its first view.
        // SHVI's Hold::Frame then keeps the controls disabled until we release them.
        let capture = mr.menu.is_open() && mr.shown.is_some();
        set_menu_lock(capture, &mut mr.menulock);
    }

    /// Runs action `i`, first attempted at `since`.
    fn run(&mut self, i: usize, since: u64, now: u64) {
        let game = Game::new(&self.state, now);
        let a = &mut self.m.actions[i];
        let from = game.state.borrow().profiler.actions.then(crate::profile::now_us);
        let result = (a.run)(&game);
        if let Some(t) = from {
            let us = crate::profile::now_us().saturating_sub(t);
            game.state.borrow_mut().profiler.add(&alloc::format!("action:{}", a.name), us);
        }
        match result {
            Ok(()) => {
                if since != now {
                    crate::log!("action `{}` done after waiting {} ms", a.name, now - since);
                }
            }
            Err(Error::ModelStreaming) if now.saturating_sub(since) < self.settings.model_wait_ms => {
                if since == now {
                    crate::log!("action `{}`: waiting for a model to stream in", a.name);
                }
                self.retries.push((i, since));
            }
            Err(Error::ModelStreaming) => crate::log!("action `{}` failed: {}", a.name, Error::ModelNotLoaded),
            Err(e) => crate::log!("action `{}` failed: {e}", a.name),
        }
    }
}

/// Ask SHVI's trainer to arm/disarm `player.menulock` (every-frame DISABLE_CONTROL_ACTION).
/// Also writes `shvi\menulock.bin` so Victory can mute DualSense→game while the menu is open.
fn set_menu_lock(on: bool, armed: &mut bool) {
    if *armed == on {
        return;
    }
    if !on {
        write_menulock_flag(false);
    }
    let body: &[u8] = if on {
        b"player.menulock on\r\n"
    } else {
        b"player.menulock off\r\n"
    };
    if write_shvi_cmd(body) {
        if on {
            write_menulock_flag(true);
        }
        *armed = on;
        crate::log!("menu: menulock {}", if on { "on" } else { "off" });
    } else if on {
        crate::log!("menu: menulock request failed (is shvi_core loaded?)");
    }
}

fn write_menulock_flag(on: bool) {
    // beside the running game, whichever folder it is; VIctory reads it there (`VICTORY_GAME_DIR`).
    // A path fixed to one PC was removed for the public release (2026-11-29).
    let byte = [u8::from(on)];
    let dir = sys::exe_dir();
    if !dir.is_empty() {
        let _ = sys::write_file_atomic(&sys::WidePath::join(&[&dir], "shvi\\menulock.bin"), &byte);
    }
}

fn write_shvi_cmd(body: &[u8]) -> bool {
    let write = |path: &sys::WidePath| -> bool {
        let mut f = match sys::File::create_new_exclusive(path) {
            Some(f) => f,
            None => return false,
        };
        let ok = f.write(body);
        f.flush();
        ok
    };
    // Beside the running game (where viper.log goes), whichever package it is. A path fixed to
    // package-1.0.2.1 sent the asset-port package's commands to a folder no game read (2026-11-29).
    let dir = sys::exe_dir();
    !dir.is_empty() && write(&sys::WidePath::join(&[&dir], "shvi\\trainer_cmd.txt"))
}

/// The images a mod shows ([`Game::show_image`]) and the vote panel ([`Game::set_vote_panel`]): their
/// own instance of the menu movie, created the first time either is shown. Through `legacy_ui`, the
/// path the menu itself uses and that is proven in game with this movie.
#[derive(Default)]
struct ImageRuntime {
    movie: Option<legacy_ui::Movie>,
    failed: bool,
    /// The image set the movie shows now.
    shown: String,
    /// Last image spec sent to the movie; suppresses repetitive diagnostics while it is not ready.
    last_invoking: String,
    /// The vote panel the movie shows now ([`Game::set_vote_panel`]).
    vote_shown: String,
}

impl ImageRuntime {
    fn render(&mut self, spec: String, vote: String) {
        if (spec == self.shown && vote == self.vote_shown) || self.failed {
            return;
        }
        if self.movie.is_none() && spec.is_empty() && vote.is_empty() {
            self.shown = spec;
            self.vote_shown = vote;
            return;
        }
        if self.movie.is_none() {
            let (slot, _) = link::slot();
            let name = alloc::format!("viper_images_{slot}");
            // SAFETY: on the home thread, inside the hook. A scene id apart from the menus' ones.
            match unsafe { legacy_ui::Movie::create(MENU_MOVIE, &name, slot.wrapping_add(0x100)) } {
                Ok(m) => {
                    crate::log!("images: movie loaded ({name})");
                    self.movie = Some(m);
                }
                Err(e) => {
                    crate::log!("images: can't be shown: {e}");
                    self.failed = true;
                    return;
                }
            }
        }
        let Some(movie) = &mut self.movie else { return };
        if !movie.on_screen() {
            if !movie.ready() {
                return;
            }
            if let Err(e) = movie.show() {
                crate::log!("images: can't be shown: {e}");
                self.failed = true;
                return;
            }
            crate::log!("images: movie on screen");
        }
        if vote != self.vote_shown {
            match movie.invoke("root.viper_vote", &[legacy_ui::Arg::Str(&vote)]) {
                None => {}
                Some(ok) => {
                    if !ok {
                        crate::log!("vote panel: the movie didn't take the update");
                    } else if self.vote_shown.is_empty() || vote.is_empty() {
                        crate::log!("vote panel: {}", if vote.is_empty() { "hidden" } else { "shown" });
                    }
                    self.vote_shown = vote;
                }
            }
        }
        if spec == self.shown {
            return;
        }
        if spec != self.last_invoking {
            let entries = if spec.is_empty() { 0 } else { spec.lines().count() };
            crate::log!("images: invoking root.viper_images with {entries} entry/entries");
            self.last_invoking = spec.clone();
        }
        match movie.invoke("root.viper_images", &[legacy_ui::Arg::Str(&spec)]) {
            None => {}
            Some(ok) => {
                if !ok {
                    crate::log!("images: the movie didn't take the update");
                } else {
                    crate::log!("images: viper_images callback accepted update");
                }
                self.shown = spec;
            }
        }
    }
}

/// A mod's own overlay movie ([`Game::set_overlay`]): its own instance through `legacy_ui`, the
/// path the menu and the vote panel use, created the first time a mod sets one.
#[derive(Default)]
struct OverlayRuntime {
    movie: Option<legacy_ui::Movie>,
    failed: bool,
    /// The spec the movie took last.
    shown: Option<String>,
}

impl OverlayRuntime {
    fn render(&mut self, bytes: &'static [u8], spec: String) {
        if self.failed || self.shown.as_ref() == Some(&spec) {
            return;
        }
        if self.movie.is_none() {
            let (slot, _) = link::slot();
            let name = alloc::format!("viper_overlay_{slot}");
            // SAFETY: on the home thread, inside the hook. A scene id apart from the menu's and the images'.
            match unsafe { legacy_ui::Movie::create_padded(bytes, &name, slot.wrapping_add(0x200), 0.0) } {
                Ok(m) => {
                    crate::log!("overlay: movie loaded ({name})");
                    self.movie = Some(m);
                }
                Err(e) => {
                    crate::log!("overlay: can't be shown: {e}");
                    self.failed = true;
                    return;
                }
            }
        }
        let Some(movie) = &mut self.movie else { return };
        if !movie.on_screen() {
            if !movie.ready() {
                return;
            }
            if let Err(e) = movie.show() {
                crate::log!("overlay: can't be shown: {e}");
                self.failed = true;
                return;
            }
            crate::log!("overlay: movie on screen");
        }
        match movie.invoke("root.viper_overlay", &[legacy_ui::Arg::Str(&spec)]) {
            None => {}
            Some(ok) => {
                if !ok {
                    crate::log!("overlay: the movie didn't take the update");
                } else if self.shown.as_ref().map_or(true, |s| s.is_empty()) != spec.is_empty() {
                    crate::log!("overlay: {}", if spec.is_empty() { "cleared" } else { "showing" });
                }
                self.shown = Some(spec);
            }
        }
    }
}

/// A mod's menu while the game runs.
struct MenuRuntime {
    /// The index of the action that opens and closes it.
    index: usize,
    handler: Box<dyn MenuHandler>,
    menu: Menu,
    presses: KeyPresses,
    /// Presses seen while open, `(key, shift held)`, applied on the home thread.
    queued: Vec<(Key, bool)>,
    movie: Option<legacy_ui::Movie>,
    /// A text prompt on screen ([`Game::ask_text`]); it has the menu while it is open.
    prompt: Option<crate::prompt::Prompt>,
    /// The movie couldn't be created; the menu works but isn't shown.
    failed: bool,
    /// What the movie shows now (`None`: hidden).
    shown: Option<View>,
    /// Last-seen pad/frontend edges for controller nav while the menu is open.
    pad: PadNav,
    /// SHVI `player.menulock` currently requested on.
    menulock: bool,
}

/// Edge-tracked D-pad / face-button navigation for the open menu (no stick).
#[derive(Default)]
struct PadNav {
    up: bool,
    down: bool,
    left: bool,
    right: bool,
    accept: bool,
    cancel: bool,
    /// The last accepted menu inputs: input, source, when, and whether a copy from the other source
    /// has already been matched to it.
    recent: Vec<(Input, Source, u64, bool)>,
    /// Presses seen since the menu last took them: the pad is sampled on every input pass (any thread),
    /// not only when the menu draws, so a quick tap between two draws isn't lost (2026-12-11, DS4).
    queue: Vec<Input>,
    /// The first sample after opening only notes what is held (the press that opened it doesn't act).
    primed: bool,
    /// D-pad hold: when each of up, down, left, right went down, and when it next repeats.
    since: [u64; 4],
    next: [u64; 4],
    /// When the pad was last read.
    read_at: u64,
}

/// Holding the D-pad: the first repeat after this long, then one every `PAD_REPEAT_MS`.
const PAD_REPEAT_DELAY_MS: u64 = 380;
const PAD_REPEAT_MS: u64 = 85;
/// The pad is read at most this often (each read touches two small files and the pad drivers).
const PAD_READ_MS: u64 = 4;

/// Where a menu input came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    Keyboard,
    Pad,
}

/// One press can reach the menu twice: from the keyboard and from the game pad the game mirrors it
/// to (SHVI's pad file sees W and S as pad up/down), arriving a frame or two apart. An input from one
/// source is dropped when the same input from the other source was accepted less than this long ago
/// and hasn't been matched yet. Repeats from the same source always count (each source debounces its
/// own presses): dropping every repeat within 150 ms lost quick W, W taps (2026-11-29).
const SAME_INPUT_MS: u64 = 250;

/// Drops an input that is the other source's copy of one just accepted (each accepted input absorbs
/// at most one copy). Typing is exempt.
fn drop_repeats(inputs: Vec<(Input, Source)>, recent: &mut Vec<(Input, Source, u64, bool)>, now: u64) -> Vec<Input> {
    recent.retain(|&(_, _, at, _)| now.saturating_sub(at) < SAME_INPUT_MS);
    let mut out = Vec::new();
    for (i, src) in inputs {
        if matches!(i, Input::Char(_) | Input::Erase) {
            out.push(i);
            continue;
        }
        if let Some(r) = recent.iter_mut().find(|r| r.0 == i && r.1 != src && !r.3) {
            r.3 = true;
            continue;
        }
        recent.push((i, src, now, false));
        out.push(i);
    }
    out
}

/// The menu of a mod that registered none, made when it first asks for text.
struct NoMenu;

impl MenuHandler for NoMenu {
    fn open(&mut self, _: &Game<'_>) -> crate::Result<crate::menu::Page> {
        Err(Error::NotFound)
    }
    fn event(&mut self, _: &Game<'_>, _: &mut Menu, _: Event) -> crate::Result<()> {
        Ok(())
    }
}

/// D-pad up/down/left/right (held: repeats), Cross/A select, Circle/B back. No stick.
/// Sources: SHVI samples the game pad every frame into `menupad_shvi.bin`, XInput for Xbox pads, winmm for
/// DS4 / DualSense (by vendor id). Presses queue in `pad.queue` until the menu takes them.
fn poll_pad_nav(pad: &mut PadNav, now: u64) {
    if pad.primed && now.saturating_sub(pad.read_at) < PAD_READ_MS {
        return;
    }
    pad.read_at = now;
    // the menu is open: larp holds the pad back from the game (heartbeat on every read)
    crate::pad::larp_menu(true);
    let b = crate::pad::read();
    if !pad.primed {
        pad.primed = true;
        (pad.up, pad.down, pad.left, pad.right, pad.accept, pad.cancel) = (b.up, b.down, b.left, b.right, b.accept, b.cancel);
        // a held D-pad direction only repeats after the full delay
        pad.since = [now; 4];
        pad.next = [now + PAD_REPEAT_DELAY_MS; 4];
        return;
    }
    let dirs = [(b.up, Input::Up), (b.down, Input::Down), (b.left, Input::Left), (b.right, Input::Right)];
    let was = [&mut pad.up, &mut pad.down, &mut pad.left, &mut pad.right];
    for (k, ((held, input), w)) in dirs.into_iter().zip(was).enumerate() {
        if held && !*w {
            pad.queue.push(input);
            pad.since[k] = now;
            pad.next[k] = now + PAD_REPEAT_DELAY_MS;
        } else if held && now >= pad.next[k] {
            pad.queue.push(input);
            pad.next[k] = now + PAD_REPEAT_MS;
        }
        *w = held;
    }
    if b.accept && !pad.accept {
        pad.queue.push(Input::Select);
    }
    pad.accept = b.accept;
    if b.cancel && !pad.cancel {
        pad.queue.push(Input::Back);
    }
    pad.cancel = b.cancel;
    // never more than a short burst waiting (a stalled draw shouldn't replay a long hold)
    if pad.queue.len() > 8 {
        let cut = pad.queue.len() - 8;
        pad.queue.drain(..cut);
    }
}

impl MenuRuntime {
    fn new(index: usize, handler: Box<dyn MenuHandler>) -> Self {
        Self {
            index,
            handler,
            menu: Menu::new(),
            presses: KeyPresses::new(),
            queued: Vec::new(),
            movie: None,
            prompt: None,
            failed: false,
            shown: None,
            pad: PadNav::default(),
            menulock: false,
        }
    }

    /// Brings the movie up to date with the menu.
    fn render(&mut self) {
        let view = self.menu.view();
        if view == self.shown || self.failed {
            return;
        }
        if view.is_some() && self.movie.is_none() {
            // SAFETY: on the home thread, inside the hook.
            // Each linked mod has its own scene and movie name.
            let (slot, count) = link::slot();
            let name = if count > 1 { alloc::format!("viper_menu_{slot}") } else { "viper_menu".into() };
            match unsafe { legacy_ui::Movie::create(MENU_MOVIE, &name, slot) } {
                Ok(m) => {
                    crate::log!("menu: movie loaded");
                    self.movie = Some(m);
                }
                Err(e) => {
                    crate::log!("menu: can't be shown: {e}");
                    self.failed = true;
                    // An invisible menu would still take the keyboard: close it.
                    self.menu.close();
                    return;
                }
            }
        }
        let Some(movie) = &mut self.movie else { return };
        if view.is_some() && !movie.on_screen() {
            if !movie.ready() {
                return; // the game runs the movie's first frame first: try again next call
            }
            match movie.show() {
                Ok(()) => crate::log!("menu: on screen, applying first view"),
                Err(e) => {
                    crate::log!("menu: can't be shown: {e}");
                    self.failed = true;
                    self.menu.close();
                    return;
                }
            }
        }
        let done = match &view {
            Some(v) => {
                // Keep the tested six-argument viper_set call and pass an empty search string
                // rather than a null Scaleform argument.
                let counter = alloc::format!("{}/{}", v.position, v.count);
                let rows = encode_rows(&v.rows);
                let highlighted = v.highlighted.map_or(-1, |h| h as i32);
                // Pass "" not Null for search — Scaleform Null args have hung invoke (no menu: shown).
                let search = v.search.as_deref().unwrap_or("");
                movie.invoke(
                    "root.viper_set",
                    &[
                        legacy_ui::Arg::Str(&v.title),
                        legacy_ui::Arg::Str(search),
                        legacy_ui::Arg::Str(&counter),
                        legacy_ui::Arg::Str(&rows),
                        legacy_ui::Arg::Int(highlighted),
                        legacy_ui::Arg::Str(v.description.as_str()),
                    ],
                )
            }
            None => movie.invoke("root.viper_hide", &[]),
        };
        match done {
            // Not ready yet (the game runs the movie's first frame first): try again next call.
            None => {
                // Log once so a stuck invoke after show() is visible (was silent).
                if movie.on_screen() && self.shown.is_none() {
                    static WARNED: core::sync::atomic::AtomicBool =
                        core::sync::atomic::AtomicBool::new(false);
                    if !WARNED.swap(true, core::sync::atomic::Ordering::Relaxed) {
                        crate::log!("menu: invoke not ready after on screen (retry)");
                    }
                }
            }
            Some(ok) => {
                if !ok {
                    crate::log!("menu: the movie didn't take the update");
                    if view.is_some() {
                        self.failed = true;
                        self.menu.close();
                        let _ = movie.invoke("root.viper_hide", &[]);
                        self.shown = None;
                        return;
                    }
                } else if self.shown.is_none() && view.is_some() {
                    crate::log!("menu: shown");
                }
                self.shown = view;
            }
        }
    }
}

/// The rows as the movie takes them: one per line, `kind \t label \t detail`.
fn encode_rows(rows: &[Row]) -> String {
    let clean = |s: &str| s.replace(['\t', '\n', '\r'], " ");
    let mut out = String::new();
    for (i, r) in rows.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str(match r.kind {
            RowKind::Action => "a",
            RowKind::Submenu => "s",
            RowKind::Toggle(false) => "0",
            RowKind::Toggle(true) => "1",
            RowKind::Value => "a",
        });
        out.push('\t');
        out.push_str(&clean(&r.label));
        out.push('\t');
        out.push_str(&clean(&r.detail));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_press_twice_counts_once() {
        use Source::{Keyboard as K, Pad as P};
        let mut recent = Vec::new();
        let first = drop_repeats(alloc::vec![(Input::Select, K), (Input::Select, P)], &mut recent, 1000);
        assert_eq!(first, alloc::vec![Input::Select], "keyboard and its pad copy in one tick");
        assert!(drop_repeats(alloc::vec![(Input::Down, K)], &mut recent, 1010).len() == 1);
        assert!(drop_repeats(alloc::vec![(Input::Down, P)], &mut recent, 1150).is_empty(), "pad copy 140 ms later");
        assert_eq!(drop_repeats(alloc::vec![(Input::Select, P)], &mut recent, 1300), alloc::vec![Input::Select], "a real second press");
        let typed = drop_repeats(alloc::vec![(Input::Char('1'), K), (Input::Char('1'), K)], &mut recent, 1320);
        assert_eq!(typed.len(), 2, "typing is not filtered");
    }

    #[test]
    fn quick_taps_from_one_source_all_count() {
        use Source::{Keyboard as K, Pad as P};
        let mut recent = Vec::new();
        // W tapped three times 100 ms apart; the game's pad copy of each arrives 40 ms later.
        let mut moves = 0;
        for t in [0u64, 100, 200] {
            moves += drop_repeats(alloc::vec![(Input::Up, K)], &mut recent, 1000 + t).len();
            moves += drop_repeats(alloc::vec![(Input::Up, P)], &mut recent, 1040 + t).len();
        }
        assert_eq!(moves, 3);
        // Pad only, tapped 80 ms apart.
        let mut recent = Vec::new();
        let n: usize = [0u64, 80, 160].iter().map(|t| drop_repeats(alloc::vec![(Input::Down, P)], &mut recent, 2000 + t).len()).sum();
        assert_eq!(n, 3);
    }

    #[test]
    fn home_thread_runs_presses_at_once() {
        let mut g = ThreadGate::new(7);
        assert_eq!(g.admit(7, 0, vec![1, 0]), (Admit::Run(vec![1, 0]), 0));
        assert_eq!(g.admit(7, 1, vec![]), (Admit::Run(vec![]), 0));
    }

    #[test]
    fn other_threads_queue_for_the_home_thread() {
        let mut g = ThreadGate::new(7);
        assert_eq!(g.admit(9, 100, vec![2]), (Admit::Defer { new_thread: true }, 0));
        assert_eq!(
            g.admit(9, 110, vec![2, 3]),
            (Admit::Defer { new_thread: false }, 0),
            "a repeat isn't queued twice"
        );
        assert_eq!(
            g.admit(7, 120, vec![3, 4]),
            (Admit::Run(vec![2, 3, 4]), 0),
            "queued first, no duplicates"
        );
        assert_eq!(g.admit(7, 130, vec![]), (Admit::Run(vec![]), 0), "the queue is emptied");
    }

    #[test]
    fn a_quiet_home_thread_hands_over() {
        let mut g = ThreadGate::new(1);
        assert_eq!(g.admit(1, 100, vec![]).0, Admit::Run(vec![]));
        assert_eq!(g.admit(2, 300, vec![5]).0, Admit::Defer { new_thread: true }, "home seen recently");
        assert_eq!(g.admit(3, 100 + HOME_STALE_MS + 1, vec![]).0, Admit::Run(vec![5]), "takes over, runs the queue");
        assert_eq!(g.moves, 1);
        assert!(matches!(g.admit(1, 700, vec![]).0, Admit::Defer { .. }), "the old home is foreign now");
    }

    #[test]
    fn stale_queued_presses_are_dropped() {
        // Only when no thread at all calls for that long (e.g. while the game loads).
        let mut g = ThreadGate::new(1);
        g.admit(1, 0, vec![]);
        g.admit(2, 0, vec![0]);
        assert_eq!(g.admit(1, QUEUED_PRESS_MAX_AGE_MS + 1, vec![1]), (Admit::Run(vec![1]), 1));
    }

    #[test]
    fn foreign_thread_logging_is_bounded() {
        let mut g = ThreadGate::new(0);
        let new: usize = (1..=20)
            .filter(|&t| g.admit(t, 0, vec![]).0 == Admit::Defer { new_thread: true })
            .count();
        assert_eq!(new, FOREIGN_THREADS_LOGGED);
    }
}
