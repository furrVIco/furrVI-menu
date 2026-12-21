//! Outfits: the looks saved in the launcher's Studio, worn in the game.
//!
//! The launcher keeps them in its own data folder (`%APPDATA%\com.furrvi.launcher\studio\looks\looks.txt`, see
//! [`crate::looks`]); the page reads that file every time it opens, so a look saved a moment ago is there at once.
//! Nothing here installs anything: a look that wears a garment of the Asset Workshop needs it installed, and says so.
//!
//! How a look goes on, each step read back from the ped before the next:
//! 1. the player becomes the look's character, if it isn't already (`character::switch_to`);
//! 2. the change goes straight from what is worn to the look: the launcher writes everything that is on with the look, so
//!    only what differs changes, and no other outfit is ever seen. Going back to the own clothes has always worked that way
//!    (12 items on, hair included, 2026-12-15). Only when that list is missing, a part of it
//!    can't be had, or the look wears a print that comes with a whole outfit: the whole look of the game it starts from, by the game's own routines (the way Vicki's outfit 13 went on with all
//!    36 of its items, 2026-12-14): head, hair, skin and the prints that only come with a look included;
//! 3. the single pieces that differ: the new ones go on over the old ones, which come off once the new ones read
//!    back as on. The other way round the ped stood there undressed for a moment, and for four seconds when the game was
//!    still busy and let the first try drop (2026-12-15);
//! 4. everything worn is compared with what should be worn, and again a little later (the losses came half a second to a
//!    second after a change that had looked complete).
//! When a step fails after something changed, what was worn before comes back the same way.
//!
//! Before anything changes on the ped, every single piece is looked up and loaded. The game knows a piece only while the
//! files of a character that has it are loaded (one "kit" per ped model, and one that always is): `piece_key` came back
//! empty for Vicki's boots on Lucia, and one such piece took the whole look down with it (2026-12-15, 05:59). So the look
//! names the character whose files a piece needs, those are asked for first and kept while the look is worn. A piece that
//! still can't be had is left out and the look is reported as incomplete, never as on.
//!
//! The routines: Kerosene looks.cpp / metaped.cpp (github.com/ACDevkit/Kerosene, MIT), which credits the Protagonist Swap
//! Mod and nvianin. Their first bytes are compared in memory before any call; on another build nothing is called.

use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;

use viper::__private::rt::{link, sys};
use viper::appearance::Outfit;
use viper::commands::Args;
use viper::menu::{Page, Row};
use viper::{Flow, Game, Model, Ped, Result};

use crate::cast_data::CAST;
use crate::looks::{self, Look, Unread};
use crate::{character, clothing};

pub const PAGE: u32 = 880;
/// Written by the launcher's Studio when it installs a garment: "name|character|look,look,..." a line.
const GARMENTS: &str = "studio_garments.txt";
const LOOKS: &str = "\\com.furrvi.launcher\\studio\\looks\\looks.txt";
const MAX_FILE: usize = 1 << 20;

const TICK_MS: u64 = 100;
/// another character can take a while to load
const SWITCH_MS: u64 = 45_000;
const LOAD_MS: u64 = 12_000;
/// how long the ped has to wear the same things before it counts as dressed
const STILL_MS: u64 = 900;
const SETTLE_MS: u64 = 10_000;
const LANDED_MS: u64 = 4_000;
/// the second look at the ped (losses showed 0.5 to 1 s after a change)
const AGAIN_MS: u64 = 2_500;
/// How long the new pieces have to be on before the old ones come off: nobody is seen undressed in between.
const OVER_MS: u64 = 300;
/// how long the files of another character may take to make a piece of theirs known
const KIT_MS: u64 = 8_000;
/// files nobody asks for are dropped: how often the ones in use are asked for again
const KEEP_MS: u64 = 1_000;
const KEEP_WORN_MS: u64 = 2_000;
/// a ped wearing fewer items is still being made
const MIN_DRESSED: usize = 8;

type Items = Vec<(u32, u32)>;
pub type Shared = Rc<RefCell<State>>;

#[derive(Default)]
pub struct State {
    list: Vec<Look>,
    /// why there is no list
    unread: &'static str,
    installed: Vec<String>,
    /// what the row of this look says ("": the Own clothes back row)
    note: Option<(String, String)>,
    /// what was worn before the first look: (ped, model, items)
    own: Option<(usize, Model, Items)>,
    /// the look worn now: (ped, look id)
    on: Option<(usize, String)>,
    /// the single pieces looks added to a ped
    put: (usize, Vec<u32>),
    /// the characters (model keys) whose files the worn look needs, and the ped that wears it
    kits: (usize, Vec<u64>),
    keeping: bool,
    busy: bool,
    /// the Custom Body row (`body:<file>`) whose body is loading now: its row reads "Loading…" until it is on or failed
    loading: Option<String>,
    /// how the last change ended
    last: Option<(String, Outcome)>,
    /// counts the changes, so that the lines of one can be told from the next in the log
    runs: u32,
    pub version: u32,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Outcome {
    /// every piece of the look is on
    Complete,
    /// the rest is on, the missing pieces are named
    Incomplete,
    /// nothing of it is on
    Failed,
}

#[allow(dead_code)] // the personal build's test run
impl State {
    pub fn busy(&self) -> bool {
        self.busy
    }
    /// How the last change ended, and what the menu said about it.
    pub fn last(&self) -> Option<(Outcome, String)> {
        self.last.as_ref().map(|l| (l.1, self.note.as_ref().map_or(String::new(), |n| n.1.clone())))
    }
    pub fn forget_last(&mut self) {
        self.last = None;
    }
}

impl State {
    fn say(&mut self, id: &str, text: impl Into<String>) {
        let text = text.into();
        viper::log!("outfits: {text}");
        self.note = Some((String::from(id), text));
        self.version = self.version.wrapping_add(1);
    }
}

// ---- the list ----------------------------------------------------------------------------------------------------------

fn load(g: &Game<'_>, st: &Shared) {
    let file = sys::env_var("APPDATA").and_then(|d| sys::read_file(&sys::WidePath::join(&[&d], LOOKS), MAX_FILE));
    let (list, unread) = match file {
        None => (Vec::new(), ""),
        Some(b) => match looks::parse(&String::from_utf8_lossy(&b)) {
            Ok(v) => (v, ""),
            Err(Unread::Newer) => (Vec::new(), "The looks were saved by a newer launcher. Update the FurrVI menu."),
            Err(Unread::NotLooks) => (Vec::new(), "The saved looks can't be read. Save a look in the launcher again."),
        },
    };
    let garments = g.read_mod_text(GARMENTS).unwrap_or_default();
    let installed = garments.lines().filter_map(|l| l.split('|').next()).map(|n| String::from(n.trim())).filter(|n| !n.is_empty()).collect();
    viper::log!("outfits: {} saved look(s) read {unread}", list.len());
    let mut s = st.borrow_mut();
    s.list = list;
    s.unread = unread;
    s.installed = installed;
}

pub fn main_row() -> Row {
    Row::submenu("Outfits").description("The looks you saved in the launcher's Studio.")
}

pub fn page(g: &Game<'_>, st: &Shared) -> Page {
    load(g, st);
    Page::new(PAGE, "Outfits", rows(g, st))
}

pub fn rows(g: &Game<'_>, st: &Shared) -> Vec<Row> {
    let s = st.borrow();
    let me = g.player().map_or(0, |p| p.address());
    let mut rows: Vec<Row> = s
        .list
        .iter()
        .map(|l| {
            let worn = s.on.as_ref().is_some_and(|o| o.0 == me && o.1 == l.id);
            let lacks = missing(l, &s.installed);
            let about = match &s.note {
                Some((id, text)) if *id == l.id => text.clone(),
                _ if !lacks.is_empty() => needs(&lacks),
                _ => l.cannot.join(" "),
            };
            let detail = if worn && !l.lacks.is_empty() { "incomplete" } else if worn { "on" } else if !lacks.is_empty() { "not installed" } else { l.who_name.as_str() };
            Row::action(l.name.clone()).detail(detail).description(about)
        })
        .collect();
    if rows.is_empty() {
        let (label, why) = if s.unread.is_empty() {
            ("No saved looks", "Dress a character in the launcher's Studio and press Save Look. It shows here right away.")
        } else {
            ("Looks can't be read", s.unread)
        };
        rows.push(Row::action(label).description(why));
    }
    if s.own.as_ref().is_some_and(|o| o.0 == me) {
        let about = match &s.note {
            Some((id, text)) if id.is_empty() => text.clone(),
            _ => String::from("What this character wore before the first look."),
        };
        rows.push(Row::action("Own clothes back").description(about));
    }
    rows
}

fn missing(l: &Look, installed: &[String]) -> Vec<String> {
    l.needs.iter().filter(|n| !installed.contains(n)).cloned().collect()
}
fn needs(lacks: &[String]) -> String {
    alloc::format!("Needs {}: install it in the launcher's Studio first.", lacks.join(", "))
}

pub fn selected(g: &Game<'_>, st: &Shared, chars: &character::Shared, cl: &clothing::Shared, row: usize) -> Result<()> {
    if st.borrow().busy {
        return Ok(());
    }
    let (look, own, first) = {
        let s = st.borrow();
        (s.list.get(row).cloned(), s.own.clone(), s.list.len().max(1))
    };
    if let Some(l) = look {
        return wear(g, st, chars, cl, l);
    }
    if row == first && own.is_some() { own_back(g, st, chars, cl) } else { Ok(()) }
}

/// What was worn before the first look.
pub fn own_back(g: &Game<'_>, st: &Shared, chars: &character::Shared, cl: &clothing::Shared) -> Result<()> {
    let own = st.borrow().own.clone();
    let Some((ped, model, items)) = own else { return Ok(()) };
    let me = g.player()?;
    let why = if me.address() != ped || !me.model().is_ok_and(|m| m == model) {
        Some("Those clothes belong to another character.")
    } else {
        cannot_call().or_else(|| (!clothing::leave(g, cl)).then_some("Still changing clothes, try again in a moment."))
    };
    if let Some(why) = why {
        st.borrow_mut().say("", why);
        return Ok(());
    }
    st.borrow_mut().say("", "Putting your own clothes back...");
    let mut job = Job::new(String::new(), None, ped, Phase::Still);
    job.want = items;
    start(g, st, chars, job);
    Ok(())
}

// ---- one look ----------------------------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Debug)]
enum Phase {
    /// the player is becoming the look's character
    Switch,
    /// the ped is dressed and nothing is changing it
    Still,
    /// every single piece is known to the game: the files of the characters they come from
    Known,
    /// the files of the look and of the pieces are in. Nothing has changed on the ped until here
    Files,
    /// the game's look: its files, then the look itself
    Base,
    /// the game took the look: all of it is on
    Landed,
    /// the single pieces
    Pieces,
    /// the new pieces are on over the old ones, which come off now
    Over,
    /// exactly the wanted ones are on
    Check,
    /// and still are, a little later
    Again,
}

struct Job {
    /// the look's id ("": own clothes back)
    id: String,
    look: Option<Look>,
    /// the game's key of the base look
    key: Option<Key>,
    ped: usize,
    /// the character to go back to when it fails
    back_to: Option<u32>,
    /// what the ped wore when the job began, and the game's own capture of it (held, so its files stay loaded)
    before: Items,
    spare: Option<Outfit>,
    /// exactly what it should wear in the end
    want: Items,
    phase: Phase,
    t0: u64,
    /// (a mark of what is worn, since when it has been the same)
    still: (u64, u64),
    asked: Option<u64>,
    /// the step before was already tried twice
    second: bool,
    /// it failed, for this reason, and what was worn before is going back on
    restoring: Option<String>,
    /// its number in the log
    run: u32,
    /// the characters whose files its pieces need: (item, model key)
    kits: Vec<(u32, u64)>,
    /// when the files it needs were last asked for
    kept: Option<u64>,
    /// pieces already reported as known / as loaded
    known: Vec<u32>,
    loaded: Vec<u32>,
    /// something on the ped has been changed
    changed: bool,
    /// straight from what is worn to the look, without the base look in between
    direct: bool,
    outcome: Outcome,
}

pub fn wear(g: &Game<'_>, st: &Shared, chars: &character::Shared, cl: &clothing::Shared, look: Look) -> Result<()> {
    if look.custom_body.is_some() {
        return wear_custom_body(g, st, chars, cl, look);
    }
    let lacks = missing(&look, &st.borrow().installed);
    let refused = if !lacks.is_empty() {
        Some(needs(&lacks))
    } else if look.base == 0 || look.keep.is_empty() {
        Some(String::from("This look has no game ids. Press Update on it in the launcher."))
    } else if let Some(why) = cannot_call() {
        Some(String::from(why))
    } else if !clothing::leave(g, cl) {
        Some(String::from("Still changing clothes, try again in a moment."))
    } else {
        None
    };
    if let Some(why) = refused {
        st.borrow_mut().say(&look.id, why);
        return Ok(());
    }
    let me = g.player()?;
    let now = me.model().ok().and_then(|m| g.model_name_hash(m));
    let (id, who, who_name) = (look.id.clone(), look.who, look.who_name.clone());
    let mut job = Job::new(id.clone(), Some(look), me.address(), Phase::Still);
    job.kits = kits_of(g, chars, job.look.as_ref());
    if now == Some(who) {
        st.borrow_mut().say(&id, "Loading...");
    } else {
        if !become_character(g, chars, who) {
            st.borrow_mut().say(&id, alloc::format!("The game has no {who_name} to play as here."));
            return Ok(());
        }
        job.back_to = now;
        job.phase = Phase::Switch;
        st.borrow_mut().say(&id, alloc::format!("Bringing {who_name}..."));
    }
    start(g, st, chars, job);
    Ok(())
}

/// A Custom Body look is the entire registered ped, not a stock outfit plan.
/// Use the live roster for the configured Vodka instance and do not apply stock pieces.
fn wear_custom_body(g: &Game<'_>, st: &Shared, chars: &character::Shared, cl: &clothing::Shared, look: Look) -> Result<()> {
    let Some(file) = look.custom_body.clone() else { return Ok(()); };
    apply_custom_body(g, st, chars, cl, look.id, &file)
}

/// VicePeds' roster as its loader published it for the game this start runs (the launcher passes the folder only
/// when the roster was made for this game). None: no roster, so no Custom Body is usable here.
pub fn custom_roster() -> Option<String> {
    sys::env_var("FURRVI_VICEPEDS_DIR")
        .and_then(|dir| sys::read_file(&sys::WidePath::join(&[&dir], "\\loader\\list.txt"), MAX_FILE))
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

/// The one handler that puts a Custom Body on: Outfits (a look that names a body) and the Custom Bodies page both
/// call it. `id` is the row whose status line reports the result. A body that is not in this game's roster, or that
/// does not load, leaves the current appearance as it is (the new ped is only taken over once it is dressed).
pub fn apply_custom_body(g: &Game<'_>, st: &Shared, chars: &character::Shared, cl: &clothing::Shared, id: String, file: &str) -> Result<()> {
    if st.borrow().busy {
        return Ok(());
    }
    let lookup = custom_roster().and_then(|text| looks::custom_body_key(&text, file));
    let Some(key) = lookup else {
        st.borrow_mut().say(&id, "This Custom Body is not installed for this game. Nothing was changed. Install it in the launcher's Studio and restart the game.");
        return Ok(());
    };
    if !clothing::leave(g, cl) || character::is_loading(chars) {
        st.borrow_mut().say(&id, "Another character or outfit is still loading. Try again in a moment.");
        return Ok(());
    }
    if !character::switch_to_custom_body(g, chars, key) {
        st.borrow_mut().say(&id, "Could not start loading this Custom Body.");
        return Ok(());
    }
    st.borrow_mut().busy = true;
    st.borrow_mut().loading = Some(id.clone());
    st.borrow_mut().say(&id, "Loading Custom Body...");
    let state = st.clone();
    let character = chars.clone();
    let until = g.now_ms().saturating_add(SWITCH_MS);
    g.every(250, move |g| {
        if character::is_loading(&character) && g.now_ms() < until { return Ok(Flow::Continue); }
        let target = g.player().ok().filter(|p| p.model().is_ok_and(|m| m == Model::from_hash(key)));
        let mut state = state.borrow_mut();
        state.busy = false;
        state.loading = None;
        if let Some(ped) = target {
            state.on = Some((ped.address(), id.clone()));
            state.last = Some((id.clone(), Outcome::Complete));
            state.say(&id, "Custom Body on.");
        } else {
            state.last = Some((id.clone(), Outcome::Failed));
            state.say(&id, "The game could not load this Custom Body. Try again, or restart the game.");
        }
        Ok(Flow::Stop)
    });
    Ok(())
}

/// The Custom Body row whose body is loading now, if any.
pub fn loading_id(st: &Shared) -> Option<String> {
    st.borrow().loading.clone()
}

/// What the row `id` says now (the last result of a change it started), if anything.
pub fn note_of(st: &Shared, id: &str) -> Option<String> {
    st.borrow().note.as_ref().filter(|n| n.0 == id).map(|n| n.1.clone())
}

/// The look or body (`body:<file>`) the player's ped `me` wears now.
pub fn worn_id(st: &Shared, me: usize) -> Option<String> {
    st.borrow().on.as_ref().filter(|o| o.0 == me).map(|o| o.1.clone())
}

/// Stock body: back to the character the player was before the first Custom Body (or character switch). Refused,
/// with nothing changed, while another change is still loading.
pub fn stock_body(g: &Game<'_>, st: &Shared, chars: &character::Shared, cl: &clothing::Shared) {
    if st.borrow().busy || character::is_loading(chars) || !clothing::leave(g, cl) {
        st.borrow_mut().say(crate::bodies::STOCK, "Another character or outfit is still loading. Try again in a moment.");
        return;
    }
    let before = g.player().map_or(0, |p| p.address());
    character::restore(g, chars);
    let after = g.player().map_or(0, |p| p.address());
    let mut s = st.borrow_mut();
    if after != before {
        s.on = None;
        s.say(crate::bodies::STOCK, "Stock body back.");
    } else {
        s.say(crate::bodies::STOCK, "Already the stock body.");
    }
}

/// The model keys of the characters whose files this look's pieces need.
fn kits_of(g: &Game<'_>, chars: &character::Shared, look: Option<&Look>) -> Vec<(u32, u64)> {
    let Some(look) = look else { return Vec::new() };
    let key = |who: u32| {
        let own = character::CHARACTERS.iter().find(|c| g.model_name_hash(Model::from_hash(c.1)) == Some(who)).map(|c| c.1);
        own.or_else(|| CAST.iter().position(|c| c.0 == who).and_then(|i| character::cast_key(g, chars, i)))
    };
    look.kits
        .iter()
        .filter(|k| look.on.iter().any(|o| o.0 == k.0))
        .filter_map(|&(item, who)| {
            let k = key(who);
            if k.is_none() {
                viper::log!("outfits: {}: {} needs the files of model {who:08x}, which the game doesn't have", look.name, look.names([item].into_iter()));
            }
            k.map(|k| (item, k))
        })
        .collect()
}

/// Switches to the character whose model has this name hash, the way Set model does.
fn become_character(g: &Game<'_>, chars: &character::Shared, who: u32) -> bool {
    if let Some(i) = character::CHARACTERS.iter().position(|c| g.model_name_hash(Model::from_hash(c.1)) == Some(who)) {
        character::switch_to(g, chars, i);
        return true;
    }
    match CAST.iter().position(|c| c.0 == who) {
        Some(i) if character::cast_key(g, chars, i).is_some() => {
            character::switch_to_cast(g, chars, i);
            true
        }
        _ => false,
    }
}

fn start(g: &Game<'_>, st: &Shared, chars: &character::Shared, mut job: Job) {
    job.t0 = g.now_ms();
    {
        let mut s = st.borrow_mut();
        s.busy = true;
        s.runs = s.runs.wrapping_add(1);
        job.run = s.runs;
    }
    job.describe();
    let (st, chars) = (st.clone(), chars.clone());
    g.every(TICK_MS, move |g| {
        if step(g, &st, &chars, &mut job) == Flow::Continue {
            return Ok(Flow::Continue);
        }
        if let Some(o) = job.spare.take() {
            o.release(g);
        }
        viper::log!("outfits: #{} {}: RESULT {:?}", job.run, job.name(), job.outcome);
        let mut s = st.borrow_mut();
        s.busy = false;
        s.last = Some((job.id.clone(), job.outcome));
        s.version = s.version.wrapping_add(1);
        Ok(Flow::Stop)
    });
}

/// Keeps the files of the worn look's other characters asked for, as long as the ped that wears it is there.
fn keep_kits(g: &Game<'_>, st: &Shared) {
    {
        let mut s = st.borrow_mut();
        if s.keeping || s.kits.1.is_empty() {
            return;
        }
        s.keeping = true;
    }
    let st = st.clone();
    g.every(KEEP_WORN_MS, move |g| {
        let (ped, kits) = st.borrow().kits.clone();
        if kits.is_empty() || g.ped_at(ped).is_none() {
            let mut s = st.borrow_mut();
            s.kits = (0, Vec::new());
            s.keeping = false;
            return Ok(Flow::Stop);
        }
        kits.iter().for_each(|&k| {
            request_kit(k);
        });
        Ok(Flow::Continue)
    });
}

fn worn(g: &Game<'_>, p: &Ped<'_>) -> Items {
    let Ok(o) = Outfit::of(g, p) else { return Vec::new() };
    let v = o.items(g).iter().map(|i| (i.hash, i.variant)).collect();
    o.release(g);
    v
}
fn mark(items: &[(u32, u32)]) -> u64 {
    items.iter().fold(items.len() as u64 + 1, |h, i| h.rotate_left(7) ^ (((i.0 as u64) << 32) | i.1 as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15))
}
fn hexes(items: impl Iterator<Item = u32>) -> String {
    let mut s = String::new();
    for i in items {
        s.push_str(&alloc::format!(" {i:08x}"));
    }
    s
}

impl Job {
    fn names(&self, items: impl Iterator<Item = u32>) -> String {
        self.look.clone().unwrap_or_default().names(items)
    }
    fn new(id: String, look: Option<Look>, ped: usize, phase: Phase) -> Job {
        Job { id, look, key: None, ped, back_to: None, before: Vec::new(), spare: None, want: Vec::new(), phase, t0: 0, still: (0, 0), asked: None, second: false, restoring: None, run: 0, kits: Vec::new(), kept: None, known: Vec::new(), loaded: Vec::new(), changed: false, direct: false, outcome: Outcome::Failed }
    }
    /// What was asked for, piece by piece.
    fn describe(&self) {
        let Some(l) = &self.look else { return viper::log!("outfits: #{} own clothes back: {} items", self.run, self.want.len()) };
        viper::log!("outfits: #{} {}: base look {:08x}, {} of its items stay, off{}, {} single piece(s)", self.run, l.name, l.base, l.keep.len(), hexes(l.off.iter().copied()), l.on.len());
        for &(item, variant) in &l.on {
            let kit = self.kits.iter().find(|k| k.0 == item).map_or(String::from("the files that are loaded anyway"), |k| alloc::format!("the files of model {:016x}", k.1));
            viper::log!("outfits: #{} {}:   piece {} = item {item:08x} variant {variant:08x}, from {kit}", self.run, l.name, l.names([item].into_iter()));
        }
    }
    /// Asks for everything this job needs again, every second: files nobody asks for are dropped.
    fn keep(&mut self, g: &Game<'_>, p: &Ped<'_>) {
        if self.kept.is_some_and(|t| g.now_ms().saturating_sub(t) < KEEP_MS) {
            return;
        }
        self.kept = Some(g.now_ms());
        let mut models: Vec<u64> = self.kits.iter().map(|k| k.1).collect();
        models.sort_unstable();
        models.dedup();
        for m in models {
            if !request_kit(m) {
                viper::log!("outfits: #{} {}: the game has no files to load for model {m:016x}", self.run, self.name());
            }
        }
        self.needed().into_iter().filter_map(|(i, v)| piece_key(p, i, v)).for_each(|k| request(&k));
        if let Some(k) = self.key.as_ref().filter(|_| matches!(self.phase, Phase::Known | Phase::Files)) {
            request(k);
        }
    }
    /// These pieces can't be had: the look goes on without them, and says so. Only before anything changed.
    fn leave_out(&mut self, gone: Vec<(u32, String)>) {
        let run = self.run;
        let Some(l) = self.look.as_mut() else { return };
        for (item, why) in gone {
            let name = l.names([item].into_iter());
            viper::log!("outfits: #{run} {}: LEFT OUT {name} ({item:08x}): {why}", l.name);
            l.on.retain(|o| o.0 != item);
            l.lacks.push(name.clone());
            l.cannot.push(alloc::format!("{name}: {why}."));
        }
    }
    /// Every piece that has to be known and loaded before the change: the look's own, and on the straight way whatever else
    /// of it is not worn yet.
    fn needed(&self) -> Items {
        let mut v = self.look.as_ref().map_or(Vec::new(), |l| l.on.clone());
        if self.direct {
            v.extend(looks::change(&self.before, &self.want).1.into_iter().filter(|w| !self.look.as_ref().is_some_and(|l| l.on.iter().any(|o| o.0 == w.0))));
        }
        v
    }
    /// The straight way is not possible: the look of the game goes on first.
    fn not_direct(&mut self, why: &str, items: &[u32]) {
        viper::log!("outfits: #{} {}: the base look has to go on first, {why}:{}", self.run, self.name(), hexes(items.iter().copied()));
        self.direct = false;
    }
    fn name(&self) -> &str {
        self.look.as_ref().map_or("own clothes", |l| l.name.as_str())
    }
    fn go(&mut self, g: &Game<'_>, phase: Phase) -> Flow {
        viper::log!("outfits: #{} {}: {:?} done after {} ms, now {phase:?}", self.run, self.name(), self.phase, g.now_ms().saturating_sub(self.t0));
        self.phase = phase;
        self.t0 = g.now_ms();
        self.still = (0, 0);
        self.asked = None;
        Flow::Continue
    }
    /// Whether the files have to be asked for (again): at once, then every second.
    fn ask(&mut self, g: &Game<'_>) -> bool {
        let due = self.asked.is_none_or(|t| g.now_ms().saturating_sub(t) >= 1_000);
        if due {
            self.asked = Some(g.now_ms());
        }
        due
    }
    /// Whether the ped has worn the same things for [`STILL_MS`].
    fn still(&mut self, g: &Game<'_>, now: &[(u32, u32)]) -> bool {
        let m = mark(now);
        if self.still.0 != m {
            self.still = (m, g.now_ms());
        }
        now.len() >= MIN_DRESSED && g.now_ms().saturating_sub(self.still.1) >= STILL_MS
    }
    /// The step failed: back to who was played and what was worn before, or the end when it was going back already.
    fn fail(&mut self, g: &Game<'_>, st: &Shared, chars: &character::Shared, why: String) -> Flow {
        const LOST: &str = "Your clothes did not come back whole: use Player, Set model to bring a fresh copy.";
        viper::log!("outfits: #{} {}: FAILED in {:?}, {}: {why}", self.run, self.name(), self.phase, if self.restoring.is_some() { "while putting the old clothes back" } else if self.changed { "ROLLING BACK" } else { "nothing was changed" });
        if let Some(first) = self.restoring.take() {
            // the last way: the game's own capture of what was worn, as it is
            if let (Some(o), Some(p)) = (self.spare.take(), g.ped_at(self.ped)) {
                let (st2, id, first2) = (st.clone(), self.id.clone(), first.clone());
                let r = o.apply_as_is(g, &p, move |g, r| {
                    o.release(g);
                    st2.borrow_mut().say(&id, alloc::format!("{first2} {}", if r.is_ok() { "Your clothes are back." } else { LOST }));
                    Ok(())
                });
                if r.is_ok() {
                    return Flow::Stop;
                }
                o.release(g);
            }
            st.borrow_mut().say(&self.id, alloc::format!("{first} {LOST}"));
            return Flow::Stop;
        }
        if let Some(back) = self.back_to {
            let ok = become_character(g, chars, back);
            st.borrow_mut().say(&self.id, if ok { alloc::format!("{why} Going back to who you played.") } else { why });
            return Flow::Stop;
        }
        if self.before.is_empty() || !self.changed {
            st.borrow_mut().say(&self.id, alloc::format!("{why} Nothing was changed."));
            return Flow::Stop;
        }
        st.borrow_mut().say(&self.id, alloc::format!("{why} Putting your clothes back..."));
        self.restoring = Some(why);
        self.second = false;
        self.want = self.before.clone();
        self.go(g, Phase::Pieces)
    }
}

fn step(g: &Game<'_>, st: &Shared, chars: &character::Shared, j: &mut Job) -> Flow {
    let el = g.now_ms().saturating_sub(j.t0);
    if j.phase == Phase::Switch {
        let (who, name) = j.look.as_ref().map_or((0, String::new()), |l| (l.who, l.who_name.clone()));
        let there = g.player().ok().filter(|p| !character::is_loading(chars) && p.model().ok().and_then(|m| g.model_name_hash(m)) == Some(who));
        return match there {
            Some(p) => {
                j.ped = p.address();
                j.go(g, Phase::Still)
            }
            None if el > SWITCH_MS => {
                j.back_to = None;
                j.fail(g, st, chars, alloc::format!("{name} didn't appear."))
            }
            None => Flow::Continue,
        };
    }
    // the player has to stay this ped until the end: someone else is never dressed
    let Some(p) = g.ped_at(j.ped).filter(|_| g.player().is_ok_and(|m| m.address() == j.ped)) else {
        st.borrow_mut().say(&j.id, "Stopped: you are playing someone else now.");
        return Flow::Stop;
    };
    let now = worn(g, &p);
    if j.look.is_some() && j.phase != Phase::Still {
        j.keep(g, &p);
    }
    match j.phase {
        Phase::Switch => Flow::Continue,
        Phase::Still => {
            if !j.still(g, &now) {
                return if el > SETTLE_MS { j.fail(g, st, chars, String::from("The character's clothes keep changing.")) } else { Flow::Continue };
            }
            viper::log!("outfits: #{} {}: ped {:#x} wears {} items:{}", j.run, j.name(), j.ped, now.len(), hexes(now.iter().map(|i| i.0)));
            j.before = now;
            j.spare = Outfit::of(g, &p).ok();
            if let Some(o) = j.spare {
                let _ = o.stream(g);
            }
            let Some(base) = j.look.as_ref().map(|l| l.base) else { return j.go(g, Phase::Pieces) };
            if let Some((t, printed)) = j.look.as_ref().and_then(|l| l.target().map(|t| (looks::with_own(t, &j.before, &l.own), l.printed))) {
                let (off, on) = looks::change(&j.before, &t);
                viper::log!("outfits: #{} {}: {} items in the end; now off{} | on{}", j.run, j.name(), t.len(), hexes(off.iter().copied()), hexes(on.iter().map(|i| i.0)));
                j.want = t;
                j.direct = !printed;
            }
            if !j.direct {
                j.not_direct("no full list, or a print that comes with it", &[]);
            }
            match table_key(&p, base) {
                Ok(k) => {
                    j.key = Some(k);
                    st.borrow_mut().say(&j.id, "Loading...");
                    j.go(g, Phase::Known)
                }
                Err(why) => j.fail(g, st, chars, why),
            }
        }
        Phase::Known => {
            let Some(look) = j.look.clone() else { return Flow::Stop };
            let mut unknown = Vec::new();
            let open: Vec<(u32, u32)> = j.needed().into_iter().filter(|o| !j.known.contains(&o.0)).collect();
            for (item, variant) in open {
                match piece_key(&p, item, variant) {
                    Some(k) => {
                        viper::log!("outfits: #{} {}: {} ({item:08x}) is known after {el} ms, key {}", j.run, look.name, look.names([item].into_iter()), k.text());
                        j.known.push(item);
                    }
                    None => unknown.push((item, variant)),
                }
            }
            // a hidden part of the base look the game has no key for: that look brings it along
            let (unknown, parts): (Vec<_>, Vec<_>) = unknown.into_iter().partition(|u| look.on.iter().any(|o| o.0 == u.0));
            if !parts.is_empty() {
                j.not_direct("no key for", &parts.iter().map(|i| i.0).collect::<Vec<_>>());
            }
            // only the files of another character can still make a piece known
            let (hope, lost): (Vec<_>, Vec<_>) = unknown.into_iter().partition(|u| el <= KIT_MS && j.kits.iter().any(|k| k.0 == u.0));
            if !lost.is_empty() {
                let gone: Vec<(u32, String)> = lost.into_iter().map(|(i, v)| (i, why_unknown(&p, i, v, j.kits.iter().any(|k| k.0 == i)))).collect();
                let names = look.names(gone.iter().map(|g| g.0));
                j.leave_out(gone);
                if j.look.as_ref().is_some_and(|l| l.on.is_empty()) {
                    return j.fail(g, st, chars, alloc::format!("Not put on, the game doesn't know: {names}."));
                }
            }
            if hope.is_empty() { j.go(g, Phase::Files) } else { Flow::Continue }
        }
        Phase::Files => {
            let (Some(look), Some(key)) = (j.look.clone(), j.key) else { return Flow::Stop };
            let mut waiting = Vec::new();
            let open: Vec<(u32, u32)> = j.needed().into_iter().filter(|o| !j.loaded.contains(&o.0)).collect();
            for (item, variant) in open {
                if piece_key(&p, item, variant).is_some_and(|k| resident(&k)) {
                    viper::log!("outfits: #{} {}: {} ({item:08x}) is loaded after {el} ms", j.run, look.name, look.names([item].into_iter()));
                    j.loaded.push(item);
                } else {
                    waiting.push(item);
                }
            }
            if waiting.is_empty() {
                if j.direct {
                    // pieces may have been left out since
                    j.want = looks::with_own(look.target().unwrap_or_default(), &j.before, &look.own);
                    j.second = false;
                    return j.go(g, Phase::Pieces);
                }
                return if resident(&key) || el >= 750 { j.go(g, Phase::Base) } else { Flow::Continue };
            }
            if el <= LOAD_MS {
                return Flow::Continue;
            }
            let (waiting, parts): (Vec<u32>, Vec<u32>) = waiting.into_iter().partition(|w| look.on.iter().any(|o| o.0 == *w));
            if !parts.is_empty() {
                j.not_direct("not loaded", &parts);
            }
            if waiting.is_empty() {
                return Flow::Continue;
            }
            let names = look.names(waiting.iter().copied());
            j.leave_out(waiting.into_iter().map(|i| (i, String::from("its files didn't load"))).collect());
            if j.look.as_ref().is_some_and(|l| l.on.is_empty()) {
                return j.fail(g, st, chars, alloc::format!("Not put on, didn't load: {names}."));
            }
            Flow::Continue
        }
        Phase::Base => {
            let Some(key) = j.key else { return Flow::Stop };
            let there = resident(&key);
            if !there && j.ask(g) {
                request(&key);
            }
            if (there || el >= 750) && dress_whole(&p, &key) {
                viper::log!("outfits: #{} {}: the game took the base look (key {}) after {el} ms", j.run, j.name(), key.text());
                j.changed = true;
                return j.go(g, Phase::Landed);
            }
            if el > LOAD_MS { j.fail(g, st, chars, String::from("The game didn't load this look.")) } else { Flow::Continue }
        }
        Phase::Landed => {
            let Some(look) = j.look.clone() else { return Flow::Stop };
            // all of it: what stays and what comes off in the next step
            let gone: Vec<u32> = look.keep.iter().chain(&look.off).copied().filter(|k| !now.iter().any(|n| n.0 == *k)).collect();
            // with the full list there is nothing to wait for: the pieces go on as soon as the base look is
            let full = look.target();
            if gone.is_empty() && (full.is_some() || j.still(g, &now)) {
                let put = Some(&st.borrow().put).filter(|p| p.0 == j.ped).map_or(Vec::new(), |p| p.1.clone());
                j.want = looks::with_own(full.unwrap_or_else(|| looks::wanted(&now, &look, &put)), &j.before, &look.own);
                j.second = false;
                return j.go(g, Phase::Pieces);
            }
            if el <= LANDED_MS {
                return Flow::Continue;
            }
            viper::log!("outfits: #{} {}: the base look is on without{}", j.run, j.name(), hexes(gone.iter().copied()));
            if gone.is_empty() || j.second {
                return j.fail(g, st, chars, alloc::format!("Not put on, the game left out: {}.", j.names(gone.iter().copied())));
            }
            j.second = true;
            j.go(g, Phase::Base)
        }
        Phase::Pieces => {
            let (off, on) = looks::change(&now, &j.want);
            let mut keys = Vec::new();
            for &(item, variant) in &on {
                match piece_key(&p, item, variant) {
                    Some(k) => keys.push(k),
                    None => return j.fail(g, st, chars, alloc::format!("Not put on, the game has no version for this body of: {}.", j.names([item].into_iter()))),
                }
            }
            let waiting: Vec<&Key> = keys.iter().filter(|k| !resident(k)).collect();
            if !waiting.is_empty() {
                if j.ask(g) {
                    waiting.iter().for_each(|k| request(k));
                }
                return if el > LOAD_MS { j.fail(g, st, chars, alloc::format!("Not put on, didn't load: {}.", j.names(waiting.iter().map(|k| k.id())))) } else { Flow::Continue };
            }
            viper::log!("outfits: #{} {}: off{} | on{}", j.run, j.name(), hexes(off.iter().copied()), hexes(on.iter().map(|i| i.0)));
            j.changed = true;
            {
                let mut s = st.borrow_mut();
                if s.put.0 != j.ped {
                    s.put = (j.ped, Vec::new());
                }
                s.put.1.extend(on.iter().map(|i| i.0));
                s.put.1.sort_unstable();
                s.put.1.dedup();
            }
            // the new goes on over the old, which comes off once the new is there. Only a second try, after the game would not
            // have both at once, undresses first. A piece that only changes its variant waits for the next step too
            let over = !j.second;
            if !over {
                for &h in &off {
                    let _ = p.take_off(h);
                }
            }
            let mut refused = Vec::new();
            for k in keys.iter().filter(|k| !over || !off.contains(&k.id())) {
                let took = dress_piece(g, &p, k);
                viper::log!("outfits: #{} {}:   {} ({:08x}): the game {}", j.run, j.name(), j.names([k.id()].into_iter()), k.id(), if took { "took it" } else { "REFUSED it" });
                if !took {
                    refused.push(k.id());
                }
            }
            if over {
                if !refused.is_empty() {
                    viper::log!("outfits: #{} {}: not over what is worn:{}", j.run, j.name(), hexes(refused.iter().copied()));
                    j.second = true;
                    return j.go(g, Phase::Pieces);
                }
                return j.go(g, Phase::Over);
            }
            if !refused.is_empty() {
                return j.fail(g, st, chars, alloc::format!("Not put on, the game refused: {}.", j.names(refused.iter().copied())));
            }
            j.go(g, Phase::Check)
        }
        Phase::Over => {
            let (off, on) = looks::change(&now, &j.want);
            let late: Vec<(u32, u32)> = on.iter().copied().filter(|o| !off.contains(&o.0)).collect();
            if !late.is_empty() {
                j.still = (0, 0);
                if el > LANDED_MS {
                    viper::log!("outfits: #{} {}: did not go on over what is worn:{}", j.run, j.name(), hexes(late.iter().map(|i| i.0)));
                    j.second = true;
                    return j.go(g, Phase::Pieces);
                }
                // a game that is still busy with the character lets a change drop without a word
                if el >= 1_000 && j.ask(g) {
                    late.iter().filter_map(|&(i, v)| piece_key(&p, i, v)).for_each(|k| {
                        dress_piece(g, &p, &k);
                    });
                }
                return Flow::Continue;
            }
            if j.still.0 == 0 {
                j.still = (1, g.now_ms());
            }
            if g.now_ms().saturating_sub(j.still.1) < OVER_MS {
                return Flow::Continue;
            }
            viper::log!("outfits: #{} {}: the new pieces are on after {el} ms; now off{}", j.run, j.name(), hexes(off.iter().copied()));
            for &h in &off {
                let _ = p.take_off(h);
            }
            // the same piece in another variant
            for k in on.iter().filter_map(|&(i, v)| piece_key(&p, i, v)) {
                let took = dress_piece(g, &p, &k);
                viper::log!("outfits: #{} {}:   {} ({:08x}) in its other variant: the game {}", j.run, j.name(), j.names([k.id()].into_iter()), k.id(), if took { "took it" } else { "REFUSED it" });
            }
            j.go(g, Phase::Check)
        }
        Phase::Check | Phase::Again => {
            let (extra, lost) = looks::change(&now, &j.want);
            let good = extra.is_empty() && lost.is_empty();
            if j.phase == Phase::Check && good {
                return j.go(g, Phase::Again);
            }
            if el < (if j.phase == Phase::Check { LANDED_MS } else { AGAIN_MS }) {
                return Flow::Continue;
            }
            if good {
                return finish(g, st, j, p.model().ok(), now.len());
            }
            viper::log!("outfits: #{} {}: {:?}: read back {} items: still on{} | not on{}", j.run, j.name(), j.phase, now.len(), hexes(extra.iter().copied()), hexes(lost.iter().map(|i| i.0)));
            let turned: Vec<(u32, u32, u32)> = lost.iter().filter_map(|l| now.iter().find(|n| n.0 == l.0).map(|n| (l.0, l.1, n.1))).collect();
            for t in &turned {
                viper::log!("outfits: #{} {}:   {} ({:08x}) is on in variant {:08x}, asked for {:08x}", j.run, j.name(), j.names([t.0].into_iter()), t.0, t.2, t.1);
            }
            // once more, piece by piece: only what is wrong is touched
            if !j.second {
                j.second = true;
                return j.go(g, Phase::Pieces);
            }
            // everything is on, one piece or more in another variant than asked for: no reason to undress, but not complete
            if j.restoring.is_none() && turned.len() == lost.len() && extra.iter().all(|e| turned.iter().any(|t| t.0 == *e)) {
                j.leave_out(turned.iter().map(|t| (t.0, String::from("the game put it on in another version"))).collect());
                return finish(g, st, j, p.model().ok(), now.len());
            }
            let why = if lost.is_empty() { alloc::format!("Not put on, these would not come off: {}.", hexes(extra.iter().copied())) } else { alloc::format!("Not put on, went missing again: {}.", j.names(lost.iter().map(|i| i.0))) };
            j.fail(g, st, chars, why)
        }
    }
}

fn finish(g: &Game<'_>, st: &Shared, j: &mut Job, model: Option<Model>, n: usize) -> Flow {
    viper::log!("outfits: #{} {}: read back twice: {n} items, {}", j.run, j.name(), if j.restoring.is_some() { "the clothes from before are on again" } else { "every planned one is on" });
    let mut s = st.borrow_mut();
    if let Some(why) = &j.restoring {
        s.say(&j.id, alloc::format!("{why} Your clothes are back."));
        return Flow::Stop;
    }
    let Some(look) = &j.look else {
        s.own = None;
        s.on = None;
        s.note = None;
        s.kits = (0, Vec::new());
        j.outcome = Outcome::Complete;
        return Flow::Stop;
    };
    j.outcome = if look.lacks.is_empty() { Outcome::Complete } else { Outcome::Incomplete };
    let mut kits: Vec<u64> = j.kits.iter().filter(|k| look.on.iter().any(|o| o.0 == k.0)).map(|k| k.1).collect();
    kits.sort_unstable();
    kits.dedup();
    s.kits = (j.ped, kits);
    // what was worn before the first look stays the way back
    if let Some(m) = model.filter(|m| !s.own.as_ref().is_some_and(|o| o.0 == j.ped && o.1 == *m)) {
        s.own = Some((j.ped, m, j.before.clone()));
    }
    s.on = Some((j.ped, j.id.clone()));
    let text = if !look.lacks.is_empty() { alloc::format!("INCOMPLETE, missing: {}. {}", look.lacks.join(", "), look.cannot.join(" ")) } else if look.cannot.is_empty() { String::from("On.") } else { alloc::format!("On. {}", look.cannot.join(" ")) };
    s.say(&j.id, text);
    drop(s);
    keep_kits(g, st);
    Flow::Stop
}

// ---- the game's routines (1.0.2.1) ---------------------------------------------------------------------------------------

const BUILD: u32 = 1_794_606_036;
const MODEL_INFO: u32 = 0x000B_F810;
const DEFAULT_LOOK: u32 = 0x05B5_6080;
const OUTFIT_RECORD: u32 = 0x0277_8940;
const DIRECT_EQUIP: u32 = 0x019E_4E60;
const RESIDENT: u32 = 0x019E_4DD0;
const REQUEST: u32 = 0x007A_0E80;
const ITEM_KEY: u32 = 0x01A6_7930;
// the three questions ItemKey asks before it gives a key (read in the game's code, 2026-12-15)
const IS_LOOK: u32 = 0x03E4_79C0;
const IS_KNOWN: u32 = 0x01A6_7880;
const HAS_VARIANT: u32 = 0x03E4_7940;
/// the script command that puts a loaded piece on the ped and records it in its look
const CMD_WEAR: u64 = 0x33E8_0177_B03D_A5B6;
#[rustfmt::skip]
const SIGS: [(&str, u32, &[u8]); 10] = [
    ("IsWholeLook", IS_LOOK, &[0x48, 0x83, 0xEC, 0x28, 0xE8, 0xB7, 0xB0, 0x88, 0xFC, 0x48, 0x85, 0xC0, 0x0F, 0x95, 0xC0]),
    ("IsItemKnown", IS_KNOWN, &[0x48, 0x83, 0xEC, 0x28, 0xE8, 0x27, 0xE7, 0x5F, 0xFE, 0x48, 0x85, 0xC0, 0x0F, 0x95, 0xC0]),
    ("HasVariant", HAS_VARIANT, &[0x56, 0x53, 0x48, 0x83, 0xEC, 0x28, 0x44, 0x89, 0xC6, 0x89, 0xCB, 0xE8, 0x60, 0xE6, 0x21, 0xFC]),
    ("ModelInfo", MODEL_INFO, &[0x56, 0x57, 0x55, 0x53, 0x48, 0x85, 0xC9, 0x74, 0x4B, 0x44, 0x8B, 0x15]),
    ("DefaultLook", DEFAULT_LOOK, &[0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x28, 0x48, 0x89, 0xCE, 0xC7, 0x41, 0x08, 0x00, 0x00, 0x03, 0xFF]),
    ("OutfitRecord", OUTFIT_RECORD, &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x30, 0x48, 0x8D, 0x74, 0x24, 0x28, 0x48, 0x89, 0xCA]),
    ("DirectEquipItem", DIRECT_EQUIP, &[0x56, 0x57, 0x53, 0x48, 0x81, 0xEC, 0x90, 0x00, 0x00, 0x00, 0x48, 0x8B, 0xB4, 0x24, 0xD8, 0x00, 0x00, 0x00]),
    ("IsMetaPedAssetResident", RESIDENT, &[0x56, 0x57, 0x48, 0x83, 0xEC, 0x28, 0x48, 0x89, 0xCE, 0x48, 0x8D, 0x7C, 0x24, 0x20]),
    ("RequestMetaPedAsset", REQUEST, &[0x56, 0x57, 0x48, 0x83, 0xEC, 0x78, 0x4C, 0x89, 0xC8, 0x4C, 0x8B, 0x8C, 0x24, 0xB8, 0x00, 0x00, 0x00, 0x48, 0x89, 0xCF]),
    ("BuildItemKey", ITEM_KEY, &[0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x28, 0x44, 0x89, 0xC0, 0x44, 0x89, 0xC5, 0x89, 0x11, 0x44, 0x89, 0x49, 0x04, 0x66, 0xC7, 0x41, 0x09]),
];
type ModelFn = unsafe extern "win64" fn(u64, *mut u32, u8) -> usize;
type LookFn = unsafe extern "win64" fn(*mut u8, u32, u32) -> *mut u8;
type RecordFn = unsafe extern "win64" fn(*const u8) -> usize;
type EquipFn = unsafe extern "win64" fn(usize, *const u8, u8, u64, *const u8, *const u8) -> u8;
type ResidentFn = unsafe extern "win64" fn(*const u8) -> u8;
type RequestFn = unsafe extern "win64" fn(*mut u8, *const u8, u32, *const f32, *const u8, *const u8) -> *mut u8;
type ItemKeyFn = unsafe extern "win64" fn(*mut u8, u32, u32, u32);
/// (body, item) -> 0/1
type AskFn = unsafe extern "win64" fn(u32, u32) -> u8;
/// (body, item, variant) -> 0/1
type AskVariantFn = unsafe extern "win64" fn(u32, u32, u32) -> u8;

/// A look's or a piece's 12-byte key, where the game reads it with aligned loads.
#[derive(Clone, Copy)]
#[repr(C, align(16))]
struct Key([u8; 16]);
impl Key {
    fn id(&self) -> u32 {
        u32::from_le_bytes([self.0[0], self.0[1], self.0[2], self.0[3]])
    }
    /// Its three numbers, as the other tools write them.
    fn text(&self) -> String {
        let n = |i: usize| u32::from_le_bytes([self.0[i], self.0[i + 1], self.0[i + 2], self.0[i + 3]]);
        alloc::format!("{:08x}:{:08x}:{:08x}", n(0), n(4), n(8))
    }
}
#[repr(C, align(16))]
struct Pos([f32; 4]);
/// Two empty 32-byte delegates (the game copies each as 32 bytes).
#[repr(C, align(16))]
struct Nobody([[u64; 4]; 2]);
impl Nobody {
    const NEW: Nobody = Nobody([[0; 4]; 2]);
    fn at(&self, i: usize) -> *const u8 {
        self.0[i].as_ptr() as *const u8
    }
}

/// Why the routines must not be called here, if so.
fn cannot_call() -> Option<&'static str> {
    const WHY: &str = "This game version isn't supported for outfits (see viper.log).";
    let stamp = link::game_timestamp();
    if stamp != BUILD {
        viper::log!("outfits: game build stamp {stamp} is not 1.0.2.1's {BUILD}");
        return Some(WHY);
    }
    for (name, rva, sig) in SIGS {
        // SAFETY: the game's own code section, mapped and readable for the life of the process.
        let have = unsafe { core::slice::from_raw_parts(link::game_addr(rva) as *const u8, sig.len()) };
        if have != sig {
            viper::log!("outfits: {name} at {rva:#x} reads {have:02x?}, expected {sig:02x?}");
            return Some(WHY);
        }
    }
    None
}

/// The key of look `id` in the table of the ped's model.
fn table_key(p: &Ped<'_>, id: u32) -> core::result::Result<Key, String> {
    let model = p.model().map(|m| m.hash()).unwrap_or(0);
    // SAFETY: routines checked by `cannot_call`; `p` is the live player ped; its model record sits at +0x20.
    let (info, record, number) = unsafe {
        let info = core::ptr::read_unaligned((p.address() + 0x20) as *const usize);
        let mut n: u32 = 0x3F_FFFF;
        let record = core::mem::transmute::<usize, ModelFn>(link::game_addr(MODEL_INFO))(model, &mut n, 1);
        (info, record, n & 0x3F_FFFF)
    };
    if record == 0 || number == 0x3F_FFFF || record != info {
        viper::log!("outfits: model {model:016x}: record {record:#x}, ped's {info:#x}, number {number}");
        return Err(String::from("The game's data for this character isn't where it should be."));
    }
    let mut n = 0;
    for i in 0..1024u32 {
        let mut k = Key([0; 16]);
        // SAFETY: as above; the routine bound-checks the index and writes id 0 past the last look.
        unsafe { core::mem::transmute::<usize, LookFn>(link::game_addr(DEFAULT_LOOK))(k.0.as_mut_ptr(), number, i) };
        match k.id() {
            0 => break,
            got if got == id => return Ok(k),
            _ => n += 1,
        }
    }
    viper::log!("outfits: look {id:08x} is not among the {n} of model {model:016x}");
    Err(String::from("The game doesn't know the outfit this look starts from. Press Update on it in the launcher."))
}

/// Which of the game's two bodies the ped has (its model record at +0x20, the kind at +0x264 of that).
fn body_of(p: &Ped<'_>) -> Option<u32> {
    // SAFETY: `p` is the live player ped.
    unsafe {
        let info = core::ptr::read_unaligned((p.address() + 0x20) as *const usize);
        if info <= 0x1_0000 {
            return None;
        }
        let kind = core::ptr::read_unaligned((info + 0x264) as *const u32);
        Some((kind != 0 && kind != 0xF6A7_0676) as u32)
    }
}

/// The key of one piece for the ped's body, as the game's StreamAndEquipItem builds it.
fn piece_key(p: &Ped<'_>, item: u32, variant: u32) -> Option<Key> {
    let mut k = Key([0; 16]);
    let body = body_of(p)?;
    // SAFETY: checked routine, aligned key.
    unsafe { core::mem::transmute::<usize, ItemKeyFn>(link::game_addr(ITEM_KEY))(k.0.as_mut_ptr(), item, body, variant) };
    // an item the game doesn't know for this body, or not in this variant, comes back empty
    if k.id() != item {
        return None;
    }
    k.0[10] = 0x0F; // every level of detail
    Some(k)
}

/// Why a piece has no key: the questions the game's own routine asks, in its order.
fn why_unknown(p: &Ped<'_>, item: u32, variant: u32, asked_kit: bool) -> String {
    let Some(body) = body_of(p) else { return String::from("this character has no model record") };
    // SAFETY: checked routines that only look the item up.
    let (look, known, has) = unsafe {
        (
            core::mem::transmute::<usize, AskFn>(link::game_addr(IS_LOOK))(body, item) != 0,
            core::mem::transmute::<usize, AskFn>(link::game_addr(IS_KNOWN))(body, item) != 0,
            core::mem::transmute::<usize, AskVariantFn>(link::game_addr(HAS_VARIANT))(body, item, variant) != 0,
        )
    };
    if look {
        String::from("its number is a whole outfit, not a piece")
    } else if !known && asked_kit {
        String::from("the files of the character it belongs to didn't load")
    } else if !known {
        String::from("the game has it only in another character's files")
    } else if !has {
        alloc::format!("the game has no variant {variant:08x} of it")
    } else {
        String::from("the game gave no key for it")
    }
}

/// Asks for the files of a ped model (by its first look), which make the pieces only they define known to the game. They
/// stay as long as somebody keeps asking. False: the game has no such model, or it has no look.
fn request_kit(model: u64) -> bool {
    let mut k = Key([0; 16]);
    // SAFETY: routines checked by `cannot_call`; an unknown model gives record 0, a model without looks the empty key.
    unsafe {
        let mut n: u32 = 0x3F_FFFF;
        let record = core::mem::transmute::<usize, ModelFn>(link::game_addr(MODEL_INFO))(model, &mut n, 1);
        if record == 0 || n & 0x3F_FFFF == 0x3F_FFFF {
            return false;
        }
        core::mem::transmute::<usize, LookFn>(link::game_addr(DEFAULT_LOOK))(k.0.as_mut_ptr(), n & 0x3F_FFFF, 0);
    }
    if k.id() == 0 {
        return false;
    }
    request(&k);
    true
}

fn resident(k: &Key) -> bool {
    // SAFETY: checked routine, aligned key.
    unsafe { core::mem::transmute::<usize, ResidentFn>(link::game_addr(RESIDENT))(k.0.as_ptr()) != 0 }
}

fn request(k: &Key) {
    let (mut out, pos, none) = (Key([0; 16]), Pos([0.0; 4]), Nobody::NEW);
    // SAFETY: checked routine; aligned key, position and empty delegates, the game's own fire-and-forget form.
    unsafe { core::mem::transmute::<usize, RequestFn>(link::game_addr(REQUEST))(out.0.as_mut_ptr(), k.0.as_ptr(), 0, pos.0.as_ptr(), none.at(0), none.at(1)) };
}

/// Puts the whole look on, once its files are in (false: not yet, nothing changed).
fn dress_whole(p: &Ped<'_>, k: &Key) -> bool {
    let none = Nobody::NEW;
    // SAFETY: checked routines; the record is 0 until the look's files are in, and holds its stamp at +0x3D8.
    unsafe {
        let record = core::mem::transmute::<usize, RecordFn>(link::game_addr(OUTFIT_RECORD))(k.0.as_ptr());
        if record <= 0x1_0000 {
            return false;
        }
        let stamp = core::ptr::read_unaligned((record + 0x3D8) as *const u64);
        core::mem::transmute::<usize, EquipFn>(link::game_addr(DIRECT_EQUIP))(p.address(), k.0.as_ptr(), 2, stamp, none.at(0), none.at(1)) != 0
    }
}

/// Puts one loaded piece on, through the game's script command.
fn dress_piece(g: &Game<'_>, p: &Ped<'_>, k: &Key) -> bool {
    let Ok(h) = p.entity().handle() else { return false };
    let b = &k.0;
    let mut a = Args::new();
    a.handle(h).u64(u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]));
    a.u64(u32::from_le_bytes([b[8], b[9], b[10], b[11]]) as u64).bool(true);
    // SAFETY: (ped, 12-byte key in two slots, bool) -> bool, the command `Outfit::apply` uses for a whole outfit.
    unsafe { g.call_by_hash(CMD_WEAR, &a, 1) }.is_some_and(|r| r.bool())
}
