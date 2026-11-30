//! Ped scale. GTA VI has no ped-scale command. What was tried, in game:
//! - The model's metadata `Scale` (+0x1cc in the model info, found from Lucia's 0.942 and Jason's
//!   1.027): read only when a ped is created.
//! - The ped's matrix rows: they hold the size while standing still, but the game rebuilds the
//!   matrix as the ped moves. VIper wrote it ~6 times a second, then SHVI every frame
//!   (`player.holdscale`); both snapped back on moving, so the game rebuilds it after scripts run,
//!   from a scale it keeps elsewhere.
//! - A copy of the model's value in the ped object itself: none (0 candidates).
//!
//! So the ped's sub-objects are searched too (skeleton, physics instance...): a pointer in the ped
//! leading to an `f32` equal to the ped's model value, kept only where every ped nearby holds its own
//! model's value at the same path. That copy is held at `base * factor` (VIper, a few times a second:
//! the game doesn't rewrite its own source). SHVI's per-frame matrix hold stays on as well. Every step
//! is logged (`ped scale:` lines), including the matrix row length the game uses.

use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;

use viper::{Flow, Game, Model, Result, TaskId};

use crate::logic::joaat;

pub const CHOICES: [(&str, f32); 5] = [("25%", 0.25), ("50%", 0.5), ("100% (Normal)", 1.0), ("125%", 1.25), ("150%", 1.5)];

/// Lucia's and Jason's model keys, and their metadata `Scale` by internal name.
const STORY: [u64; 2] = [0x6B13_B6B4_3F95_9856, 0xFBF1_DAE4_1545_B75D];
const STORY_SCALES: [(u32, f32); 2] = [(joaat("player_story000_00"), 0.942), (joaat("player_story000_01"), 1.027)];
/// How far into a model info / a ped / a ped's sub-object to look.
const MODEL_SPAN: usize = 0x800;
const PED_SPAN: usize = 0x1800;
const SUB_SPAN: usize = 0x400;
/// More matching paths than this means the value isn't telling.
const MAX_PATHS: usize = 6;

pub struct ScaleState {
    pub scale: f32,
    /// The model scale field: not looked for yet, or its offset.
    field: Option<Option<usize>>,
    /// The ped's copy: not looked for yet, or `(pointer field, offset)` paths (empty: not found).
    paths: Option<Vec<(usize, usize)>>,
    task: Option<TaskId>,
    pub status: String,
    pub version: u32,
}

impl Default for ScaleState {
    fn default() -> Self {
        Self { scale: 1.0, field: None, paths: None, task: None, status: String::new(), version: 0 }
    }
}

pub type Shared = Rc<RefCell<ScaleState>>;

fn status(st: &Shared, text: String) {
    viper::log!("ped scale: {text}");
    let mut s = st.borrow_mut();
    s.status = text;
    s.version = s.version.wrapping_add(1);
}

fn model_field(g: &Game<'_>, st: &Shared) -> Option<usize> {
    if let Some(f) = st.borrow().field {
        return f;
    }
    let known: Vec<(Model, f32)> = STORY
        .iter()
        .filter_map(|&k| {
            let m = Model::from_hash(k);
            let name = g.model_name_hash(m)?;
            STORY_SCALES.iter().find(|s| s.0 == name).map(|s| (m, s.1))
        })
        .collect();
    let found = if known.len() == 2 { g.find_model_f32(&known, MODEL_SPAN) } else { None };
    viper::log!("ped scale: model scale field {found:x?}");
    st.borrow_mut().field = Some(found);
    found
}

fn base_of(g: &Game<'_>, off: usize, model: Model) -> Option<f32> {
    g.model_f32(model, off).filter(|v| (0.2..5.0).contains(v))
}

/// Finds the ped's own copy of the scale (once), one pointer deep.
fn paths(g: &Game<'_>, st: &Shared, off: usize) -> Vec<(usize, usize)> {
    if let Some(p) = st.borrow().paths.clone() {
        return p;
    }
    let Ok(me) = g.player() else { return Vec::new() };
    let Some(base) = me.model().ok().and_then(|m| base_of(g, off, m)) else { return Vec::new() };
    let rows = me.basis().map(|r| r[0].length()).unwrap_or(0.0);
    viper::log!("ped scale: player model scale {base:.4}, matrix row length {rows:.4}");
    let mut found = g.entity_f32_paths(me.address(), base, PED_SPAN, SUB_SPAN);
    let first = found.len();
    let mut checked = 0;
    if let Ok(at) = me.position() {
        for p in g.peds_near(at, 50.0).into_iter().filter(|p| p.address() != me.address()).take(20) {
            let Some(b) = p.model().ok().and_then(|m| base_of(g, off, m)) else { continue };
            found.retain(|&(f, o)| {
                g.entity_ptr_at(p.address(), f).and_then(|q| g.entity_f32(q, o)).is_some_and(|v| (v - b).abs() < 1e-5)
            });
            checked += 1;
        }
    }
    viper::log!("ped scale: sub-object candidates {first} -> {} after {checked} nearby peds: {:x?}", found.len(), found);
    if found.len() > MAX_PATHS || checked == 0 {
        found.clear();
    }
    st.borrow_mut().paths = Some(found.clone());
    found
}

fn write_paths(g: &Game<'_>, paths: &[(usize, usize)], value: f32) {
    let Ok(me) = g.player() else { return };
    for &(f, o) in paths {
        if let Some(q) = g.entity_ptr_at(me.address(), f) {
            let _ = g.set_entity_f32(q, o, value);
        }
    }
}

/// Sets the player's size (1.0 = normal) and holds it.
pub fn set(g: &Game<'_>, st: &Shared, scale: f32) -> Result<()> {
    if let Some(t) = st.borrow_mut().task.take() {
        g.cancel(t);
    }
    st.borrow_mut().scale = scale;
    let pct = (scale * 100.0 + 0.5) as u32;
    let normal = (scale - 1.0).abs() < 1e-3;
    let found = model_field(g, st).map(|off| (off, paths(g, st, off)));
    if normal {
        crate::shvi::line(g, "player.holdscale off");
        if let Some((off, p)) = &found {
            if let Some(b) = g.player().and_then(|me| me.model()).ok().and_then(|m| base_of(g, *off, m)) {
                write_paths(g, p, b);
            }
        }
        status(st, String::from("Normal size"));
        return Ok(());
    }
    crate::shvi::send(g, format!("player.scale {scale:.2}\r\nplayer.holdscale on\r\n").as_bytes());
    match found {
        Some((off, p)) if !p.is_empty() => {
            let st2 = st.clone();
            let task = g.every(100, move |g| {
                let Ok(model) = g.player().and_then(|me| me.model()) else { return Ok(Flow::Continue) };
                if let Some(b) = base_of(g, off, model) {
                    let f = st2.borrow().scale;
                    write_paths(g, &p, b * f);
                }
                Ok(Flow::Continue)
            });
            st.borrow_mut().task = Some(task);
            status(st, format!("{pct}%: ped scale copy held, plus the matrix every frame"));
        }
        _ => status(st, format!("{pct}%: matrix held every frame by SHVI (no scale copy found on the ped)")),
    }
    Ok(())
}
