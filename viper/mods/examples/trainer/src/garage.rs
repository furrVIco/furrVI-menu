//! Vehicle > Save this vehicle / Saved vehicles (2026-12-06): saves the car you're in and spawns it
//! again later, the same car.
//!
//! What a save holds is everything the game lets the menu read and set again on a vehicle: the model,
//! every installed customisation item (body kit, rims, tyres, brakes, spoilers, liveries and the other
//! item slots, named or not), the body paint (the colour the game picked from the model's palettes, as
//! stored: linear), the dirt level and bulletproof tyres. The number plate text, window tint and part state flags have no command the menu
//! knows to set, so they are not saved; the model's own defaults come back for those.
//!
//! Saves go to the mod's store (`mods\<package>\store`, key `garage.<id>`), so they last between
//! sessions. Spawning one uses the Spawn settings (sit in it, delete the previous vehicle ...); once the
//! car has been in the world [`custom::SETTLE_MS`] it fits the saved items (taking off the ones the save
//! doesn't have), sets the dirt and tyres, then the saved paint variation and paint (through the game's
//! appearance update, see [`custom`]); 1.5 s later it checks, fits what is still missing, paints once
//! more if the colour was written back, and logs the result (`garage:` lines in viper.log).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use viper::{Flow, Game, Model, Result, Vehicle};

use crate::custom;

const PREFIX: &str = "garage.";
const NEXT_ID: &str = "garage_next";
/// How long to look for the spawned car.
const FIND_MS: u64 = 20_000;
const FIND_RADIUS: f32 = 15.0;
const TICK_MS: u64 = 250;
/// Between fitting the items and checking them.
const CHECK_MS: u64 = 1_500;
/// Until then the car you were in (deleted by the spawn a few frames later) isn't taken for the new one.
const OLD_CAR_MS: u64 = 2_000;


/// One saved vehicle.
#[derive(Clone, Debug, PartialEq)]
pub struct Saved {
    pub id: u32,
    pub name: String,
    pub model: u64,
    /// The body paint as the game stores it (linear r, g, b), `None` when it couldn't be read.
    pub paint: Option<[u8; 3]>,
    /// The paint variation (the model's colour scheme index), `None` when unknown.
    pub variation: Option<u8>,
    /// The installed customisation items.
    pub items: Vec<u32>,
    pub dirt: f32,
    pub bulletproof: bool,
}

impl Saved {
    /// `3|name|model|r,g,b|dirt|bulletproof|item.item...|variation` (`-` for no paint, items or
    /// variation). `2` has no variation; saves made with `1` held the tint slot (not the paint): they
    /// load without paint.
    pub fn encode(&self) -> String {
        let paint = self.paint.map_or_else(|| String::from("-"), |[r, g, b]| format!("{r},{g},{b}"));
        let items = if self.items.is_empty() {
            String::from("-")
        } else {
            self.items.iter().map(|h| format!("{h:08x}")).collect::<Vec<_>>().join(".")
        };
        let variation = self.variation.map_or_else(|| String::from("-"), |v| format!("{v}"));
        format!("3|{}|{:x}|{paint}|{:.2}|{}|{items}|{variation}", clean_name(&self.name), self.model, self.dirt, self.bulletproof as u8)
    }

    pub fn decode(id: u32, text: &str) -> Option<Self> {
        let f: Vec<&str> = text.trim().split('|').collect();
        let ok = match f[0] {
            "1" | "2" => f.len() == 7,
            "3" => f.len() == 8,
            _ => false,
        };
        if !ok {
            return None;
        }
        let model = u64::from_str_radix(f[2], 16).ok()?;
        let paint = if f[3] == "-" || f[0] == "1" {
            None
        } else {
            let c: Vec<u8> = f[3].split(',').filter_map(|x| x.parse().ok()).collect();
            if c.len() != 3 {
                return None;
            }
            Some([c[0], c[1], c[2]])
        };
        let items = if f[6] == "-" { Vec::new() } else { f[6].split('.').filter_map(|x| u32::from_str_radix(x, 16).ok()).collect() };
        Some(Self {
            id,
            name: String::from(f[1]),
            model,
            paint,
            variation: f.get(7).and_then(|x| x.parse().ok()),
            items,
            dirt: f[4].parse().unwrap_or(0.0),
            bulletproof: f[5] == "1",
        })
    }

    /// What the saved-vehicle row says about it.
    pub fn summary(&self) -> String {
        let paint = self.paint.map_or_else(|| String::from("model's own paint"), |p| format!("paint {}", custom::hex(custom::to_srgb(p))));
        format!("{} parts, {paint}{}", self.items.len(), if self.bulletproof { ", bulletproof tyres" } else { "" })
    }
}

/// A name the store line can hold (no `|`, no line breaks), at most 40 characters.
fn clean_name(name: &str) -> String {
    let s: String = name.chars().map(|c| if c == '|' || c.is_control() { ' ' } else { c }).take(40).collect();
    String::from(s.trim())
}

/// The saved vehicles, oldest first.
pub fn list(g: &Game<'_>) -> Vec<Saved> {
    let mut out: Vec<Saved> = g
        .store()
        .with_prefix(PREFIX)
        .into_iter()
        .filter_map(|(k, v)| {
            let id = k.parse().ok()?;
            let s = Saved::decode(id, &v);
            if s.is_none() {
                viper::log!("garage: saved vehicle {k} can't be read: {v}");
            }
            s
        })
        .collect();
    out.sort_by_key(|s| s.id);
    out
}

/// Reads the vehicle as a save (not stored).
pub fn capture(v: &Vehicle<'_>, name: &str) -> Result<Saved> {
    let model = v.model()?.hash();
    let items: Vec<u32> = v.custom_items()?.into_iter().filter(|c| c.installed).map(|c| c.hash).collect();
    Ok(Saved {
        id: 0,
        name: clean_name(name),
        model,
        paint: custom::raw_paint(v),
        variation: v.paint_variation().ok().map(|x| x.0),
        items,
        dirt: v.dirt().unwrap_or(0.0),
        bulletproof: v.tyres_can_burst().map(|c| !c).unwrap_or(false),
    })
}

/// Saves the vehicle under `name`; returns the save.
pub fn save(g: &Game<'_>, v: &Vehicle<'_>, name: &str) -> Result<Saved> {
    let mut s = capture(v, name)?;
    let store = g.store();
    let used = list(g).iter().map(|x| x.id).max().unwrap_or(0);
    let id = store.get_i64(NEXT_ID).map_or(1, |n| n.max(1) as u32).max(used + 1);
    s.id = id;
    store.set(&format!("{PREFIX}{id}"), s.encode())?;
    store.set(NEXT_ID, id + 1)?;
    if let Err(e) = store.save() {
        viper::log!("garage: not written to disk yet: {e}");
    }
    viper::log!(
        "garage: saved #{id} \"{}\": model {:#x}, paint {:?}, variation {:?}, {} items [{}], dirt {:.1}, bulletproof {}",
        s.name,
        s.model,
        s.paint,
        s.variation,
        s.items.len(),
        s.items.iter().map(|h| format!("{h:08x}")).collect::<Vec<_>>().join(" "),
        s.dirt,
        s.bulletproof
    );
    Ok(s)
}

/// Deletes a save; returns whether it was there.
pub fn delete(g: &Game<'_>, id: u32) -> bool {
    let store = g.store();
    let had = store.remove(&format!("{PREFIX}{id}"));
    if let Err(e) = store.save() {
        viper::log!("garage: not written to disk yet: {e}");
    }
    viper::log!("garage: deleted #{id} ({})", if had { "was there" } else { "wasn't there" });
    had
}

/// Fits the saved items: adds the missing ones, then takes off the installed ones the save doesn't have.
/// Returns `(added, removed, not allowed on this car)`.
fn fit_items(v: &Vehicle<'_>, want: &[u32]) -> (u32, u32, u32) {
    let (mut added, mut removed, mut missing) = (0u32, 0u32, 0u32);
    let items = v.custom_items().unwrap_or_default();
    for &h in want {
        match items.iter().find(|c| c.hash == h) {
            Some(c) if !c.installed => {
                if v.add_custom_item(h).is_ok() {
                    added += 1;
                }
            }
            Some(_) => {}
            None => missing += 1,
        }
    }
    for c in v.custom_items().unwrap_or_default().iter().filter(|c| c.installed && !want.contains(&c.hash)) {
        if v.remove_custom_item(c.hash).is_ok() {
            removed += 1;
        }
    }
    (added, removed, missing)
}

/// Sets the saved paint variation, then the saved paint, through the game's appearance update.
fn paint_as_saved(v: &Vehicle<'_>, saved: &Saved) {
    if let Some(i) = saved.variation {
        if let Err(e) = v.set_paint_variation(i) {
            viper::log!("garage: #{}: variation {i} not set: {e}", saved.id);
        }
    }
    if let Some([r, g, b]) = saved.paint {
        if let Err(e) = v.set_paint(r, g, b) {
            viper::log!("garage: #{}: paint not set: {e}", saved.id);
        }
    }
}

/// Spawns a saved vehicle (Spawn settings apply; `replace` deletes the car you're in whatever they say) and
/// makes it the saved car once it has settled: items, dirt, tyres, paint.
pub fn spawn(g: &Game<'_>, st: &custom::Shared, saved: Saved, replace: bool) -> Result<()> {
    let model = Model::from_hash(saved.model);
    // the car you're in now: the spawn deletes it a few frames later, so it isn't the new car until it's gone
    let old = match g.player() {
        Ok(me) => me.vehicle().ok().flatten().map_or(0, |v| v.address()),
        Err(_) => 0,
    };
    crate::spawnset::spawn_with(g, model, replace.then_some(true))?;
    viper::log!("garage: spawning #{} \"{}\" (model {:#x})", saved.id, saved.name, saved.model);
    let _ = st;
    let (mut waited, mut found_at, mut addr, mut stage) = (0u64, 0u64, 0usize, 0u8);
    g.every(TICK_MS, move |g| {
        waited += TICK_MS;
        if waited > FIND_MS && found_at == 0 {
            viper::log!("garage: #{}: the spawned car wasn't found", saved.id);
            return Ok(Flow::Stop);
        }
        let me = g.player()?;
        let wanted = saved.paint;
        // the old car (same address, not yet painted) isn't the new one until it's gone or the new paint shows
        let fresh = |v: &Vehicle<'_>| v.address() != old || (wanted.is_some() && custom::raw_paint(v) == wanted) || waited >= OLD_CAR_MS;
        let v = if addr != 0 {
            g.vehicles().into_iter().find(|v| v.address() == addr && v.model().is_ok_and(|m| m == model))
        } else {
            let mine = me.vehicle()?.filter(|v| v.model().is_ok_and(|m| m == model) && fresh(v));
            mine.or_else(|| {
                let here = me.position().ok()?;
                g.vehicles()
                    .into_iter()
                    .filter(|v| v.model().is_ok_and(|m| m == model) && fresh(v))
                    .filter_map(|v| v.position().ok().map(|p| (p.distance(here), v)))
                    .filter(|(d, _)| *d <= FIND_RADIUS)
                    .min_by(|a, b| a.0.total_cmp(&b.0))
                    .map(|(_, v)| v)
            })
        };
        let Some(v) = v else {
            if addr != 0 {
                viper::log!("garage: #{}: the car went away before it was finished", saved.id);
                return Ok(Flow::Stop);
            }
            return Ok(Flow::Continue);
        };
        let paint = custom::raw_paint(&v);
        if found_at == 0 {
            found_at = waited;
            addr = v.address();
            viper::log!(
                "garage: #{}: car {addr:#x} found after {waited} ms (old car {old:#x}); paint {paint:?} (wanted {:?}); finishing it in {} s",
                saved.id,
                saved.paint,
                custom::SETTLE_MS / 1000
            );
        }
        let since = waited - found_at;
        if stage == 0 && since >= custom::SETTLE_MS {
            stage = 1;
            let (added, removed, missing) = fit_items(&v, &saved.items);
            viper::log!("garage: #{}: items: {added} fitted, {removed} taken off, {missing} not allowed on this car", saved.id);
            let _ = v.set_dirt(saved.dirt);
            let _ = v.set_tyres_can_burst(!saved.bulletproof);
            paint_as_saved(&v, &saved);
        } else if stage == 1 && since >= custom::SETTLE_MS + CHECK_MS {
            let installed: Vec<u32> = v.custom_items().unwrap_or_default().into_iter().filter(|c| c.installed).map(|c| c.hash).collect();
            let off = saved.items.iter().filter(|h| !installed.contains(h)).count();
            let extra = installed.iter().filter(|h| !saved.items.contains(h)).count();
            if off > 0 || extra > 0 {
                let (added, removed, _) = fit_items(&v, &saved.items);
                viper::log!("garage: #{}: check: {off} missing, {extra} extra; fitted {added} more, took off {removed}", saved.id);
            }
            let mut paint = paint;
            if saved.paint.is_some() && paint != saved.paint {
                // fitting items can write the colour back: once more
                paint_as_saved(&v, &saved);
                paint = custom::raw_paint(&v);
            }
            viper::log!(
                "garage: #{} \"{}\" ready: {} of {} items on, paint {:?} (wanted {:?}), variation {:?} (saved {:?})",
                saved.id,
                saved.name,
                saved.items.len() - off,
                saved.items.len(),
                paint,
                saved.paint,
                v.paint_variation().ok().map(|x| x.0),
                saved.variation
            );
            custom::check_later(g, v.address(), saved.paint);
            let painted = saved.paint.is_none() || paint == saved.paint;
            crate::say(g, &format!("{} is ready{}", saved.name, if painted { "" } else { " (paint not as saved)" }));
            return Ok(Flow::Stop);
        }
        Ok(Flow::Continue)
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let s = Saved {
            id: 3,
            name: String::from("Grotti | Itali"),
            model: 0x1e24_e10b_aa8f_013a,
            paint: Some([12, 200, 3]),
            variation: Some(7),
            items: alloc::vec![0x0000_00ff, 0xdead_beef],
            dirt: 4.5,
            bulletproof: true,
        };
        let d = Saved::decode(3, &s.encode()).unwrap();
        assert_eq!(d.name, "Grotti   Itali");
        assert_eq!((d.model, d.paint, d.variation, d.items.clone(), d.bulletproof), (s.model, s.paint, Some(7), s.items.clone(), true));
        let none = Saved { paint: None, items: Vec::new(), ..s };
        assert_eq!(Saved::decode(3, &none.encode()).unwrap().items, Vec::<u32>::new());
    }
}
