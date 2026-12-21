//! Vehicle > Mod shop > Stance (2026-12-10): front / rear ride height, camber and track width on the
//! car you're in. Ported from VI-Stance v0.6.1-alpha.1 by embrayage (MIT, github.com/embrayage/VI-Stance),
//! its geometry backend `src/vehicle.cpp` and `include/vi_stance/geometry_math.hpp`; the plate lookup there
//! is from VISE (MIT, letilav0/VISE). Xbox Series 1.0.2.1 only: every game function and field is checked
//! against VI-Stance's byte guards first, and nothing is written when they don't match.
//!
//! - **Height** goes through the game's own per-wheel suspension setter, then its visual-height helper
//!   (a parked car doesn't refresh its rig each frame).
//! - **Track width** moves the translation of each wheel's cached bind matrix (slot `+0x1010` of seven,
//!   at `+0xC60 + slot * 0x90`) sideways: +20 mm total moves each wheel 10 mm out.
//! - **Camber** rotates that matrix's three basis vectors about the car's long axis, mirrored left / right,
//!   always from the captured original, then marks the wheel's rig for refresh (`+0x1199 |= 8`).
//!
//! Nothing touches shared model or handling data. The game rebuilds suspension now and then, so a task
//! re-applies about every half second while you're in the car; a value the game set itself (not ours, not
//! the original) makes it stop rather than overwrite it, and the car's own lowered-suspension mode wins.
//! Settings are kept per car (model + plate) in the menu's store and come back when you get in again.

use super::*;
use alloc::rc::Rc;
use core::cell::RefCell;
use viper::Flow;
use viper::__private::rt::{link::game_addr, sys};

/// The Stance page (well clear of the menu's other page ids).
pub const PAGE: u32 = 890;

// Game functions (RVAs of the 1.0.2.1 exe), with VI-Stance's guards.
const C16: u32 = 0x04ec_8c40; // entity id -> visual component
const PLATE_DATA: u32 = 0x0037_d880;
const PLATE_TEXT: u32 = 0x0129_41f0;
const C32: u32 = 0x0515_d910; // entity id -> wheel / suspension component
const WHEEL: u32 = 0x0552_acc0; // (component, hierarchy id) -> wheel
const HEIGHT_SET: u32 = 0x024f_1dd0;
const VISUAL_HEIGHT: u32 = 0x053d_5cf0;
const GUARDS: [(u32, &[u8]); 10] = [
    (C16, &[0x89, 0xc8, 0x25, 0x00, 0x00, 0x3e, 0x00, 0x3d, 0x00, 0x00, 0x04, 0x00]),
    (PLATE_DATA, &[0x48, 0x83, 0xe1, 0xf0, 0x48, 0x8b, 0x41, 0x28, 0x48, 0x85, 0xc0, 0x74]),
    (PLATE_TEXT, &[0x48, 0x8b, 0x81, 0x88, 0x00, 0x00, 0x00, 0x48, 0x8d, 0x91, 0x80, 0x00]),
    (C32, &[0x89, 0xc8, 0x25, 0x00, 0x00, 0x3e, 0x00, 0x3d, 0x00, 0x00, 0x04, 0x00]),
    (WHEEL, &[0x41, 0x89, 0xd0, 0x41, 0x8d, 0x40, 0xe2, 0x83, 0xf8, 0x15, 0x77, 0x21]),
    // the rig updater and transform path that read the cached slot
    (0x0512_5b00, &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x53, 0x48]),
    (0x04f5_27c0, &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53]),
    (HEIGHT_SET, &[0xc5, 0xfa, 0x11, 0x49, 0x48, 0xe9, 0xe6, 0xfc, 0xd1, 0x02]),
    (VISUAL_HEIGHT, &[0x56, 0x48, 0x83, 0xec, 0x40, 0xc5, 0xf8, 0x29, 0x7c, 0x24, 0x30, 0xc5, 0xf8, 0x29, 0x74, 0x24]),
    (0x00d3_5050, &[0x56, 0x48, 0x83, 0xec, 0x20, 0xe8, 0x76, 0x22, 0x70, 0xff, 0x48, 0x85]),
];
const TIMESTAMP: u32 = 0x6af7_83d4;

/// The rows: (label, what one step is, step, limit). Height and width in mm, camber in tenths of a degree.
const ROWS: [(&str, Unit, i32, i32); 6] = [
    ("Front height", Unit::Mm, 5, 100),
    ("Front camber", Unit::Deg, 1, 150),
    ("Front width", Unit::Mm, 5, 100),
    ("Rear height", Unit::Mm, 5, 100),
    ("Rear camber", Unit::Deg, 1, 150),
    ("Rear width", Unit::Mm, 5, 100),
];
const RESET_ALL: usize = 6;
const FH: usize = 0;
const FC: usize = 1;
const FW: usize = 2;
const RH: usize = 3;
const RC: usize = 4;
const RW: usize = 5;

#[derive(Clone, Copy, PartialEq)]
enum Unit {
    Mm,
    Deg,
}

type Basis = [f32; 12];

#[derive(Clone, Copy, Default)]
struct Wheel {
    wheel: usize,
    runtime: usize,
    info: usize,
    root_x: usize,
    orig_h: f32,
    applied_h: f32,
    orig_x: f32,
    applied_x: f32,
    shift: f32,
    orig_basis: Basis,
    applied_basis: Basis,
    left: bool,
}

#[derive(Clone)]
struct Binding {
    veh: usize,
    comp: usize,
    key: String,
    wheels: [Wheel; 4],
}

#[derive(Default)]
pub struct State {
    /// The six settings of the car you're in (or were last in).
    pub vals: [i32; 6],
    bind: Option<Binding>,
    /// Cars you left with a stance on, so getting back in reuses the captured originals.
    parked: Vec<(Binding, [i32; 6])>,
    pub status: String,
    pub version: u32,
    guarded: Option<bool>,
}

pub type Shared = Rc<RefCell<State>>;

fn say(st: &mut State, s: impl Into<String>) {
    let s = s.into();
    if s != st.status {
        viper::log!("stance: {s}");
        st.status = s;
        st.version = st.version.wrapping_add(1);
    }
}

// ---- guarded memory ---------------------------------------------------------------------------------

fn readable(a: usize, n: usize) -> bool {
    (0x1_0000..0x7FFF_FFFF_0000).contains(&a)
        && sys::query(a).is_some_and(|r| r.readable())
        && sys::query(a + n - 1).is_some_and(|r| r.readable())
}

fn writable(a: usize, n: usize) -> bool {
    readable(a, n) && sys::query(a).is_some_and(|r| r.writable()) && sys::query(a + n - 1).is_some_and(|r| r.writable())
}

fn rd<T: Copy>(a: usize) -> Option<T> {
    // SAFETY: the range was checked committed and readable just now (single game thread).
    readable(a, core::mem::size_of::<T>()).then(|| unsafe { core::ptr::read_unaligned(a as *const T) })
}

fn ptr(a: usize) -> Option<usize> {
    rd::<usize>(a).filter(|p| (0x1_0000..0x7FFF_FFFF_0000).contains(p))
}

fn wr<T: Copy>(a: usize, v: T) -> bool {
    if !writable(a, core::mem::size_of::<T>()) {
        return false;
    }
    // SAFETY: checked writable; the game reads these on the same thread.
    unsafe { core::ptr::write_volatile(a as *mut T, v) };
    true
}

fn guards_ok(st: &mut State) -> bool {
    if let Some(ok) = st.guarded {
        return ok;
    }
    let base = game_addr(0);
    let ok = viper::__private::rt::link::game_timestamp() == TIMESTAMP
        && GUARDS.iter().all(|(rva, bytes)| {
            let a = base + *rva as usize;
            readable(a, bytes.len()) && (0..bytes.len()).all(|i| rd::<u8>(a + i) == Some(bytes[i]))
        });
    if !ok {
        viper::log!("stance: this game build doesn't match VI-Stance's guards; Stance stays off");
    }
    st.guarded = Some(ok);
    ok
}

/// SAFETY for the calls below: each function's bytes matched its guard ([`guards_ok`]), and every pointer
/// passed was read from the live vehicle just before.
fn call1(rva: u32, a: usize) -> usize {
    let f: extern "C" fn(usize) -> usize = unsafe { core::mem::transmute(game_addr(rva)) };
    f(a)
}

// ---- reading the car ------------------------------------------------------------------------------------

/// "model.PLATE" for the store, the plate left out when the game won't give it.
fn car_key(veh: usize, model: u64) -> String {
    let plate = (|| {
        let entity = rd::<u32>(veh + 0x9c).filter(|e| *e != 0)?;
        let visual = call1(C16, entity as usize);
        let owner = ptr(visual + 8)?;
        let data = call1(PLATE_DATA, owner);
        if data == 0 {
            return None;
        }
        let text = call1(PLATE_TEXT, data);
        let raw = rd::<[u8; 8]>(text)?;
        let s: String = raw.iter().take_while(|b| **b != 0).filter(|b| b.is_ascii_alphanumeric()).map(|b| b.to_ascii_uppercase() as char).collect();
        (!s.is_empty()).then_some(s)
    })();
    match plate {
        Some(p) => alloc::format!("stance.{model:x}.{p}"),
        None => alloc::format!("stance.{model:x}"),
    }
}

fn valid_basis(b: &Basis) -> bool {
    b.iter().all(|v| v.is_finite() && v.abs() <= 5.0)
        && (0..3).all(|r| {
            let l: f32 = (0..3).map(|j| b[r * 4 + j] * b[r * 4 + j]).sum();
            (0.25..=4.0).contains(&l)
        })
}

/// One wheel, checked as VI-Stance checks it: owned by this car, its own suspension runtime, a sane cached slot.
fn read_wheel(veh: usize, wheel: usize, index: usize) -> Option<Wheel> {
    if wheel == 0 || ptr(wheel + 0x1160)? != veh {
        return None;
    }
    let runtime = ptr(wheel + 0x1180)?;
    if ptr(runtime)? != veh {
        return None;
    }
    let info = ptr(runtime + 8)?;
    let h = rd::<f32>(runtime + 0x48).filter(|h| h.is_finite() && h.abs() <= 1.0)?;
    rd::<f32>(runtime + 0x4c).filter(|v| v.is_finite())?;
    rd::<f32>(info + 0x9c).filter(|v| v.is_finite())?;
    let cap = rd::<u32>(wheel + 0xc10)?;
    let count = rd::<u32>(wheel + 0xc14)?;
    let slot = rd::<u32>(wheel + 0x1010)?;
    if cap != 7 || count == 0 || count > cap || slot >= count {
        return None;
    }
    let ov = ptr(wheel + 0xc08)?;
    if rd::<u8>(ov + 5)? != 0 {
        return None;
    }
    let flags = rd::<u32>(wheel + 0x1198)?;
    let root_x = wheel + 0xc60 + slot as usize * 0x90;
    let x = rd::<f32>(root_x).filter(|x| x.is_finite() && x.abs() <= 5.0)?;
    let basis = rd::<Basis>(root_x - 0x30).filter(valid_basis)?;
    let left = flags & 2 != 0;
    if left != (index == 0 || index == 2) {
        return None;
    }
    Some(Wheel { wheel, runtime, info, root_x, orig_h: h, applied_h: h, orig_x: x, applied_x: x, shift: 0.0, orig_basis: basis, applied_basis: basis, left })
}

fn bind(veh: usize, key: String) -> core::result::Result<Binding, &'static str> {
    let entity = rd::<u32>(veh + 0x9c).filter(|e| *e != 0).ok_or("not a vehicle the game knows")?;
    let comp = call1(C32, entity as usize);
    if comp == 0 || rd::<u32>(comp + 0x94) != Some(4) {
        return Err("only four-wheel cars");
    }
    let wheel_of: extern "C" fn(usize, u32) -> usize = unsafe { core::mem::transmute(game_addr(WHEEL)) };
    let mut wheels = [Wheel::default(); 4];
    for i in 0..4 {
        let w = read_wheel(veh, wheel_of(comp, 30 + i as u32), i).ok_or("this car's wheels couldn't be checked")?;
        if wheels[..i].iter().any(|o| o.runtime == w.runtime) {
            return Err("this car's wheels share a suspension");
        }
        wheels[i] = w;
    }
    Ok(Binding { veh, comp, key, wheels })
}

/// A car's wheels re-read after the game rebuilt them: keeps the first originals when what's there now is
/// ours or the original (VI-Stance's `reconcile_wheel`), so offsets never add up on themselves.
fn reconcile(old: &Wheel, now: &mut Wheel) -> bool {
    let close = |a: f32, b: f32| (a - b).abs() < 0.00001;
    let same = |a: &Basis, b: &Basis| (0..12).all(|j| close(a[j], b[j]));
    let known_h = close(now.orig_h, old.orig_h) || close(now.orig_h, old.applied_h);
    let known_b = same(&now.orig_basis, &old.orig_basis) || same(&now.orig_basis, &old.applied_basis);
    if (old.runtime == now.runtime && !known_h) || (old.root_x == now.root_x && !known_b) {
        return false;
    }
    if known_h {
        now.orig_h = old.orig_h;
    }
    if known_b {
        now.orig_basis = old.orig_basis;
    }
    if close(now.orig_x, old.orig_x) {
        now.orig_x = old.orig_x;
        now.shift = 0.0;
    } else if close(now.orig_x, old.applied_x) || old.root_x == now.root_x {
        now.orig_x = old.orig_x;
        now.shift = old.shift;
    }
    true
}

// ---- applying -------------------------------------------------------------------------------------------

fn camber(orig: &Basis, left: bool, tenths: i32) -> Basis {
    if tenths == 0 {
        return *orig;
    }
    let r = tenths as f32 * if left { -1.0 } else { 1.0 } * core::f32::consts::PI / 1800.0;
    let (s, c) = (libm_sin(r), libm_cos(r));
    let mut out = *orig;
    for row in 0..3 {
        let i = row * 4;
        out[i] = c * orig[i] + s * orig[i + 2];
        out[i + 2] = -s * orig[i] + c * orig[i + 2];
    }
    out
}

// no_std: small-angle series are exact enough for |x| <= 15 degrees (0.27 rad).
fn libm_sin(x: f32) -> f32 {
    let x2 = x * x;
    x * (1.0 - x2 / 6.0 * (1.0 - x2 / 20.0 * (1.0 - x2 / 42.0)))
}
fn libm_cos(x: f32) -> f32 {
    let x2 = x * x;
    1.0 - x2 / 2.0 * (1.0 - x2 / 12.0 * (1.0 - x2 / 30.0))
}

/// Puts `vals` on the bound car. `Err` refuses (something not ours changed); nothing half-written is left
/// unrecorded.
fn apply(b: &mut Binding, vals: &[i32; 6]) -> core::result::Result<(), &'static str> {
    if rd::<u32>(b.comp + 0x10).map_or(true, |m| m & 1 != 0) {
        return Err("the car's own lowered suspension is on; Stance waits");
    }
    let mut plan = [(0f32, 0f32, 0f32, [0f32; 12], 0f32, [0f32; 12]); 4];
    for (i, w) in b.wheels.iter().enumerate() {
        let front = i < 2;
        let (h, cam, wid) = if front { (vals[FH], vals[FC], vals[FW]) } else { (vals[RH], vals[RC], vals[RW]) };
        let cur_x = rd::<f32>(w.root_x).filter(|x| x.is_finite()).ok_or("a wheel moved away")?;
        let cur_h = rd::<f32>(w.runtime + 0x48).filter(|x| x.is_finite()).ok_or("a wheel moved away")?;
        let cur_b = rd::<Basis>(w.root_x - 0x30).filter(valid_basis).ok_or("a wheel moved away")?;
        if (cur_h - w.applied_h).abs() > 0.0001 && (cur_h - w.orig_h).abs() > 0.0001 {
            return Err("something else changed the suspension; Stance stopped");
        }
        if (0..12).any(|j| (cur_b[j] - w.applied_basis[j]).abs() > 0.00001 && (cur_b[j] - w.orig_basis[j]).abs() > 0.00001) {
            return Err("something else turned the wheels; Stance stopped");
        }
        let shift = (if w.left { -1.0 } else { 1.0 }) * wid as f32 / 2000.0;
        let prev = if (cur_x - w.orig_x).abs() < 0.000001 { 0.0 } else { w.shift };
        let tx = cur_x + shift - prev;
        let th = w.orig_h + h as f32 / 1000.0;
        if !tx.is_finite() || tx.abs() > 5.0 || th.abs() > 1.0 {
            return Err("that's past what the game takes");
        }
        plan[i] = (tx, th, shift, camber(&w.orig_basis, w.left, cam), cur_x, cur_b);
    }
    let base_set: extern "C" fn(usize, f32) = unsafe { core::mem::transmute(game_addr(HEIGHT_SET)) };
    let visual: extern "C" fn(usize, f32) = unsafe { core::mem::transmute(game_addr(VISUAL_HEIGHT)) };
    for (w, (tx, th, shift, tb, cur_x, cur_b)) in b.wheels.iter_mut().zip(plan) {
        let mut rig = false;
        if (cur_x - tx).abs() > 0.0000001 {
            if !wr(w.root_x, tx) {
                return Err("a wheel couldn't be moved");
            }
            w.shift = shift;
            rig = true;
        }
        w.applied_x = tx;
        if cur_b != tb {
            if !wr(w.root_x - 0x30, tb) {
                return Err("a wheel couldn't be turned");
            }
            w.applied_basis = tb;
            rig = true;
        }
        if rig {
            let Some(f) = rd::<u8>(w.wheel + 0x1199) else { return Err("a wheel couldn't be refreshed") };
            if !wr(w.wheel + 0x1199, f | 8) {
                return Err("a wheel couldn't be refreshed");
            }
        }
        let cur_h = rd::<f32>(w.runtime + 0x48).unwrap_or(th);
        if (cur_h - th).abs() > 0.0000001 {
            base_set(w.runtime, th);
            let (Some(authored), Some(second)) = (rd::<f32>(w.info + 0x9c), rd::<f32>(w.runtime + 0x4c)) else {
                return Err("the suspension couldn't be read back");
            };
            if (authored + th + second).is_finite() {
                visual(w.wheel + 0xc00, authored + th + second);
            }
            w.applied_h = th;
        }
    }
    Ok(())
}

// ---- store ----------------------------------------------------------------------------------------------

fn pack(v: &[i32; 6]) -> i64 {
    v.iter().enumerate().fold(0i64, |acc, (i, x)| acc | ((((*x + 512) & 0x3ff) as i64) << (i * 10)))
}

fn unpack(p: i64) -> [i32; 6] {
    let mut v = [0; 6];
    for (i, x) in v.iter_mut().enumerate() {
        *x = (((p >> (i * 10)) & 0x3ff) as i32 - 512).clamp(-ROWS[i].3, ROWS[i].3);
    }
    v
}

fn save(g: &Game<'_>, key: &str, v: &[i32; 6]) {
    let s = g.store();
    if *v == [0; 6] {
        let _ = s.remove(key);
    } else {
        let _ = s.set(key, pack(v));
    }
}

// ---- the task -------------------------------------------------------------------------------------------

/// Keeps the stance on the car you're in (about every half second).
pub fn start(g: &Game<'_>, st: &Shared) {
    let st = st.clone();
    g.every(500, move |g| {
        let mut s = st.borrow_mut();
        tick(g, &mut s);
        Ok(Flow::Continue)
    });
}

fn tick(g: &Game<'_>, s: &mut State) {
    let me = g.player().ok();
    let car = me.as_ref().and_then(|p| p.vehicle().ok().flatten()).map(|v| (v.address(), v.model().map_or(0, |m| m.hash())));
    let Some((veh, model)) = car else {
        // left the car: park its binding so getting back in reuses the originals
        if let Some(b) = s.bind.take() {
            let vals = s.vals;
            s.parked.retain(|(p, _)| p.veh != b.veh);
            s.parked.push((b, vals));
            if s.parked.len() > 8 {
                s.parked.remove(0);
            }
        }
        return;
    };
    if s.bind.as_ref().is_some_and(|b| b.veh == veh) {
        let vals = s.vals;
        if vals != [0; 6] || s.bind.as_ref().is_some_and(|b| b.wheels.iter().any(|w| w.applied_h != w.orig_h || w.applied_basis != w.orig_basis || w.shift != 0.0)) {
            refresh(s, &vals);
        }
        return;
    }
    // a different car (or the first): park the old one, bind this one
    if let Some(b) = s.bind.take() {
        let vals = s.vals;
        s.parked.retain(|(p, _)| p.veh != b.veh);
        s.parked.push((b, vals));
    }
    if !guards_ok(s) {
        s.vals = [0; 6];
        say(s, "Stance needs the 1.0.2.1 game; it's off on this build");
        return;
    }
    let key = car_key(veh, model);
    let parked = s.parked.iter().position(|(p, _)| p.veh == veh && p.key == key).map(|i| s.parked.remove(i));
    match bind(veh, key.clone()) {
        Ok(mut b) => {
            let vals = match parked {
                Some((old, vals)) => {
                    if !(0..4).all(|i| reconcile(&old.wheels[i], &mut b.wheels[i])) {
                        s.vals = vals;
                        say(s, "This car's suspension was changed by something else; Stance left it");
                        return;
                    }
                    vals
                }
                None => g.store().get_i64(&key).map_or([0; 6], unpack),
            };
            s.vals = vals;
            s.bind = Some(b);
            if vals != [0; 6] {
                refresh(s, &vals);
                if s.bind.is_some() {
                    say(s, "Your stance for this car is back on");
                }
            } else {
                say(s, "");
            }
        }
        Err(e) => {
            s.vals = [0; 6];
            say(s, alloc::format!("Stance isn't available on this car: {e}"));
        }
    }
    s.version = s.version.wrapping_add(1);
}

/// Applies the current values; on a refusal the car is let go (re-bound fresh on the next change).
fn refresh(s: &mut State, vals: &[i32; 6]) {
    let Some(b) = s.bind.as_mut() else { return };
    if let Err(e) = apply(b, vals) {
        // the game may have rebuilt the wheels: one fresh binding, reconciled, then try again
        let (veh, key) = (b.veh, b.key.clone());
        if let Ok(mut nb) = bind(veh, key) {
            let old = b.wheels;
            if (0..4).all(|i| reconcile(&old[i], &mut nb.wheels[i])) && apply(&mut nb, vals).is_ok() {
                s.bind = Some(nb);
                return;
            }
        }
        s.bind = None;
        say(s, e);
    }
}

// ---- the page -------------------------------------------------------------------------------------------

fn shown(unit: Unit, v: i32) -> String {
    match unit {
        Unit::Mm => alloc::format!("{v:+} mm"),
        Unit::Deg => {
            let sign = if v < 0 { "-" } else if v > 0 { "+" } else { "" };
            alloc::format!("{sign}{}.{}°", v.abs() / 10, v.abs() % 10)
        }
    }
}

pub fn rows(st: &Shared) -> Vec<Row> {
    let s = st.borrow();
    let mut rows: Vec<Row> = ROWS
        .iter()
        .enumerate()
        .map(|(i, (label, unit, step, max))| {
            let what = match unit {
                Unit::Mm if label.ends_with("height") => alloc::format!("Left / Right: {step} mm lower / higher (up to {max} mm). Enter resets it."),
                Unit::Mm => alloc::format!("Left / Right: {step} mm narrower / wider, both wheels together (up to {max} mm). Enter resets it."),
                Unit::Deg => String::from("Left / Right: 0.1° steps; negative tilts the tyre tops in (up to 15°). Enter resets it."),
            };
            Row::value(*label, shown(*unit, s.vals[i])).description(what)
        })
        .collect();
    rows.push(Row::action("Reset all").description("Puts this car back to its own ride height, camber and track."));
    rows
}

/// Rebuilds the open page's rows (the values changed).
fn redraw(menu: &mut Menu, st: &Shared) {
    let r = rows(st);
    if let Some(p) = menu.page_mut() {
        p.set_rows(r);
    }
}

pub fn page(g: &Game<'_>, st: &Shared) -> Page {
    // bind now, so the page shows this car's saved values
    tick(g, &mut st.borrow_mut());
    Page::new(PAGE, "Stance", rows(st))
}

fn change(g: &Game<'_>, st: &Shared, f: impl FnOnce(&mut [i32; 6])) {
    let mut s = st.borrow_mut();
    tick(g, &mut s);
    if s.bind.is_none() {
        if s.status.is_empty() {
            say(&mut s, "Get in a car first");
        }
        return;
    }
    let mut vals = s.vals;
    f(&mut vals);
    let key = s.bind.as_ref().map(|b| b.key.clone()).unwrap_or_default();
    refresh(&mut s, &vals);
    if s.bind.is_some() {
        s.vals = vals;
        save(g, &key, &vals);
        say(&mut s, "Experimental (VI-Stance port): check how it drives before a long trip");
        s.version = s.version.wrapping_add(1);
    }
}

pub fn adjusted(g: &Game<'_>, menu: &mut Menu, st: &Shared, row: usize, delta: i32) {
    let Some((_, _, step, max)) = ROWS.get(row) else { return };
    change(g, st, |v| v[row] = (v[row] + delta * step).clamp(-max, *max));
    redraw(menu, st);
}

pub fn selected(g: &Game<'_>, menu: &mut Menu, st: &Shared, row: usize) {
    if row == RESET_ALL {
        change(g, st, |v| *v = [0; 6]);
    } else if row < ROWS.len() {
        change(g, st, |v| v[row] = 0);
    }
    redraw(menu, st);
}

/// The stance currently active or parked for `veh`, or all zeros if none.
pub fn current_for(st: &Shared, veh: usize) -> [i32; 6] {
    let s = st.borrow();
    if s.bind.as_ref().is_some_and(|b| b.veh == veh) {
        return s.vals;
    }
    if let Some((_, vals)) = s.parked.iter().find(|(b, _)| b.veh == veh) {
        return *vals;
    }
    [0; 6]
}

/// Applies saved stance values to `v` and persists them under `v`'s stance key so the background
/// stance task keeps them active.
pub fn apply_to(g: &Game<'_>, st: &Shared, v: &viper::Vehicle<'_>, vals: [i32; 6]) {
    if vals == [0; 6] {
        return;
    }
    let mut s = st.borrow_mut();
    if !guards_ok(&mut s) {
        return;
    }
    let veh = v.address();
    let model = v.model().map(|m| m.hash()).unwrap_or(0);
    let key = car_key(veh, model);
    save(g, &key, &vals);
    let seated = g.player().ok().is_some_and(|p| p.vehicle().ok().flatten().is_some_and(|pv| pv.address() == veh));
    if s.bind.as_ref().is_some_and(|b| b.veh == veh) {
        refresh(&mut s, &vals);
        if s.bind.is_some() {
            s.vals = vals;
            s.version = s.version.wrapping_add(1);
        }
        return;
    }
    if let Ok(mut b) = bind(veh, key) {
        if apply(&mut b, &vals).is_ok() {
            if seated {
                s.bind = Some(b);
                s.vals = vals;
            } else {
                s.parked.retain(|(p, _)| p.veh != veh);
                s.parked.push((b, vals));
            }
            s.version = s.version.wrapping_add(1);
        }
    }
}

