//! Vehicle > Spawn settings: how a spawned vehicle arrives (2026-12-01). Seat the player in it, delete or keep
//! the previous vehicle, and what it comes with (engine running, invincible, clean). Kept in the mod's store,
//! so they last between sessions.

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use viper::{Error, Flow, Game, Model, Page, Result, Row, Vec3};
use viper::__private::rt::engine;

#[path = "spawn_seat_gate.rs"]
mod seat_gate;

/// Vehicle > Spawn settings.
pub const PAGE: u32 = 42;

struct Setting {
    key: &'static str,
    label: &'static str,
    help: &'static str,
    on: AtomicBool,
}

const fn setting(key: &'static str, label: &'static str, help: &'static str, on: bool) -> Setting {
    Setting { key, label, help, on: AtomicBool::new(on) }
}

static SETTINGS: [Setting; 6] = [
    setting("spawn.sit", "Sit in vehicle", "Puts you in the driver's seat when spawning on foot. Off: it's parked beside you.", true),
    setting("spawn.delete", "Delete previous vehicle", "Removes the last vehicle you spawned. Exit your current vehicle first.", true),
    setting("spawn.engine", "Engine running", "Starts the engine as it arrives.", true),
    setting("spawn.invincible", "Invincible", "The new vehicle takes no damage.", false),
    setting("spawn.clean", "Clean", "Arrives repaired and spotless.", true),
    setting(
        "spawn.calm",
        "Never wanted for 3 s",
        "Turns on Never wanted as you spawn and off again 3 seconds later. Does nothing if Never wanted is already on.",
        true,
    ),
];
const SIT: usize = 0;
const DELETE: usize = 1;
const ENGINE: usize = 2;
const INVINCIBLE: usize = 3;
const CLEAN: usize = 4;
const CALM: usize = 5;

/// How long "Never wanted for 3 s" lasts.
const CALM_MS: u64 = 3_000;
/// Whether Never wanted is on because of a spawn (so its timer may turn it off), and which spawn's timer counts.
static CALM_ON: AtomicBool = AtomicBool::new(false);
static CALM_GEN: AtomicU32 = AtomicU32::new(0);

/// How long to wait for the spawned vehicle to finish settling.
const FIND_MS: u64 = 8_000;
static PREPARING_SPAWN: AtomicBool = AtomicBool::new(false);
const TICK_MS: u64 = 250;

fn on(i: usize) -> bool {
    SETTINGS[i].on.load(Ordering::Relaxed)
}

/// "Sit in vehicle": seat the player in a car spawned elsewhere (the add-on test menu follows it too).
pub fn sit() -> bool {
    on(SIT)
}

/// "Delete previous vehicle".
pub fn delete() -> bool {
    on(DELETE)
}

/// Reads the saved settings (once the game is up).
pub fn load(g: &Game<'_>) {
    let store = g.store();
    for s in &SETTINGS {
        if let Some(v) = store.get_bool(s.key) {
            s.on.store(v, Ordering::Relaxed);
        }
    }
}

pub fn page() -> Page {
    let rows = SETTINGS.iter().map(|s| Row::toggle(s.label, s.on.load(Ordering::Relaxed)).description(s.help)).collect();
    Page::new(PAGE, "Spawn settings", rows)
}

pub fn toggled(g: &Game<'_>, row: usize, value: bool) {
    let Some(s) = SETTINGS.get(row) else { return };
    s.on.store(value, Ordering::Relaxed);
    let store = g.store();
    let _ = store.set(s.key, value);
    if let Err(e) = store.save() {
        viper::log!("spawn settings: not saved: {e}");
    }
}

/// True while the menu is preparing a spawn or the SDK is waiting for stable ground.
pub fn pending(g: &Game<'_>) -> bool {
    PREPARING_SPAWN.load(Ordering::Relaxed) || g.vehicle_spawn_pending()
}

/// Spawns `model` the way the settings say.
pub fn spawn(g: &Game<'_>, model: Model) -> Result<()> {
    spawn_with(g, model, None)
}

/// Spawns an add-on car (Cars > your add-on cars): always invincible, with no dents and no breaking parts, whatever
/// Spawn settings > Invincible says (2026-12-20, user: add-on cars come out invincible with no visual damage).
pub fn spawn_addon(g: &Game<'_>, model: Model) -> Result<()> {
    spawn_inner(g, model, None, true)
}

/// Spawns `model`; `delete` overrides the "Delete previous vehicle" setting (a repaint replaces the car).
pub fn spawn_with(g: &Game<'_>, model: Model, delete: Option<bool>) -> Result<()> {
    spawn_inner(g, model, delete, false)
}

/// `god`: invincible and no visible damage regardless of the Invincible setting.
fn spawn_inner(g: &Game<'_>, model: Model, delete: Option<bool>, god: bool) -> Result<()> {
    if pending(g) {
        return Err(Error::Refused("a vehicle is still spawning"));
    }
    let me = g.player()?;
    let sit = on(SIT);
    let delete = delete.unwrap_or_else(|| on(DELETE));
    // Do not issue a forced exit from the menu. An occupied request leaves
    // the current car alone and can be retried after the normal exit.
    if seat_gate::blocks_spawn(sit, delete, me.vehicle()?.is_some()) {
        return Err(Error::Refused("exit your current vehicle before spawning another"));
    }
    let mut previous = if delete {
        g.last_cheat_vehicle().map(|v| (v.address(), v.slot()))
    } else {
        None
    };
    PREPARING_SPAWN.store(true, Ordering::Relaxed);
    super::say(g, "Vehicle spawning…");
    let mut waited = 0;
    let mut clear_ticks = 0;
    g.every(100, move |g| {
        waited += 100;
        let ready = (|| -> Result<bool> {
            let me = g.player()?;
            let occupied = me.vehicle()?.is_some();
            if seat_gate::blocks_spawn(sit, delete, occupied) {
                // If the player re-entered while waiting, never delete a car
                // captured before the seat transition.
                previous = None;
                clear_ticks = 0;
                return Ok(false);
            }
            let pos = me.position()?;
            let local = engine::ground_z(Vec3::new(pos.x, pos.y, pos.z + 2.0));
            // If the previous vehicle left the player below loaded terrain, recover before
            // handing that position to the game's vehicle cheat.
            if !occupied && local.is_none_or(|z| (z - pos.z).abs() > 2.5) {
                if let Some(z) = engine::terrain_height(pos.x, pos.y).filter(|&z| z > pos.z + 2.0) {
                    unsafe { engine::set_ped_position(me.address(), Vec3::new(pos.x, pos.y, z + 1.0), true); }
                    clear_ticks = 0;
                    return Ok(false);
                }
            }
            clear_ticks += 1;
            if clear_ticks < 4 { return Ok(false); }
            if let Some((ptr, slot)) = previous {
                if let Some(v) = g.vehicle_at(ptr).filter(|v| v.slot() == slot) {
                    if let Err(e) = v.entity().delete() { viper::log!("spawn: previous vehicle removal refused: {e}"); }
                }
            }
            if on(CALM) { calm_window(g); }
            g.keep_cheat_vehicle();
            g.spawn_vehicle_cheat(model)?;
            g.await_cheat_vehicle_seat(model, sit)?;
            if god || on(ENGINE) || on(INVINCIBLE) || on(CLEAN) { set_up_when_here(g, model, sit, god); }
            Ok(true)
        })();
        match ready {
            Ok(false) if waited < FIND_MS => Ok(Flow::Continue),
            Ok(true) => { PREPARING_SPAWN.store(false, Ordering::Relaxed); Ok(Flow::Stop) }
            Ok(false) => { PREPARING_SPAWN.store(false, Ordering::Relaxed); super::say(g, "Vehicle spawn cancelled: exit the vehicle and try again"); Ok(Flow::Stop) }
            Err(e) => { PREPARING_SPAWN.store(false, Ordering::Relaxed); viper::log!("spawn preparation failed: {e}"); super::say(g, "Vehicle spawn failed"); Ok(Flow::Stop) }
        }
    });
    Ok(())
}

/// Never wanted for [`CALM_MS`] from now (a spawn within the window extends it). Left alone when the player
/// already has Never wanted on themselves.
fn calm_window(g: &Game<'_>) {
    let already = g.max_wanted_level() == 0;
    if already && !CALM_ON.load(Ordering::Relaxed) {
        return;
    }
    if !already {
        // The engine's own Never wanted is what holds the wanted level at zero; the SHVI request only
        // raced with it and reported "busy or unavailable", so it is not sent.
        if let Err(e) = g.player().and_then(|me| me.never_wanted(true)) {
            viper::log!("spawn calm: never wanted on failed: {e}");
            return;
        }
        CALM_ON.store(true, Ordering::Relaxed);
        viper::log!("spawn calm: never wanted on for {CALM_MS} ms");
    } else {
        viper::log!("spawn calm: window extended to {CALM_MS} ms from now");
    }
    let gen = CALM_GEN.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    g.after(CALM_MS, move |g| {
        if CALM_GEN.load(Ordering::Relaxed) != gen || !CALM_ON.swap(false, Ordering::Relaxed) {
            return Ok(());
        }
        g.player()?.never_wanted(false)?;
        viper::log!("spawn calm: never wanted off");
        Ok(())
    });
}

/// The player toggled Never wanted themselves: a running spawn window must not turn it off.
pub fn calm_cancel() {
    CALM_ON.store(false, Ordering::Relaxed);
}

/// Sets the spawned vehicle up (engine, invincible, clean) once it's there: the one you're in, or the nearest
/// of that model.
fn set_up_when_here(g: &Game<'_>, model: Model, sit: bool, god: bool) {
    let mut waited = 0u64;
    g.every(TICK_MS, move |g| {
        waited += TICK_MS;
        if waited > FIND_MS {
            viper::log!("spawn settings: the new vehicle wasn't found to set up");
            return Ok(Flow::Stop);
        }
        let Some(v) = g.last_cheat_vehicle().filter(|v| v.model().is_ok_and(|m| m == model)) else { return Ok(Flow::Continue) };
        if on(CLEAN) {
            let _ = v.repair();
            let _ = v.set_dirt(0.0);
        }
        if god || on(INVINCIBLE) {
            let _ = v.set_invincible(true);
            // no dents either; SHVI's calls reach the vehicle you're in, so only when sitting in it
            if sit {
                crate::invincible_looks(g, true);
            } else if god {
                // not seated: the repair loop still keeps it free of dents once you get in (it repairs the invincible
                // vehicle you sit in every second)
                crate::invincible_repairs(g);
            }
        }
        if on(ENGINE) {
            let _ = v.set_engine_on(true, true, false);
        }
        Ok(Flow::Stop)
    });
}
