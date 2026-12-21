//! Menu pad: SHVI sample + XInput + winmm joystick (DualSense / DirectInput).

use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};

use viper_rt::sys;

#[repr(C)]
struct XInputGamepad {
    buttons: u16,
    left_trigger: u8,
    right_trigger: u8,
    thumb_lx: i16,
    thumb_ly: i16,
    thumb_rx: i16,
    thumb_ry: i16,
}

#[repr(C)]
struct XInputState {
    packet: u32,
    pad: XInputGamepad,
}

type XInputGetStateFn = unsafe extern "system" fn(u32, *mut XInputState) -> u32;

const DPAD_UP: u16 = 0x0001;
const DPAD_DOWN: u16 = 0x0002;
const DPAD_LEFT: u16 = 0x0004;
const DPAD_RIGHT: u16 = 0x0008;
const BTN_A: u16 = 0x1000; // Xbox A / PlayStation Cross
const BTN_B: u16 = 0x2000; // Xbox B / PlayStation Circle

static XINPUT_GET: AtomicUsize = AtomicUsize::new(0);
static JOY_GET: AtomicUsize = AtomicUsize::new(0);
static JOY_CAPS: AtomicUsize = AtomicUsize::new(0);
/// Per winmm joystick id: 0 not looked up yet, 1 Sony (PlayStation layout), 2 other.
static JOY_KIND: [AtomicUsize; 4] = [AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0)];
const SONY_VID: u16 = 0x054C;
/// An XInput pad answered on the last read.
static XINPUT_ON: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

fn resolve_xinput() -> Option<XInputGetStateFn> {
    let cached = XINPUT_GET.load(Ordering::Acquire);
    if cached == 1 {
        return None;
    }
    if cached != 0 {
        return Some(unsafe { core::mem::transmute(cached) });
    }
    for name in [
        b"xinput1_4.dll\0" as &[u8],
        b"xinput9_1_0.dll\0",
        b"xinput1_3.dll\0",
    ] {
        if let Some(f) = try_load(name, b"XInputGetState\0") {
            XINPUT_GET.store(f as usize, Ordering::Release);
            return Some(unsafe { core::mem::transmute(f) });
        }
    }
    XINPUT_GET.store(1, Ordering::Release);
    None
}

#[repr(C)]
struct JoyInfoEx {
    size: u32,
    flags: u32,
    x_pos: u32,
    y_pos: u32,
    z_pos: u32,
    r_pos: u32,
    u_pos: u32,
    v_pos: u32,
    buttons: u32,
    button_number: u32,
    pov: u32,
    reserved1: u32,
    reserved2: u32,
}

type JoyGetPosExFn = unsafe extern "system" fn(u32, *mut JoyInfoEx) -> u32;
/// JOYCAPSW, to the manufacturer and product ids (the USB vendor and product ids for HID pads); the rest is
/// only room for the call to fill (728 bytes in all).
#[repr(C)]
struct JoyCapsW {
    mid: u16,
    pid: u16,
    rest: [u8; 724],
}
type JoyGetDevCapsWFn = unsafe extern "system" fn(usize, *mut JoyCapsW, u32) -> u32;

fn resolve_joy_caps() -> Option<JoyGetDevCapsWFn> {
    let cached = JOY_CAPS.load(Ordering::Acquire);
    if cached == 1 {
        return None;
    }
    if cached != 0 {
        return Some(unsafe { core::mem::transmute(cached) });
    }
    if let Some(f) = try_load(b"winmm.dll\0", b"joyGetDevCapsW\0") {
        JOY_CAPS.store(f as usize, Ordering::Release);
        return Some(unsafe { core::mem::transmute(f) });
    }
    JOY_CAPS.store(1, Ordering::Release);
    None
}

/// Whether winmm joystick `id` is a Sony pad (DS4 / DualSense: Square, Cross, Circle, Triangle = buttons 1-4).
/// Looked up once per id.
fn joy_is_sony(id: u32) -> bool {
    let slot = &JOY_KIND[id as usize & 3];
    match slot.load(Ordering::Relaxed) {
        1 => return true,
        2 => return false,
        _ => {}
    }
    let Some(caps) = resolve_joy_caps() else { return false };
    let mut c = JoyCapsW { mid: 0, pid: 0, rest: [0; 724] };
    // SAFETY: joyGetDevCapsW fills at most the size given.
    let ok = unsafe { caps(id as usize, &mut c, core::mem::size_of::<JoyCapsW>() as u32) } == JOYERR_NOERROR;
    if !ok {
        return false;
    }
    let sony = c.mid == SONY_VID;
    slot.store(if sony { 1 } else { 2 }, Ordering::Relaxed);
    crate::log!("pad: joystick {id} is {:04x}:{:04x} ({} layout)", c.mid, c.pid, if sony { "PlayStation: Cross select, Circle back" } else { "Xbox: A select, B back" });
    sony
}

const JOYERR_NOERROR: u32 = 0;
const JOY_RETURNALL: u32 = 0x0000_00FF;
const JOY_POVCENTERED: u32 = 0xFFFF_FFFF;

fn resolve_joy() -> Option<JoyGetPosExFn> {
    let cached = JOY_GET.load(Ordering::Acquire);
    if cached == 1 {
        return None;
    }
    if cached != 0 {
        return Some(unsafe { core::mem::transmute(cached) });
    }
    if let Some(f) = try_load(b"winmm.dll\0", b"joyGetPosEx\0") {
        JOY_GET.store(f as usize, Ordering::Release);
        return Some(unsafe { core::mem::transmute(f) });
    }
    JOY_GET.store(1, Ordering::Release);
    None
}

fn try_load(dll_nul: &[u8], proc_nul: &[u8]) -> Option<usize> {
    let wide: Vec<u16> = dll_nul.iter().map(|&b| b as u16).collect();
    let load = sys::load_library_ex_w()?;
    let proc = sys::get_proc_address()?;
    let module = unsafe { load(wide.as_ptr(), core::ptr::null_mut(), 0) };
    if module.is_null() {
        return None;
    }
    let addr = unsafe { proc(module, proc_nul.as_ptr()) };
    if addr == 0 {
        return None;
    }
    Some(addr)
}

#[derive(Clone, Copy, Default)]
pub struct PadButtons {
    pub up: bool,
    pub down: bool,
    pub left: bool,
    pub right: bool,
    pub accept: bool,
    pub cancel: bool,
}

impl PadButtons {
    fn or(self, o: Self) -> Self {
        Self {
            up: self.up || o.up,
            down: self.down || o.down,
            left: self.left || o.left,
            right: self.right || o.right,
            accept: self.accept || o.accept,
            cancel: self.cancel || o.cancel,
        }
    }

    #[allow(dead_code)]
    fn any(self) -> bool {
        self.up || self.down || self.left || self.right || self.accept || self.cancel
    }
}

/// Bits published by SHVI `player.menulock` into `shvi\menupad.bin`.
fn read_shvi_menupad() -> PadButtons {
    let try_path = |path: &sys::WidePath| -> Option<PadButtons> {
        let bytes = sys::read_file(path, 4)?;
        let b = *bytes.first()?;
        Some(PadButtons {
            up: (b & 0x01) != 0,
            down: (b & 0x02) != 0,
            accept: (b & 0x04) != 0,
            cancel: (b & 0x08) != 0,
            ..PadButtons::default()
        })
    };
    // SHVI's own file beside the running game first: it records releases too. menupad.bin is shared
    // with VIctory's DualSense bridge, which SHVI never wrote a release to, so a released button stayed
    // held and its next press was missed (2026-11-29).
    let dir = sys::exe_dir();
    if !dir.is_empty() {
        if let Some(p) = try_path(&sys::WidePath::join(&[&dir], "shvi\\menupad_shvi.bin")) {
            return p;
        }
    }
    // then VIctory's DualSense bridge, in the same game folder (a path fixed to one PC was removed for
    // the public release, 2026-11-29)
    if !dir.is_empty() {
        if let Some(p) = try_path(&sys::WidePath::join(&[&dir], "shvi\\menupad.bin")) {
            return p;
        }
    }
    PadButtons::default()
}

fn read_xinput() -> PadButtons {
    let Some(get) = resolve_xinput() else {
        return PadButtons::default();
    };
    let mut state = XInputState {
        packet: 0,
        pad: XInputGamepad {
            buttons: 0,
            left_trigger: 0,
            right_trigger: 0,
            thumb_lx: 0,
            thumb_ly: 0,
            thumb_rx: 0,
            thumb_ry: 0,
        },
    };
    XINPUT_ON.store(false, Ordering::Relaxed);
    for user in 0u32..4 {
        let err = unsafe { get(user, &mut state) };
        if err != 0 {
            continue;
        }
        XINPUT_ON.store(true, Ordering::Relaxed);
        let b = state.pad.buttons;
        return PadButtons {
            up: (b & DPAD_UP) != 0,
            down: (b & DPAD_DOWN) != 0,
            left: (b & DPAD_LEFT) != 0,
            right: (b & DPAD_RIGHT) != 0,
            accept: (b & BTN_A) != 0,
            cancel: (b & BTN_B) != 0,
        };
    }
    PadButtons::default()
}

/// DualSense / DirectInput pads show up here when they are not XInput devices.
fn read_winmm_joy() -> PadButtons {
    let Some(get) = resolve_joy() else {
        return PadButtons::default();
    };
    let mut acc = PadButtons::default();
    for id in 0u32..4 {
        let mut info = JoyInfoEx {
            size: core::mem::size_of::<JoyInfoEx>() as u32,
            flags: JOY_RETURNALL,
            x_pos: 0,
            y_pos: 0,
            z_pos: 0,
            r_pos: 0,
            u_pos: 0,
            v_pos: 0,
            buttons: 0,
            button_number: 0,
            pov: JOY_POVCENTERED,
            reserved1: 0,
            reserved2: 0,
        };
        let err = unsafe { get(id, &mut info) };
        if err != JOYERR_NOERROR {
            continue;
        }
        // An Xbox pad read through XInput already: its winmm copy is skipped.
        if XINPUT_ON.load(Ordering::Relaxed) && !joy_is_sony(id) {
            continue;
        }
        // POV hat: 0=N, 4500=NE, 9000=E, … 18000=S. DualSense D-pad is usually the hat.
        let pov = info.pov;
        let up = pov == 0 || pov == 4500 || pov == 31500;
        let down = pov == 18000 || pov == 13500 || pov == 22500;
        // DS4 / DualSense DI: Square=bit0 Cross=bit1 Circle=bit2 Triangle=bit3. Xbox / generic DI: A=bit0 B=bit1.
        // By the pad's vendor id: the old guess (PlayStation only while Circle or Triangle was down) read Cross on
        // its own as Back, while SHVI's file read it as Select, so one Cross press fired both (2026-12-11, DS4).
        let b = info.buttons;
        let (accept, cancel) = if joy_is_sony(id) {
            ((b & 0x02) != 0, (b & 0x04) != 0)
        } else {
            ((b & 0x01) != 0, (b & 0x02) != 0)
        };
        let left = pov == 27000 || pov == 22500 || pov == 31500;
        let right = pov == 9000 || pov == 4500 || pov == 13500;
        let pad = PadButtons {
            up,
            down,
            left,
            right,
            accept,
            cancel,
        };
        // every pad counts (an idle device on a lower id used to hide the one in your hands)
        acc = acc.or(pad);
    }
    acc
}

// ---- larp's trainer page (ASTRA, `LARP_TRAINER=1`): larp reads the pad itself (SDL / its own PlayStation driver),
// so neither SHVI's controls nor winmm see a DS4 there, and the game kept acting on the presses (2026-12-11). larp
// maps one page at a fixed address in the game process: it publishes the host pads' buttons, and while `menu_open`
// is 1 with a heartbeat that moves within 1 s it holds the D-pad, A/B (Cross/Circle) and the shoulders back from
// the game. Layout (larp gameinput.rs menu_share): magic, version, buttons, menu_open, heartbeat (u32 each).
const LARP_PAGE: usize = 0x5A52_4F58_0000;
const LARP_MAGIC: u32 = 0x5A52_4F58;
const LARP_A: u32 = 0x4;
const LARP_B: u32 = 0x8;
const LARP_UP: u32 = 0x40;
const LARP_DOWN: u32 = 0x80;
const LARP_LEFT: u32 = 0x100;
const LARP_RIGHT: u32 = 0x200;
static LARP_SEEN: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// larp's page, once it's mapped (larp maps it on its first pad poll, possibly after VIper starts).
fn larp_page() -> Option<&'static [core::sync::atomic::AtomicU32; 5]> {
    if !LARP_SEEN.load(Ordering::Relaxed) {
        let r = sys::query(LARP_PAGE)?;
        if !(r.writable() && r.base <= LARP_PAGE && LARP_PAGE + 20 <= r.base + r.size) {
            return None;
        }
    }
    // SAFETY: the page is committed read-write (checked once; larp keeps it for the process' life) and holds
    // only u32 atomics.
    let page = unsafe { &*(LARP_PAGE as *const [core::sync::atomic::AtomicU32; 5]) };
    if page[0].load(Ordering::Acquire) != LARP_MAGIC {
        return None;
    }
    if !LARP_SEEN.swap(true, Ordering::Relaxed) {
        crate::log!("pad: larp's trainer page found: the pad drives the menu and is held back from the game while it's open");
    }
    Some(page)
}

fn read_larp() -> PadButtons {
    let Some(page) = larp_page() else { return PadButtons::default() };
    let b = page[2].load(Ordering::Acquire);
    PadButtons {
        up: b & LARP_UP != 0,
        down: b & LARP_DOWN != 0,
        left: b & LARP_LEFT != 0,
        right: b & LARP_RIGHT != 0,
        accept: b & LARP_A != 0,
        cancel: b & LARP_B != 0,
    }
}

/// Tells larp the menu is open (with a fresh heartbeat; call it at least once a second) or closed.
pub fn larp_menu(open: bool) {
    let Some(page) = larp_page() else { return };
    if open {
        page[4].fetch_add(1, Ordering::Release);
    }
    page[3].store(open as u32, Ordering::Release);
}

/// D-pad + Cross/A + Circle/B from every backend we have.
pub fn read() -> PadButtons {
    read_larp()
        .or(read_shvi_menupad())
        .or(read_xinput())
        .or(read_winmm_joy())
}
