//! Camera page: first person, the third-person field of view and a free camera (2026-12-03, from the personal
//! Developer page, where they were tried out from 2026-12-01).
//!
//! The menu only runs a few times a second, so placing and turning the cameras is the ScriptHookVI plugin
//! `shvi\plugins\furrvi_cam.asi`'s job (every frame). The menu talks to it through files in
//! `mods\viper-trainer\`:
//! - `dev_fpcam.txt`   "on <camera id> <game base hex>" / "off": the first-person script camera
//! - `dev_fov.txt`     "<degrees> <game base hex>" / "off": the third-person camera's field of view
//! - `dev_freecam.txt` "on <camera id> <game base hex>" / "off": the free camera

use super::*;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use viper::Flow;

/// The Camera page (well clear of the menu's other page ids).
pub const PAGE: u32 = 880;
const ROW_FP: usize = 0;
const ROW_FOV: usize = 1;
const ROW_FREE: usize = 2;

const CAM_FILE: &str = "dev_fpcam.txt";
const FREE_FILE: &str = "dev_freecam.txt";
const FOV_FILE: &str = "dev_fov.txt";
/// The first-person camera's field of view (degrees).
const FP_FOV: f32 = 70.0;
/// Third-person field of view: 0 = the game's own.
const FOV_MIN: u32 = 30;
const FOV_MAX: u32 = 110;
const FOV_STEP: u32 = 5;
const FOV_FIRST: u32 = 50; // the first step up from the game's own
const FOV_KEY: &str = "dev.fov3p";

static FOV: AtomicU32 = AtomicU32::new(u32::MAX); // MAX: not read from the store yet
static FP: AtomicBool = AtomicBool::new(false);
static FP_RUN: AtomicU32 = AtomicU32::new(0);
static FREE: AtomicBool = AtomicBool::new(false);
static FREE_RUN: AtomicU32 = AtomicU32::new(0);

fn game_base() -> usize {
    viper::__private::rt::link::game_addr(0)
}

fn fov(g: &Game<'_>) -> u32 {
    let f = FOV.load(Ordering::Relaxed);
    if f != u32::MAX {
        return f;
    }
    let f = g.store().get_i64(FOV_KEY).map_or(0, |v| if v <= 0 { 0 } else { (v as u32).clamp(FOV_MIN, FOV_MAX) });
    FOV.store(f, Ordering::Relaxed);
    f
}

/// Tells the camera plugin (with this run's game base, which it checks).
fn fov_send(g: &Game<'_>, f: u32) {
    let text = if f == 0 { String::from("off") } else { alloc::format!("{f} {:x}", game_base()) };
    let _ = g.write_mod_file(FOV_FILE, text.as_bytes());
}

/// Once the game is up: the saved field of view goes to the plugin; no camera is left on from an earlier run.
pub fn start(g: &Game<'_>) {
    let _ = g.write_mod_file(CAM_FILE, b"off");
    let _ = g.write_mod_file(FREE_FILE, b"off");
    let f = fov(g);
    fov_send(g, f);
}

fn fov_row(f: u32) -> Row {
    let shown = if f == 0 { String::from("Default") } else { alloc::format!("{f}\u{b0}") };
    Row::value("Field of view", shown)
        .description("The third-person camera's view angle. Left / Right: 5\u{b0} narrower or wider; all the way left is the game's own.")
}

pub fn main_row() -> Row {
    Row::submenu("Camera").description("First person, field of view and a free camera.")
}

pub fn page(g: &Game<'_>) -> Page {
    Page::new(
        PAGE,
        "Camera",
        alloc::vec![
            Row::toggle("First person", FP.load(Ordering::Relaxed))
                .description("A camera at your character's eyes that turns with the mouse or right stick."),
            fov_row(fov(g)),
            Row::toggle("Free camera", FREE.load(Ordering::Relaxed)).description(
                "Fly anywhere: WASD to move, mouse to look, Space / Ctrl up and down, Shift fast, Alt slow. You stay where you are."
            ),
        ],
    )
}

fn first_person_on(g: &Game<'_>) -> Result<()> {
    g.player()?; // in game
    let view = g.gameplay_camera();
    let cam = g.create_camera(view.position, view.rotation, FP_FOV)?;
    let _ = cam.set_clip(0.05, 5000.0);
    g.render_cameras(&cam, 250)?;
    // the plugin places it at the head and turns it every frame (and hands the screen back to the gameplay camera
    // while the phone or the weapon wheel is up, through the game's camera director at RVAs from the base)
    let _ = g.write_mod_file(CAM_FILE, alloc::format!("on {} {:x}", cam.id(), game_base()).as_bytes());
    let run = FP_RUN.fetch_add(1, Ordering::Relaxed) + 1;
    FP.store(true, Ordering::Relaxed);
    g.every(200, move |g| {
        // a game event (a call, cops...) destroyed the camera while it's still on: a new one
        if FP.load(Ordering::Relaxed) && FP_RUN.load(Ordering::Relaxed) == run && !cam.exists() && first_person_on(g).is_ok() {
            return Ok(Flow::Stop);
        }
        if !FP.load(Ordering::Relaxed) || FP_RUN.load(Ordering::Relaxed) != run || !cam.exists() {
            let _ = g.write_mod_file(CAM_FILE, b"off");
            let _ = g.stop_rendering_cameras(250);
            cam.destroy();
            if FP_RUN.load(Ordering::Relaxed) == run {
                FP.store(false, Ordering::Relaxed);
            }
            return Ok(Flow::Stop);
        }
        Ok(Flow::Continue)
    });
    Ok(())
}

fn free_camera_on(g: &Game<'_>) -> Result<()> {
    g.player()?;
    let view = g.gameplay_camera();
    let cam = g.create_camera(view.position, view.rotation, view.fov.clamp(30.0, 110.0))?;
    let _ = cam.set_clip(0.05, 10000.0);
    g.render_cameras(&cam, 250)?;
    let _ = g.write_mod_file(FREE_FILE, alloc::format!("on {} {:x}", cam.id(), game_base()).as_bytes());
    let run = FREE_RUN.fetch_add(1, Ordering::Relaxed) + 1;
    FREE.store(true, Ordering::Relaxed);
    g.every(200, move |g| {
        if FREE.load(Ordering::Relaxed) && FREE_RUN.load(Ordering::Relaxed) == run && !cam.exists() && free_camera_on(g).is_ok() {
            return Ok(Flow::Stop);
        }
        if !FREE.load(Ordering::Relaxed) || FREE_RUN.load(Ordering::Relaxed) != run || !cam.exists() {
            let _ = g.write_mod_file(FREE_FILE, b"off");
            let _ = g.stop_rendering_cameras(250);
            cam.destroy();
            if FREE_RUN.load(Ordering::Relaxed) == run {
                FREE.store(false, Ordering::Relaxed);
            }
            return Ok(Flow::Stop);
        }
        Ok(Flow::Continue)
    });
    Ok(())
}

pub fn adjusted(g: &Game<'_>, menu: &mut Menu, row: usize, delta: i32) -> Result<()> {
    if row != ROW_FOV {
        return Ok(());
    }
    let next = match (fov(g), delta < 0) {
        (0, true) => 0,
        (0, false) => FOV_FIRST,
        (f, true) if f <= FOV_MIN => 0,
        (f, true) => f - FOV_STEP,
        (f, false) => (f + FOV_STEP).min(FOV_MAX),
    };
    FOV.store(next, Ordering::Relaxed);
    fov_send(g, next);
    let store = g.store();
    let _ = store.set(FOV_KEY, next);
    let _ = store.save();
    if let Some(r) = menu.page_mut().filter(|p| p.id == PAGE).and_then(|p| p.rows.get_mut(ROW_FOV)) {
        *r = fov_row(next);
    }
    Ok(())
}

pub fn toggled(g: &Game<'_>, menu: &mut Menu, row: usize, on: bool) -> Result<()> {
    match row {
        ROW_FREE => {
            if on {
                if FP.load(Ordering::Relaxed) {
                    // first person off first (its clean-up stops the script cameras), then the free camera
                    FP.store(false, Ordering::Relaxed);
                    if let Some(r) = menu.page_mut().filter(|p| p.id == PAGE).and_then(|p| p.rows.get_mut(ROW_FP)) {
                        r.kind = viper::menu::RowKind::Toggle(false);
                    }
                    g.after(500, |g| free_camera_on(g));
                } else {
                    free_camera_on(g)?;
                }
                // the menu closes: while it's open it holds the mouse and keys the camera flies with
                menu.close();
            } else {
                FREE.store(false, Ordering::Relaxed);
            }
            say(g, if on { "Free camera on" } else { "Free camera off" });
        }
        ROW_FP => {
            if on {
                if FREE.load(Ordering::Relaxed) {
                    FREE.store(false, Ordering::Relaxed);
                    if let Some(r) = menu.page_mut().filter(|p| p.id == PAGE).and_then(|p| p.rows.get_mut(ROW_FREE)) {
                        r.kind = viper::menu::RowKind::Toggle(false);
                    }
                    g.after(500, |g| first_person_on(g));
                } else {
                    first_person_on(g)?;
                }
            } else {
                FP.store(false, Ordering::Relaxed);
            }
            say(g, if on { "First person on" } else { "First person off" });
        }
        _ => {}
    }
    Ok(())
}
