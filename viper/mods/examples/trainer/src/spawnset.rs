//! Vehicle > Spawn settings: how a spawned vehicle arrives (2026-12-01). Seat the player in it, delete or keep
//! the previous vehicle, and what it comes with (engine running, invincible, clean). Kept in the mod's store,
//! so they last between sessions.

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use viper::{Flow, Game, Model, Page, Result, Row};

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
    setting("spawn.sit", "Sit in vehicle", "Puts you in the driver's seat. Off: it's parked beside you.", true),
    setting("spawn.delete", "Delete previous vehicle", "Removes the vehicle you spawned (or are in) before. Off: it stays where it is.", true),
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

/// How long to look for the spawned vehicle to set it up, and how close to the player it is.
const FIND_MS: u64 = 8_000;
const FIND_RADIUS: f32 = 15.0;
const TICK_MS: u64 = 250;

fn on(i: usize) -> bool {
    SETTINGS[i].on.load(Ordering::Relaxed)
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

/// Spawns `model` the way the settings say.
pub fn spawn(g: &Game<'_>, model: Model) -> Result<()> {
    spawn_with(g, model, None)
}

/// Spawns `model`; `delete` overrides the "Delete previous vehicle" setting (a repaint replaces the car).
pub fn spawn_with(g: &Game<'_>, model: Model, delete: Option<bool>) -> Result<()> {
    let me = g.player()?;
    let sit = on(SIT);
    let delete = delete.unwrap_or_else(|| on(DELETE));
    if on(CALM) {
        calm_window(g);
    }
    if me.vehicle()?.is_some() {
        if delete {
            // out of the current vehicle and it's deleted
            me.abandon_vehicle()?;
            super::say(g, "Previous vehicle deleted");
        } else if sit {
            // out of it, and it stays
            me.warp_out()?;
        }
    }
    if !delete {
        // the game's vehicle cheat deletes its last vehicle on the next spawn: make it forget that one
        g.keep_cheat_vehicle();
    }
    g.spawn_vehicle_cheat(model)?;
    g.await_cheat_vehicle_seat(model, sit)?;
    super::say(g, "Vehicle spawning…");
    if on(ENGINE) || on(INVINCIBLE) || on(CLEAN) {
        set_up_when_here(g, model);
    }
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
        if !crate::request_shvi_cmd(b"player.neverwanted on
") {
            viper::log!("spawn calm: SHVI never wanted request failed; using the engine only");
        }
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
        if !crate::request_shvi_cmd(b"player.neverwanted off
") {
            viper::log!("spawn calm: SHVI never wanted off request failed; using the engine only");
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
fn set_up_when_here(g: &Game<'_>, model: Model) {
    let sit = on(SIT);
    let mut waited = 0u64;
    g.every(TICK_MS, move |g| {
        waited += TICK_MS;
        if waited > FIND_MS {
            viper::log!("spawn settings: the new vehicle wasn't found to set up");
            return Ok(Flow::Stop);
        }
        let me = g.player()?;
        let found = if sit {
            me.vehicle()?.filter(|v| v.model().is_ok_and(|m| m == model))
        } else {
            let here = me.position()?;
            g.vehicles()
                .into_iter()
                .filter(|v| v.model().is_ok_and(|m| m == model))
                .filter_map(|v| v.position().ok().map(|p| (p.distance(here), v)))
                .filter(|(d, _)| *d <= FIND_RADIUS)
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .map(|(_, v)| v)
        };
        let Some(v) = found else { return Ok(Flow::Continue) };
        if on(CLEAN) {
            let _ = v.repair();
            let _ = v.set_dirt(0.0);
        }
        if on(INVINCIBLE) {
            let _ = v.set_invincible(true);
            // no dents either; SHVI's calls reach the vehicle you're in, so only when sitting in it
            if sit {
                crate::invincible_looks(g, true);
            }
        }
        if on(ENGINE) {
            let _ = v.set_engine_on(true, true, false);
        }
        Ok(Flow::Stop)
    });
}
