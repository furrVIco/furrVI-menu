//! Remembers the World settings: the time of day last set (with freeze, speed and real-world sync)
//! and the weather last picked. They go to the mod's store (`mods\<package>\store`), and once the
//! game is loaded after the next injection they are put back.
//!
//! Until the player picks a time or a weather in the menu, a session starts at 3 PM with clouds
//! (FurrVI's default look, 2026-11-29). Picking "Natural" weather is remembered too.

use viper::Game;

use crate::clock;
use crate::logic::{hhmm, TIME_SPEEDS};

const TIME: &str = "world.time";
const FROZEN: &str = "world.frozen";
const SPEED: &str = "world.speed";
const SYNC: &str = "world.sync";
/// The weather hash, or 0 for natural weather.
const WEATHER: &str = "world.weather";
/// How long after the game loads to wait before applying: the game sets its own clock and weather
/// while the world streams in.
const DELAY_MS: u64 = 4_000;
/// The time of day a session starts at while none was saved: 15:00.
pub const DEFAULT_TIME: u32 = 15 * 3600;
/// The weather a session starts with while none was saved: "Clouds".
pub const DEFAULT_WEATHER: u32 = 0x30FD_AF5C;

fn save(g: &Game<'_>) {
    if let Err(e) = g.store().save() {
        viper::log!("world: can't save settings: {e}");
    }
}

/// Saves the clock as it is now, with the clock settings.
pub fn save_clock(g: &Game<'_>, st: &clock::Shared) {
    let s = st.borrow();
    let store = g.store();
    let _ = store.set(TIME, g.clock_seconds());
    let _ = store.set(FROZEN, s.frozen);
    let _ = store.set(SPEED, s.speed);
    let _ = store.set(SYNC, s.sync);
    drop(s);
    save(g);
}

/// Saves the weather (`None` = natural).
pub fn save_weather(g: &Game<'_>, weather: Option<u32>) {
    let _ = g.store().set(WEATHER, weather.unwrap_or(0));
    save(g);
}

/// Puts the saved world settings back, a moment after the game has loaded.
pub fn restore(g: &Game<'_>, st: &clock::Shared) {
    let st = st.clone();
    g.after(DELAY_MS, move |g| {
        let store = g.store();
        // nothing saved: the default weather; 0 saved: natural weather, as the player chose
        let weather = match store.get_i64(WEATHER) {
            Some(w) => Some(w as u32).filter(|&w| w != 0),
            None => Some(DEFAULT_WEATHER),
        };
        if let Some(w) = weather {
            match g.set_weather(w) {
                Ok(()) => viper::log!("world: weather {w:#010x} set"),
                Err(e) => viper::log!("world: weather {w:#010x} not set: {e}"),
            }
        }
        let t = store.get_i64(TIME).map_or(DEFAULT_TIME, |t| t.rem_euclid(86_400) as u32);
        {
            let mut s = st.borrow_mut();
            s.frozen = store.get_bool(FROZEN).unwrap_or(false);
            s.sync = store.get_bool(SYNC).unwrap_or(false) && g.local_time().is_some();
            s.speed = store.get_i64(SPEED).map(|v| v as usize).filter(|&v| v < TIME_SPEEDS.len()).unwrap_or(s.speed);
        }
        if !st.borrow().sync {
            g.set_clock_seconds(t);
        }
        clock::update(g, &st);
        let s = st.borrow();
        viper::log!(
            "world: time {} set (frozen {}, speed {}, sync {})",
            hhmm(g.clock_seconds()),
            s.frozen,
            TIME_SPEEDS[s.speed].0,
            s.sync
        );
        Ok(())
    });
}
