//! The launcher's window: what viper.exe shows instead of a console. A small native window with the
//! steps (done, current, to do), a progress bar and a status line. Before the game starts it
//! offers Play (taken by itself after a short countdown), Without mods and Mods folder. It closes
//! itself once the game's own window is up (and brings that window to the front); on a problem it
//! shows what went wrong, with "Open log" and "Close".
//!
//! The window runs on its own thread with its own message loop, so the work (and the game, which
//! VIctory runs in this process) stays on the main thread. The main thread talks to it by posting
//! messages; [`Progress`] wraps that.

use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateFontW, CreateSolidBrush, GetSysColor, SetBkMode, SetTextColor, COLOR_WINDOW, HDC, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::{
    ICC_LINK_CLASS, NMHDR, NMLINK, NM_CLICK, NM_RETURN,
    InitCommonControlsEx, ICC_PROGRESS_CLASS, INITCOMMONCONTROLSEX, PBM_SETPOS, PBM_SETRANGE32, PROGRESS_CLASSW,
};
use windows_sys::Win32::UI::HiDpi::{GetDpiForSystem, SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// A step's state, shown before its name.
#[derive(Clone, Copy, PartialEq)]
enum State {
    Todo,
    Now,
    Done,
    Skipped,
    Failed,
}

enum Msg {
    Step(usize),
    Skip(usize),
    Status(String),
    /// The game is starting in this process: close once its window shows (or after a while).
    Ready(u32),
    Fail(String),
    /// Offer the choices, with this text above them, for this many seconds; answer on the sender.
    Choose(String, u32, Sender<Choice>),
}

/// What the player picked before the game starts.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Choice {
    Play,
    WithoutMods,
}

/// Posted to the window with a boxed [`Msg`] in `lParam`.
const WM_VIPER: u32 = WM_APP + 1;
const TIMER_GAME_WINDOW: usize = 1;
const TIMER_COUNTDOWN: usize = 2;
const ID_CLOSE: usize = 100;
const ID_LOG: usize = 101;
const ID_PLAY: usize = 102;
const ID_NO_MODS: usize = 103;
const ID_MODS_FOLDER: usize = 104;
const ID_CREDIT: usize = 105;
/// The Xbox emulator's projects, credited at the bottom of the window.
const AX_URL: &str = "https://github.com/LooperSalty/AnyXboxX";
const VICTORY_URL: &str = "https://github.com/Marvisak/VIctory";

struct Shared {
    steps: Vec<(String, State)>,
    /// Per step: its mark (a column of its own, so the names line up) and its name.
    step_labels: Vec<(HWND, HWND)>,
    status: HWND,
    bar: HWND,
    close: HWND,
    open_log: HWND,
    play: HWND,
    no_mods: HWND,
    mods_folder: HWND,
    /// While the choices are up: who gets the answer, and the seconds left (None: stopped).
    choosing: Option<Sender<Choice>>,
    countdown: Option<u32>,
    /// The folder "Mods folder" opens.
    mods_dir: Option<PathBuf>,
    failed: bool,
    ready_since: Option<Instant>,
    /// The game's process, whose window closes this one.
    game_pid: u32,
    /// Told when the window is gone.
    closed: Option<Sender<()>>,
    log: PathBuf,
}

// SAFETY: the handles are only used on the window's thread; the rest is plain data.
unsafe impl Send for Shared {}

static STATE: OnceLock<Mutex<Shared>> = OnceLock::new();

/// What label painting needs, kept outside the lock: Windows asks for label colours while this
/// window's own code holds the lock (setting a label's text or showing a control repaints at once),
/// on the same thread, and taking the lock again there would wait forever.
static PAINT_BG: AtomicIsize = AtomicIsize::new(0);
static PAINT_STATUS: AtomicIsize = AtomicIsize::new(0);
static PAINT_FAILED: AtomicBool = AtomicBool::new(false);

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn state() -> std::sync::MutexGuard<'static, Shared> {
    STATE.get().expect("window state").lock().unwrap_or_else(|e| e.into_inner())
}

/// The launcher window, seen from the main thread.
pub struct Progress {
    hwnd: isize,
    closed: Receiver<()>,
}

impl Progress {
    /// Opens the window with these steps. `log` is where the details go ("Open log").
    pub fn open(title: &str, steps: &[&str], log: &Path) -> Progress {
        let (ready_tx, ready_rx) = channel();
        let (closed_tx, closed_rx) = channel();
        let title = title.to_owned();
        let steps: Vec<(String, State)> = steps.iter().map(|s| ((*s).to_owned(), State::Todo)).collect();
        let log = log.to_owned();
        std::thread::spawn(move || window_thread(&title, steps, log, ready_tx, closed_tx));
        let hwnd = ready_rx.recv().unwrap_or(0);
        viper_patch::owner::set(hwnd);
        Progress { hwnd, closed: closed_rx }
    }

    fn post(&self, m: Msg) {
        if self.hwnd != 0 {
            let p = Box::into_raw(Box::new(m));
            // SAFETY: the window's procedure takes the box back; if posting fails, we do.
            if unsafe { PostMessageW(self.hwnd as HWND, WM_VIPER, 0, p as LPARAM) } == 0 {
                drop(unsafe { Box::from_raw(p) });
            }
        }
    }

    /// Marks the earlier steps done and step `i` as the current one.
    pub fn step(&self, i: usize) {
        self.post(Msg::Step(i));
    }

    /// Marks step `i` as not needed this time.
    pub fn skip(&self, i: usize) {
        self.post(Msg::Skip(i));
    }

    /// The line under the progress bar.
    pub fn status(&self, text: impl Into<String>) {
        self.post(Msg::Status(text.into()));
    }

    /// The game is starting in process `pid`: the window closes once the game's window shows.
    pub fn ready(&self, pid: u32) {
        self.post(Msg::Ready(pid));
    }

    /// Offers Play / Without mods / Mods folder under `text`, and takes Play by itself after
    /// `seconds` unless the player clicks first. `mods_dir` is the folder "Mods folder" opens.
    pub fn choose(&self, text: &str, seconds: u32, mods_dir: &Path) -> Choice {
        state().mods_dir = Some(mods_dir.to_owned());
        let (tx, rx) = channel();
        self.post(Msg::Choose(text.to_owned(), seconds, tx));
        rx.recv().unwrap_or(Choice::Play)
    }

    /// Shows the problem and waits until the window is closed. If this window is gone already
    /// (it closes when the game's window shows), a new one shows the problem.
    pub fn fail(self, text: impl Into<String>) {
        let text = text.into();
        // SAFETY: a plain query.
        if self.hwnd == 0 || unsafe { IsWindow(self.hwnd as HWND) } == 0 {
            let log = state().log.clone();
            let again = Progress::open("VIper", &[], &log);
            again.post(Msg::Fail(text));
            let _ = again.closed.recv();
            return;
        }
        self.post(Msg::Fail(text));
        let _ = self.closed.recv();
    }
}

fn window_thread(title: &str, steps: Vec<(String, State)>, log: PathBuf, ready: Sender<isize>, closed: Sender<()>) {
    // SAFETY: plain Win32 calls on this thread's own window.
    unsafe {
        // Sharp text on high-DPI screens, for this thread's window only (the game is left alone).
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let dpi = GetDpiForSystem().max(96) as i32;
        let px = |v: i32| v * dpi / 96;

        let icc = INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_PROGRESS_CLASS | ICC_LINK_CLASS,
        };
        InitCommonControlsEx(&icc);
        let instance = GetModuleHandleW(null());
        let class = wide("VIperLauncher");
        let bg_color = GetSysColor(COLOR_WINDOW);
        let bg = CreateSolidBrush(bg_color);
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: instance,
            // The icon Windows gives every program; viper.exe carries none of its own yet.
            hIcon: LoadIconW(null_mut(), IDI_APPLICATION),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: bg,
            lpszMenuName: null(),
            lpszClassName: class.as_ptr(),
            hIconSm: null_mut(),
        };
        RegisterClassExW(&wc);

        let n = steps.len() as i32;
        let (w, inner) = (px(480), px(432));
        let steps_top = px(76);
        let bar_top = steps_top + n * px(28) + px(10);
        let status_top = bar_top + px(26);
        let buttons_top = status_top + px(64);
        let credit_top = buttons_top + px(42);
        let h_client = credit_top + px(30);
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let mut r = RECT { left: 0, top: 0, right: w, bottom: h_client };
        AdjustWindowRectEx(&mut r, style, 0, 0);
        let (ww, wh) = (r.right - r.left, r.bottom - r.top);
        let x = (GetSystemMetrics(SM_CXSCREEN) - ww) / 2;
        let y = (GetSystemMetrics(SM_CYSCREEN) - wh) / 2;
        let title_w = wide(title);
        let hwnd = CreateWindowExW(0, class.as_ptr(), title_w.as_ptr(), style, x, y, ww, wh, null_mut(), null_mut(), instance, null());

        let face = wide("Segoe UI");
        let font = |size: i32, weight: i32| {
            CreateFontW(-px(size), 0, 0, 0, weight, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr())
        };
        let (big, normal) = (font(22, 600), font(15, 400));
        let child = |class: *const u16, text: &str, style: u32, x: i32, y: i32, w: i32, h: i32, id: usize, f| {
            let t = wide(text);
            let c = CreateWindowExW(0, class, t.as_ptr(), WS_CHILD | WS_VISIBLE | style, x, y, w, h, hwnd, id as HMENU, instance, null());
            SendMessageW(c, WM_SETFONT, f as WPARAM, 1);
            c
        };
        let static_class = wide("STATIC");
        let button_class = wide("BUTTON");
        child(static_class.as_ptr(), "VIper", 0, px(24), px(16), inner, px(32), 0, big);
        child(static_class.as_ptr(), "Getting your game ready", 0, px(24), px(46), inner, px(22), 0, normal);
        let step_labels: Vec<(HWND, HWND)> = (0..n)
            .map(|i| {
                let y = steps_top + i * px(28);
                let mark = child(static_class.as_ptr(), "", 0x80 /* SS_NOPREFIX */, px(24), y, px(24), px(24), 0, normal);
                let name = child(static_class.as_ptr(), "", 0x80, px(52), y, inner - px(28), px(24), 0, normal);
                (mark, name)
            })
            .collect();
        let bar = child(PROGRESS_CLASSW, "", 0, px(24), bar_top, inner, px(14), 0, normal);
        SendMessageW(bar, PBM_SETRANGE32, 0, 100);
        let status = child(static_class.as_ptr(), "", 0x80 /* SS_NOPREFIX */, px(24), status_top, inner, px(58), 0, normal);
        let open_log = child(button_class.as_ptr(), "Open log", BS_PUSHBUTTON as u32, w - px(24) - px(212), buttons_top, px(100), px(30), ID_LOG, normal);
        let close = child(button_class.as_ptr(), "Close", BS_DEFPUSHBUTTON as u32, w - px(24) - px(100), buttons_top, px(100), px(30), ID_CLOSE, normal);
        let play = child(button_class.as_ptr(), "Play", BS_DEFPUSHBUTTON as u32, w - px(24) - px(120), buttons_top, px(120), px(30), ID_PLAY, normal);
        let no_mods = child(button_class.as_ptr(), "Without mods", BS_PUSHBUTTON as u32, w - px(24) - px(252), buttons_top, px(120), px(30), ID_NO_MODS, normal);
        let mods_folder = child(button_class.as_ptr(), "Mods folder", BS_PUSHBUTTON as u32, px(24), buttons_top, px(110), px(30), ID_MODS_FOLDER, normal);
        // Credit, with links, for the Xbox emulator the game runs on.
        let link_class = wide("SysLink");
        child(
            link_class.as_ptr(),
            &format!(
                "Xbox emulator: <a href=\"{AX_URL}\">AnyXboxX</a>'s build of <a href=\"{VICTORY_URL}\">VIctory</a>"
            ),
            0,
            px(24),
            credit_top,
            inner,
            px(20),
            ID_CREDIT,
            normal,
        );
        for b in [open_log, close, play, no_mods, mods_folder] {
            ShowWindow(b, SW_HIDE);
        }

        let fresh = Shared {
            steps,
            step_labels,
            status,
            bar,
            close,
            open_log,
            play,
            no_mods,
            mods_folder,
            choosing: None,
            countdown: None,
            mods_dir: None,
            failed: false,
            ready_since: None,
            game_pid: 0,
            closed: Some(closed),
            log,
        };
        PAINT_BG.store(bg as isize, Ordering::Relaxed);
        PAINT_STATUS.store(status as isize, Ordering::Relaxed);
        PAINT_FAILED.store(false, Ordering::Relaxed);
        // A second window (a problem after the first one closed) replaces the first one's state.
        if let Err(m) = STATE.set(Mutex::new(fresh)) {
            *state() = m.into_inner().unwrap_or_else(|e| e.into_inner());
        }
        redraw(&state());
        // The first ShowWindow of a process takes the starter's "show" setting (which can be
        // "hidden"); the second one is ours.
        ShowWindow(hwnd, SW_SHOWNORMAL);
        ShowWindow(hwnd, SW_SHOWNORMAL);
        SetForegroundWindow(hwnd);
        let _ = ready.send(hwnd as isize);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            if IsDialogMessageW(hwnd, &msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if let Some(tx) = state().closed.take() {
            let _ = tx.send(());
        }
    }
}

/// Shows the steps, the bar and the buttons as `s` says.
fn redraw(s: &Shared) {
    let n = s.steps.len().max(1);
    let mut done = 0;
    for ((name, st), &(mark_label, name_label)) in s.steps.iter().zip(&s.step_labels) {
        let mark = match st {
            State::Todo => "\u{25CB}",    // ○
            State::Now => "\u{25B6}",     // ▶
            State::Done => "\u{2714}",    // ✔
            State::Skipped => "\u{2013}", // –
            State::Failed => "\u{2716}",  // ✖
        };
        if matches!(st, State::Done | State::Skipped) {
            done += 1;
        }
        let (mark, name) = (wide(mark), wide(name));
        // SAFETY: live child windows of ours.
        unsafe {
            SetWindowTextW(mark_label, mark.as_ptr());
            SetWindowTextW(name_label, name.as_ptr());
        }
    }
    let pos = if s.ready_since.is_some() { 100 } else { done * 100 / n };
    // SAFETY: as above.
    unsafe {
        SendMessageW(s.bar, PBM_SETPOS, pos, 0);
        let show = if s.failed { SW_SHOW } else { SW_HIDE };
        ShowWindow(s.close, show);
        ShowWindow(s.open_log, show);
        let choose = if s.choosing.is_some() { SW_SHOW } else { SW_HIDE };
        for b in [s.play, s.no_mods, s.mods_folder] {
            ShowWindow(b, choose);
        }
        let play = wide(&match s.countdown {
            Some(n) => format!("Play ({n})"),
            None => "Play".into(),
        });
        SetWindowTextW(s.play, play.as_ptr());
    }
}

/// The visible top-level window of process `pid` (the game's), if it shows one.
fn game_window(pid: u32) -> Option<HWND> {
    struct Find {
        pid: u32,
        found: HWND,
    }
    unsafe extern "system" fn each(hwnd: HWND, l: LPARAM) -> i32 {
        // SAFETY: `l` is the `Find` below, for the duration of `EnumWindows`.
        let f = unsafe { &mut *(l as *mut Find) };
        let mut pid = 0;
        // SAFETY: plain queries.
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if pid == f.pid && unsafe { IsWindowVisible(hwnd) } != 0 && unsafe { GetWindow(hwnd, GW_OWNER) }.is_null() {
            f.found = hwnd;
            return 0;
        }
        1
    }
    // SAFETY: plain queries; `find` outlives the call.
    unsafe {
        let mut find = Find { pid, found: null_mut() };
        EnumWindows(Some(each), &mut find as *mut Find as LPARAM);
        (!find.found.is_null()).then_some(find.found)
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // The window gets messages while its controls are being made (the credit link asks for its
    // colours then), before its state exists: those get the default handling. A panic here can't
    // unwind into Windows, so it would end the program.
    if STATE.get().is_none() {
        // SAFETY: the default handling.
        return unsafe { DefWindowProcW(hwnd, msg, w, l) };
    }
    match msg {
        WM_VIPER => {
            // SAFETY: posted by `Progress::post` with a boxed `Msg`.
            let m = *unsafe { Box::from_raw(l as *mut Msg) };
            let mut s = state();
            match m {
                Msg::Step(i) => {
                    for (j, (_, st)) in s.steps.iter_mut().enumerate() {
                        if j < i && *st != State::Skipped {
                            *st = State::Done;
                        } else if j == i {
                            *st = State::Now;
                        }
                    }
                }
                Msg::Skip(i) => {
                    if let Some((_, st)) = s.steps.get_mut(i) {
                        *st = State::Skipped;
                    }
                }
                Msg::Status(t) => {
                    let t = wide(&t);
                    // SAFETY: our child window.
                    unsafe { SetWindowTextW(s.status, t.as_ptr()) };
                }
                Msg::Choose(text, seconds, reply) => {
                    let t = wide(&text);
                    s.choosing = Some(reply);
                    s.countdown = Some(seconds);
                    // SAFETY: our own windows.
                    unsafe {
                        SetWindowTextW(s.status, t.as_ptr());
                        SetTimer(hwnd, TIMER_COUNTDOWN, 1000, None);
                    }
                }
                Msg::Ready(pid) => {
                    s.game_pid = pid;
                    // Let the game's window take the front from ours.
                    // SAFETY: a plain call.
                    unsafe { AllowSetForegroundWindow(pid) };
                    for (_, st) in s.steps.iter_mut() {
                        if *st != State::Skipped {
                            *st = State::Done;
                        }
                    }
                    s.ready_since = Some(Instant::now());
                    // SAFETY: a timer on our own window.
                    unsafe { SetTimer(hwnd, TIMER_GAME_WINDOW, 250, None) };
                }
                Msg::Fail(t) => {
                    s.failed = true;
                    PAINT_FAILED.store(true, Ordering::Relaxed);
                    s.ready_since = None;
                    for (_, st) in s.steps.iter_mut() {
                        if *st == State::Now {
                            *st = State::Failed;
                        }
                    }
                    let t = wide(&t);
                    // SAFETY: our own windows.
                    unsafe {
                        KillTimer(hwnd, TIMER_GAME_WINDOW);
                        SetWindowTextW(s.status, t.as_ptr());
                        ShowWindow(hwnd, SW_SHOW);
                        SetForegroundWindow(hwnd);
                    }
                }
            }
            redraw(&s);
            0
        }
        WM_TIMER if w == TIMER_COUNTDOWN => {
            let mut s = state();
            match s.countdown {
                Some(n) if n > 1 => s.countdown = Some(n - 1),
                Some(_) => {
                    // Nobody pressed anything: play.
                    s.countdown = None;
                    if let Some(tx) = s.choosing.take() {
                        let _ = tx.send(Choice::Play);
                    }
                    // SAFETY: a timer on our own window.
                    unsafe { KillTimer(hwnd, TIMER_COUNTDOWN) };
                }
                None => {}
            }
            redraw(&s);
            0
        }
        // A click anywhere in the window stops the countdown.
        WM_LBUTTONDOWN => {
            stop_countdown(hwnd);
            0
        }
        WM_TIMER if w == TIMER_GAME_WINDOW => {
            let (since, pid) = {
                let s = state();
                (s.ready_since, s.game_pid)
            };
            // Close once the game's window is up (brought to the front: the game reads the
            // keyboard only while its window has the focus); give up waiting after two minutes.
            let game = game_window(pid);
            if since.is_some_and(|t| t.elapsed() > Duration::from_secs(120)) || game.is_some() {
                // SAFETY: our own window, and a plain call for the game's.
                unsafe {
                    if let Some(g) = game {
                        SetForegroundWindow(g);
                    }
                    KillTimer(hwnd, TIMER_GAME_WINDOW);
                    DestroyWindow(hwnd);
                }
            }
            0
        }
        // A click on a credit link: open it in the browser.
        WM_NOTIFY => {
            // SAFETY: Windows passes an NMHDR (here an NMLINK from our SysLink).
            let hdr = unsafe { &*(l as *const NMHDR) };
            if hdr.idFrom == ID_CREDIT && (hdr.code == NM_CLICK || hdr.code == NM_RETURN) {
                // SAFETY: an NMLINK for these codes.
                let link = unsafe { &*(l as *const NMLINK) };
                let len = link.item.szUrl.iter().position(|&c| c == 0).unwrap_or(0);
                let url = String::from_utf16_lossy(&link.item.szUrl[..len]);
                if url == AX_URL || url == VICTORY_URL {
                    stop_countdown(hwnd);
                    let _ = std::process::Command::new("explorer.exe").arg(url).spawn();
                }
            }
            0
        }
        WM_COMMAND => {
            match w & 0xFFFF {
                id @ (ID_PLAY | ID_NO_MODS) => {
                    let mut s = state();
                    s.countdown = None;
                    if let Some(tx) = s.choosing.take() {
                        let _ = tx.send(if id == ID_PLAY { Choice::Play } else { Choice::WithoutMods });
                    }
                    // SAFETY: a timer on our own window.
                    unsafe { KillTimer(hwnd, TIMER_COUNTDOWN) };
                    redraw(&s);
                }
                ID_MODS_FOLDER => {
                    stop_countdown(hwnd);
                    if let Some(dir) = state().mods_dir.clone() {
                        let _ = std::fs::create_dir_all(&dir);
                        let _ = std::process::Command::new("explorer.exe").arg(dir).spawn();
                    }
                }
                ID_CLOSE => {
                    // SAFETY: our own window.
                    unsafe { DestroyWindow(hwnd) };
                }
                ID_LOG => {
                    let log = state().log.clone();
                    let _ = std::process::Command::new("notepad.exe").arg(log).spawn();
                }
                _ => {}
            }
            0
        }
        // No lock here: see PAINT_BG.
        WM_CTLCOLORSTATIC => {
            let hdc = w as HDC;
            // SAFETY: the device context Windows hands us for painting a label.
            unsafe {
                SetBkMode(hdc, TRANSPARENT as i32);
                if PAINT_FAILED.load(Ordering::Relaxed) && l as isize == PAINT_STATUS.load(Ordering::Relaxed) {
                    SetTextColor(hdc, 0x0000_20C0); // red (BGR)
                }
            }
            PAINT_BG.load(Ordering::Relaxed) as LRESULT
        }
        WM_CLOSE => {
            if state().failed {
                // SAFETY: our own window.
                unsafe { DestroyWindow(hwnd) };
            } else {
                // Closed while getting ready: stop everything (nothing half-written stays: the
                // modded copy is written to a temporary file and renamed).
                std::process::exit(1);
            }
            0
        }
        WM_DESTROY => {
            viper_patch::owner::set(0);
            // SAFETY: ends this thread's message loop.
            unsafe { PostQuitMessage(0) };
            0
        }
        // SAFETY: the default handling.
        _ => unsafe { DefWindowProcW(hwnd, msg, w, l) },
    }
}

/// Stops the countdown, leaving the choices up.
fn stop_countdown(hwnd: HWND) {
    let mut s = state();
    if s.countdown.take().is_some() {
        // SAFETY: a timer on our own window.
        unsafe { KillTimer(hwnd, TIMER_COUNTDOWN) };
        redraw(&s);
    }
}

/// Where the launcher's (and VIctory's) messages go when there is no console: a log file in
/// `%LOCALAPPDATA%\VIper`, started afresh each time. Returns its path.
pub fn log_to_file() -> PathBuf {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Console::{SetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE};
    let dir = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("VIper");
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("launcher.log");
    if let Ok(file) = std::fs::File::create(&path) {
        let h = file.as_raw_handle();
        // SAFETY: the file stays open for the life of the process (leaked below).
        unsafe {
            SetStdHandle(STD_OUTPUT_HANDLE, h as _);
            SetStdHandle(STD_ERROR_HANDLE, h as _);
        }
        std::mem::forget(file);
    }
    path
}

/// For command-line use (`viper store ...`, `--help`): print into the console it was started
/// from, if any.
pub fn attach_console() {
    use windows_sys::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
    // SAFETY: a plain call; fails harmlessly when there is no parent console.
    unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}
