//! Vehicle > Saved vehicles / Cars (2026-12-06, v4 2026-12-19): saves the car you're in and spawns
//! it again later, the exact same car.
//!
//! What a save holds:
//! - model (stock or add-on)
//! - EVERY fitted customisation item with its slot hash (`Vehicle::installed_items` + slot queries for
//!   livery & all paint slots): liveries, primary/secondary/third/alt paint items, body kits, rims,
//!   tyres, brakes, spoilers, bumpers, police/spec parts — regardless of whether `custom_items()`'s
//!   `usable == 1` filter exposes them
//! - body paint (linear RGB) and paint variation index
//! - vehicle shader tint (RGB)
//! - dirt level, bulletproof tyres, invincibility
//! - stance (front/rear ride height, camber, track width)
//! - Customise session extras (mud, wet, engine power, top speed, headlights, strong body, no visible
//!   damage, unbreakable lights, full beam, interior light, hazards)
//!
//! Saves go to the mod's store (`mods\<package>\store`, key `garage.<id>`), so they last between
//! sessions. Spawning one uses Spawn settings (sit in it, delete previous vehicle ...); once the new
//! car settles it applies variation first, then fits every saved `(slot, item)` (removing conflicting
//! slot items first without toggling already-fitted ones off), paint, tint, dirt, tyres, invincibility,
//! stance and extras, then verifies and retries across two follow-up passes (`garage:` lines in
//! `viper.log`).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use viper::{Flow, Game, Model, Result, Vehicle};

use crate::{custom, stance};

const PREFIX: &str = "garage.";
const NEXT_ID: &str = "garage_next";
/// `joaat("livery")` — verified on retail 1.0.2.1 (`805d8f10`).
pub const LIVERY_SLOT: u32 = 0x805D_8F10;
/// How long to wait for an add-on model to load before spawning.
const MODEL_LOAD_MS: u64 = 5_000;
/// How long to look for the spawned car.
const FIND_MS: u64 = 20_000;
const FIND_RADIUS: f32 = 20.0;
const TICK_MS: u64 = 250;
/// Between fitting the items and verifying / retrying them.
const CHECK_MS: u64 = 1_500;

/// One fitted customisation item with its slot name hash (`0` when unnamed / legacy save).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SavedItem {
    pub slot: u32,
    pub hash: u32,
}

/// Customise-session extras that the game cannot always be queried for directly.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SavedExtras {
    pub mud: u8,
    pub wet: u8,
    pub power: u8,
    pub speed: u8,
    pub lights: u8,
    pub strong: bool,
    pub no_damage: bool,
    pub tough_lights: bool,
    pub full_beam: bool,
    pub interior: bool,
    pub hazards: bool,
}

impl SavedExtras {
    pub fn from_set(s: &custom::Set) -> Self {
        Self {
            mud: s.mud as u8,
            wet: s.wet as u8,
            power: s.power as u8,
            speed: s.speed as u8,
            lights: s.lights as u8,
            strong: s.strong,
            no_damage: s.no_damage,
            tough_lights: s.tough_lights,
            full_beam: s.full_beam,
            interior: s.interior,
            hazards: s.hazards,
        }
    }

    pub fn to_set(&self) -> custom::Set {
        custom::Set {
            mud: self.mud as usize,
            wet: self.wet as usize,
            power: self.power as usize,
            speed: self.speed as usize,
            lights: self.lights as usize,
            strong: self.strong,
            no_damage: self.no_damage,
            tough_lights: self.tough_lights,
            full_beam: self.full_beam,
            interior: self.interior,
            hazards: self.hazards,
            ..custom::Set::default()
        }
    }

    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    fn encode(&self) -> String {
        if self.is_empty() {
            return String::from("-");
        }
        let flags: u8 = (self.strong as u8)
            | ((self.no_damage as u8) << 1)
            | ((self.tough_lights as u8) << 2)
            | ((self.full_beam as u8) << 3)
            | ((self.interior as u8) << 4)
            | ((self.hazards as u8) << 5);
        format!("{},{},{},{},{},{flags:x}", self.mud, self.wet, self.power, self.speed, self.lights)
    }

    fn decode(text: &str) -> Self {
        if text == "-" || text.is_empty() {
            return Self::default();
        }
        let p: Vec<&str> = text.split(',').collect();
        if p.len() != 6 {
            return Self::default();
        }
        let flags = u8::from_str_radix(p[5], 16).unwrap_or(0);
        Self {
            mud: p[0].parse().unwrap_or(0),
            wet: p[1].parse().unwrap_or(0),
            power: p[2].parse().unwrap_or(0),
            speed: p[3].parse().unwrap_or(0),
            lights: p[4].parse().unwrap_or(0),
            strong: (flags & 1) != 0,
            no_damage: (flags & 2) != 0,
            tough_lights: (flags & 4) != 0,
            full_beam: (flags & 8) != 0,
            interior: (flags & 16) != 0,
            hazards: (flags & 32) != 0,
        }
    }
}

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
    /// The vehicle's shader tint colour (r, g, b), `None` when unknown.
    pub tint: Option<[u8; 3]>,
    /// Every fitted customisation item (`(slot, hash)`).
    pub items: Vec<SavedItem>,
    /// `true` for v4 saves (complete applied-item snapshot); `false` for legacy v1/v2/v3 saves
    /// that only captured `usable == 1` items.
    pub full_items: bool,
    pub dirt: f32,
    pub bulletproof: bool,
    pub invincible: bool,
    /// Non-zero stance `[front_h, front_c, front_w, rear_h, rear_c, rear_w]`.
    pub stance: Option<[i32; 6]>,
    pub extras: SavedExtras,
}

fn encode_rgb(c: Option<[u8; 3]>) -> String {
    c.map_or_else(|| String::from("-"), |[r, g, b]| format!("{r},{g},{b}"))
}

fn decode_rgb(text: &str) -> Option<Option<[u8; 3]>> {
    if text == "-" {
        return Some(None);
    }
    let c: Vec<u8> = text.split(',').filter_map(|x| x.parse().ok()).collect();
    if c.len() != 3 {
        return None;
    }
    Some(Some([c[0], c[1], c[2]]))
}

fn encode_stance(st: Option<[i32; 6]>) -> String {
    match st {
        Some(v) if v != [0; 6] => format!("{},{},{},{},{},{}", v[0], v[1], v[2], v[3], v[4], v[5]),
        _ => String::from("-"),
    }
}

fn decode_stance(text: &str) -> Option<[i32; 6]> {
    if text == "-" || text.is_empty() {
        return None;
    }
    let p: Vec<i32> = text.split(',').filter_map(|x| x.parse().ok()).collect();
    if p.len() != 6 {
        return None;
    }
    let arr = [p[0], p[1], p[2], p[3], p[4], p[5]];
    (arr != [0; 6]).then_some(arr)
}

impl Saved {
    /// `4|name|model|paint|dirt|bulletproof|slot:item.slot:item...|variation|tint|invincible|stance|extras`
    /// (`-` for empty/unset fields). Older formats `1`, `2`, `3` still decode cleanly.
    pub fn encode(&self) -> String {
        let paint = encode_rgb(self.paint);
        let items = if self.items.is_empty() {
            String::from("-")
        } else {
            self.items
                .iter()
                .map(|it| format!("{:08x}:{:08x}", it.slot, it.hash))
                .collect::<Vec<_>>()
                .join(".")
        };
        let variation = self.variation.map_or_else(|| String::from("-"), |v| format!("{v}"));
        let tint = encode_rgb(self.tint);
        let stance = encode_stance(self.stance);
        let extras = self.extras.encode();
        format!(
            "4|{}|{:x}|{paint}|{:.2}|{}|{items}|{variation}|{tint}|{}|{stance}|{extras}",
            clean_name(&self.name),
            self.model,
            self.dirt,
            self.bulletproof as u8,
            self.invincible as u8
        )
    }

    pub fn decode(id: u32, text: &str) -> Option<Self> {
        let f: Vec<&str> = text.trim().split('|').collect();
        let ver = *f.first()?;
        let ok = match ver {
            "1" | "2" => f.len() == 7,
            "3" => f.len() == 8,
            "4" => f.len() == 12,
            _ => false,
        };
        if !ok {
            return None;
        }
        let model = u64::from_str_radix(f[2], 16).ok()?;
        let paint = if ver == "1" { None } else { decode_rgb(f[3])? };
        let items = if f[6] == "-" {
            Vec::new()
        } else {
            f[6].split('.')
                .filter_map(|tok| {
                    if let Some((s, h)) = tok.split_once(':') {
                        Some(SavedItem {
                            slot: u32::from_str_radix(s, 16).ok()?,
                            hash: u32::from_str_radix(h, 16).ok()?,
                        })
                    } else {
                        Some(SavedItem { slot: 0, hash: u32::from_str_radix(tok, 16).ok()? })
                    }
                })
                .collect()
        };
        let tint = if ver == "4" { decode_rgb(f[8])? } else { None };
        let invincible = ver == "4" && f[9] == "1";
        let stance = if ver == "4" { decode_stance(f[10]) } else { None };
        let extras = if ver == "4" { SavedExtras::decode(f[11]) } else { SavedExtras::default() };
        Some(Self {
            id,
            name: String::from(f[1]),
            model,
            paint,
            variation: f.get(7).and_then(|x| x.parse().ok()),
            tint,
            items,
            full_items: ver == "4",
            dirt: f[4].parse().unwrap_or(0.0),
            bulletproof: f[5] == "1",
            invincible,
            stance,
            extras,
        })
    }

    pub fn livery_item(&self) -> Option<u32> {
        self.items.iter().find(|it| it.slot == LIVERY_SLOT).map(|it| it.hash)
    }

    pub fn primary_paint_item(&self) -> Option<u32> {
        self.items.iter().find(|it| it.slot == viper::paint::PAINT_SLOT_PRIMARY).map(|it| it.hash)
    }

    /// What the saved-vehicle row says about it.
    pub fn summary(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        parts.push(format!("{} parts", self.items.len()));
        if self.livery_item().is_some() {
            parts.push(String::from("livery"));
        }
        parts.push(self.paint.map_or_else(
            || String::from("model's own paint"),
            |p| format!("paint {}", custom::hex(custom::to_srgb(p))),
        ));
        if self.stance.is_some() {
            parts.push(String::from("stance"));
        }
        if self.bulletproof {
            parts.push(String::from("bulletproof tyres"));
        }
        if self.invincible {
            parts.push(String::from("invincible"));
        }
        parts.join(", ")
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

/// Collects every fitted `(slot, hash)` on `v`, merging the full appearance applied list with
/// direct `item_in_slot` checks for livery and paint slots plus any `custom_items()` fallback.
fn read_all_items(v: &Vehicle<'_>) -> Vec<SavedItem> {
    let mut items: Vec<SavedItem> = v
        .installed_items()
        .unwrap_or_default()
        .into_iter()
        .filter(|it| it.hash != 0)
        .map(|it| SavedItem { slot: it.slot, hash: it.hash })
        .collect();

    // Always cross-check livery and all paint slots via GET_VEHICLE_ITEM_IN_SLOT so they are
    // guaranteed to have their exact slot hash even if SlotDef was null.
    let mut critical = Vec::with_capacity(1 + viper::paint::PAINT_SLOTS.len());
    critical.push(LIVERY_SLOT);
    critical.extend_from_slice(&viper::paint::PAINT_SLOTS);
    for slot in critical {
        if let Ok(Some(h)) = v.item_in_slot(slot) {
            if h == 0 || h == u32::MAX {
                continue;
            }
            if let Some(existing) = items.iter_mut().find(|it| it.hash == h) {
                if existing.slot == 0 {
                    existing.slot = slot;
                }
            } else {
                items.push(SavedItem { slot, hash: h });
            }
        }
    }

    // Defensive merge of any `custom_items()` marked installed.
    for c in v.custom_items().unwrap_or_default().into_iter().filter(|c| c.installed && c.hash != 0) {
        if !items.iter().any(|it| it.hash == c.hash) {
            items.push(SavedItem { slot: c.slot, hash: c.hash });
        }
    }
    items
}

/// Reads the vehicle as a save (not stored).
pub fn capture(v: &Vehicle<'_>, name: &str, stance_vals: [i32; 6], extras: SavedExtras) -> Result<Saved> {
    let model = v.model()?.hash();
    let items = read_all_items(v);
    Ok(Saved {
        id: 0,
        name: clean_name(name),
        model,
        paint: custom::raw_paint(v),
        variation: v.paint_variation().ok().map(|x| x.0),
        tint: v.tint().ok().map(|(r, g, b)| [r, g, b]),
        items,
        full_items: true,
        dirt: v.dirt().unwrap_or(0.0),
        bulletproof: v.tyres_can_burst().map(|c| !c).unwrap_or(false),
        invincible: v.is_invincible().unwrap_or(false),
        stance: (stance_vals != [0; 6]).then_some(stance_vals),
        extras,
    })
}

/// Saves the vehicle under `name`; returns the save.
pub fn save(
    g: &Game<'_>,
    v: &Vehicle<'_>,
    name: &str,
    stance_st: &stance::Shared,
    set: Option<&custom::Set>,
) -> Result<Saved> {
    let stance_vals = stance::current_for(stance_st, v.address());
    let extras = set.map(SavedExtras::from_set).unwrap_or_default();
    let mut s = capture(v, name, stance_vals, extras)?;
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
        "garage: saved #{id} \"{}\": model {:#x}, paint {:?}, variation {:?}, tint {:?}, livery {:?}, primary_paint {:?}, {} items [{}], dirt {:.1}, bulletproof {}, invincible {}, stance {:?}",
        s.name,
        s.model,
        s.paint,
        s.variation,
        s.tint,
        s.livery_item().map(|h| format!("{h:08x}")),
        s.primary_paint_item().map(|h| format!("{h:08x}")),
        s.items.len(),
        s.items.iter().map(|it| format!("{:08x}={:08x}", it.slot, it.hash)).collect::<Vec<_>>().join(" "),
        s.dirt,
        s.bulletproof,
        s.invincible,
        s.stance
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

/// Fits the saved `(slot, hash)` items directly onto `v`, without filtering through `v.custom_items()`.
///
/// Important: GTA VI's `ADD_VEHICLE_CUSTOM_ITEM` (`0xF8D9720AB9633C40`) can toggle an item OFF if
/// called when that item is already fitted. We therefore always check what is currently installed
/// before calling `add_custom_item`, and remove any conflicting item in the same slot first.
fn fit_items(v: &Vehicle<'_>, want: &[SavedItem], full_items: bool) -> (u32, u32) {
    let (mut added, mut removed) = (0u32, 0u32);
    let installed = read_all_items(v);

    for &SavedItem { slot, hash } in want {
        if hash == 0 {
            continue;
        }
        let cur = if slot != 0 {
            v.item_in_slot(slot)
                .ok()
                .flatten()
                .filter(|&h| h != 0 && h != u32::MAX)
                .or_else(|| installed.iter().find(|it| it.slot == slot).map(|it| it.hash))
        } else {
            installed.iter().find(|it| it.hash == hash).map(|it| it.hash)
        };
        if cur == Some(hash) || (slot == 0 && installed.iter().any(|it| it.hash == hash)) {
            continue;
        }
        if let Some(old) = cur {
            if old != 0 && old != hash && v.remove_custom_item(old).is_ok() {
                removed += 1;
            }
        }
        if v.add_custom_item(hash).is_ok() {
            added += 1;
        }
    }

    if full_items {
        // Remove extra items that came on the freshly spawned vehicle (e.g. random livery/spoiler)
        // that were NOT on the saved vehicle and whose slot wasn't already replaced above.
        for it in &installed {
            if it.hash == 0 {
                continue;
            }
            let wanted_hash = want.iter().any(|w| w.hash == it.hash);
            let replaced_slot = it.slot != 0 && want.iter().any(|w| w.slot == it.slot);
            if !wanted_hash && !replaced_slot && v.remove_custom_item(it.hash).is_ok() {
                removed += 1;
            }
        }
    } else {
        // Legacy v1/v2/v3 save: only prune extra `custom_items()` so we don't strip unrecorded paint/livery.
        for c in v.custom_items().unwrap_or_default().iter().filter(|c| c.installed && !want.iter().any(|w| w.hash == c.hash)) {
            if v.remove_custom_item(c.hash).is_ok() {
                removed += 1;
            }
        }
    }

    (added, removed)
}

/// Counts how many saved items are missing from `v`, and how many extra items remain (for v4 saves).
fn diff_items(v: &Vehicle<'_>, want: &[SavedItem], full_items: bool) -> (usize, usize) {
    let installed = read_all_items(v);
    let missing = want
        .iter()
        .filter(|w| {
            if w.hash == 0 {
                return false;
            }
            if w.slot != 0 {
                if v.item_in_slot(w.slot).ok().flatten() == Some(w.hash) {
                    return false;
                }
            }
            !installed.iter().any(|it| it.hash == w.hash)
        })
        .count();
    let extra = if full_items {
        installed
            .iter()
            .filter(|it| it.hash != 0 && !want.iter().any(|w| w.hash == it.hash))
            .count()
    } else {
        0
    };
    (missing, extra)
}

/// Applies raw linear paint RGB and shader tint RGB (and falls back to catalogue paint item lookup
/// when a save has body paint RGB but no saved primary paint slot item).
fn apply_colours(g: &Game<'_>, v: &Vehicle<'_>, saved: &Saved, allow_catalogue: bool) {
    if allow_catalogue && saved.primary_paint_item().is_none() {
        if let Some(lin) = saved.paint {
            let srgb = custom::to_srgb(lin);
            let said = custom::repaint(g, v, "saved paint", srgb);
            viper::log!("garage: #{}: catalogue paint fallback {:?}: {said}", saved.id, srgb);
        }
    }
    if let Some([r, g_, b]) = saved.paint {
        if let Err(e) = v.set_paint(r, g_, b) {
            viper::log!("garage: #{}: paint not set: {e}", saved.id);
        }
    }
    if let Some([r, g_, b]) = saved.tint {
        if let Err(e) = v.set_tint(r, g_, b) {
            viper::log!("garage: #{}: tint not set: {e}", saved.id);
        }
    }
}

fn cars_of(g: &Game<'_>, model: Model) -> Vec<(usize, u32)> {
    g.vehicles()
        .iter()
        .filter(|v| v.model().is_ok_and(|m| m == model))
        .map(|v| (v.address(), v.slot()))
        .collect()
}

fn is_new(v: &Vehicle<'_>, before: &[(usize, u32)]) -> bool {
    !before.iter().any(|&(a, s)| a == v.address() && s == v.slot())
}

/// Spawns a saved vehicle (Spawn settings apply; `replace` deletes the car you're in whatever they say)
/// and restores it to match the save: variation, every fitted part/livery/paint item, paint RGB, tint,
/// dirt, bulletproof tyres, invincibility, stance and Customise extras.
pub fn spawn(
    g: &Game<'_>,
    st: &custom::Shared,
    stance_st: &stance::Shared,
    saved: Saved,
    replace: bool,
) -> Result<()> {
    let model = Model::from_hash(saved.model);
    let _ = st;
    let already_loaded = g.is_model_loaded(model).unwrap_or(true);
    let requested = !already_loaded && g.request_model(model).is_ok_and(|loaded| !loaded);
    let mut before = cars_of(g, model);
    let mut spawned = false;
    if already_loaded || !requested {
        crate::spawnset::spawn_with(g, model, replace.then_some(true))?;
        spawned = true;
    }
    viper::log!(
        "garage: spawning #{} \"{}\" (model {:#x}, {} items, livery {:?}, primary_paint {:?}, loaded={already_loaded})",
        saved.id,
        saved.name,
        saved.model,
        saved.items.len(),
        saved.livery_item().map(|h| format!("{h:08x}")),
        saved.primary_paint_item().map(|h| format!("{h:08x}")),
    );

    let stance_shared = stance_st.clone();
    let (mut waited, mut load_waited, mut found_at, mut addr, mut slot, mut stage) =
        (0u64, 0u64, 0u64, 0usize, 0u32, 0u8);
    let mut extras_applied = saved.extras.is_empty();

    g.every(TICK_MS, move |g| {
        if !spawned {
            load_waited += TICK_MS;
            if g.is_model_loaded(model).unwrap_or(true) || load_waited >= MODEL_LOAD_MS {
                before = cars_of(g, model);
                if let Err(e) = crate::spawnset::spawn_with(g, model, replace.then_some(true)) {
                    viper::log!("garage: #{}: spawn failed after model load: {e}", saved.id);
                    if requested {
                        g.release_model(model);
                    }
                    return Ok(Flow::Stop);
                }
                spawned = true;
            }
            return Ok(Flow::Continue);
        }

        waited += TICK_MS;
        if waited > FIND_MS && found_at == 0 {
            viper::log!("garage: #{}: the spawned car wasn't found", saved.id);
            if requested {
                g.release_model(model);
            }
            return Ok(Flow::Stop);
        }

        let me = g.player()?;
        let v = if addr != 0 {
            g.vehicle_at(addr).filter(|v| v.slot() == slot && v.model().is_ok_and(|m| m == model))
        } else {
            g.last_cheat_vehicle()
                .filter(|v| v.model().is_ok_and(|m| m == model) && is_new(v, &before))
                .or_else(|| me.vehicle().ok().flatten().filter(|v| v.model().is_ok_and(|m| m == model) && is_new(v, &before)))
                .or_else(|| {
                    let here = me.position().ok()?;
                    g.vehicles()
                        .into_iter()
                        .filter(|v| v.model().is_ok_and(|m| m == model) && is_new(v, &before))
                        .filter_map(|v| v.position().ok().map(|p| (p.distance(here), v)))
                        .filter(|(d, _)| *d <= FIND_RADIUS)
                        .min_by(|a, b| a.0.total_cmp(&b.0))
                        .map(|(_, v)| v)
                })
        };

        let Some(v) = v else {
            if addr != 0 {
                viper::log!("garage: #{}: the car went away before it was finished", saved.id);
                if requested {
                    g.release_model(model);
                }
                return Ok(Flow::Stop);
            }
            return Ok(Flow::Continue);
        };

        if found_at == 0 {
            found_at = waited;
            addr = v.address();
            slot = v.slot();
            viper::log!(
                "garage: #{}: car {addr:#x} (slot {slot}) found after {waited} ms; paint {:?} (wanted {:?}); finishing in {} s",
                saved.id,
                custom::raw_paint(&v),
                saved.paint,
                custom::SETTLE_MS / 1000
            );
        }

        let since = waited - found_at;
        let seated = me.vehicle().ok().flatten().is_some_and(|pv| pv.address() == addr);

        if stage == 0 && since >= custom::SETTLE_MS {
            stage = 1;
            // Variation resets colour scheme, so apply it BEFORE fitting paint/livery items.
            if let Some(i) = saved.variation {
                if v.paint_variation().ok().map(|x| x.0) != Some(i) {
                    if let Err(e) = v.set_paint_variation(i) {
                        viper::log!("garage: #{}: variation {i} not set: {e}", saved.id);
                    }
                }
            }
            let (added, removed) = fit_items(&v, &saved.items, saved.full_items);
            viper::log!(
                "garage: #{}: pass 1: fitted {added}, removed {removed} (target {} items, full={})",
                saved.id,
                saved.items.len(),
                saved.full_items
            );
            apply_colours(g, &v, &saved, true);
            let _ = v.set_dirt(saved.dirt);
            let _ = v.set_tyres_can_burst(!saved.bulletproof);
            if saved.invincible {
                let _ = v.set_invincible(true);
            }
            if let Some(vals) = saved.stance {
                stance::apply_to(g, &stance_shared, &v, vals);
            }
            if !extras_applied && seated {
                custom::apply_extras(g, &saved.extras.to_set());
                extras_applied = true;
            }
        } else if (stage == 1 && since >= custom::SETTLE_MS + CHECK_MS)
            || (stage == 2 && since >= custom::SETTLE_MS + 2 * CHECK_MS)
        {
            let pass = stage + 1;
            stage += 1;
            let (missing, extra) = diff_items(&v, &saved.items, saved.full_items);
            if missing > 0 || extra > 0 {
                let (added, removed) = fit_items(&v, &saved.items, saved.full_items);
                viper::log!(
                    "garage: #{}: pass {pass}: {missing} missing, {extra} extra -> fitted {added}, removed {removed}",
                    saved.id
                );
            }
            let mut paint = custom::raw_paint(&v);
            let paint_off = saved.paint.is_some() && paint != saved.paint;
            let tint_off = saved.tint.is_some() && v.tint().ok().map(|(r, g_, b)| [r, g_, b]) != saved.tint;
            if paint_off || tint_off {
                apply_colours(g, &v, &saved, pass == 2);
                paint = custom::raw_paint(&v);
            }
            if !extras_applied && seated {
                custom::apply_extras(g, &saved.extras.to_set());
                extras_applied = true;
            }
            if let Some(vals) = saved.stance {
                stance::apply_to(g, &stance_shared, &v, vals);
            }

            let done = stage >= 3 || (missing == 0 && extra == 0 && !paint_off && !tint_off);
            if done {
                let (final_missing, _) = diff_items(&v, &saved.items, saved.full_items);
                let live_livery = v.item_in_slot(LIVERY_SLOT).ok().flatten();
                let live_primary = v.item_in_slot(viper::paint::PAINT_SLOT_PRIMARY).ok().flatten();
                viper::log!(
                    "garage: #{} \"{}\" ready (pass {pass}): {} of {} items on, livery {:?} (wanted {:?}), primary_paint {:?} (wanted {:?}), paint {:?} (wanted {:?}), variation {:?} (saved {:?}), tint {:?} (saved {:?})",
                    saved.id,
                    saved.name,
                    saved.items.len().saturating_sub(final_missing),
                    saved.items.len(),
                    live_livery.map(|h| format!("{h:08x}")),
                    saved.livery_item().map(|h| format!("{h:08x}")),
                    live_primary.map(|h| format!("{h:08x}")),
                    saved.primary_paint_item().map(|h| format!("{h:08x}")),
                    paint,
                    saved.paint,
                    v.paint_variation().ok().map(|x| x.0),
                    saved.variation,
                    v.tint().ok().map(|(r, g_, b)| [r, g_, b]),
                    saved.tint
                );
                custom::check_later(g, v.address(), saved.paint);
                let painted = saved.paint.is_none() || paint == saved.paint || live_primary == saved.primary_paint_item();
                crate::say(g, &format!("{} is ready{}", saved.name, if painted { "" } else { " (paint differs)" }));
                if requested {
                    g.release_model(model);
                }
                return Ok(Flow::Stop);
            }
        }
        Ok(Flow::Continue)
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_v4() {
        let s = Saved {
            id: 3,
            name: String::from("Grotti | Itali"),
            model: 0x1e24_e10b_aa8f_013a,
            paint: Some([12, 200, 3]),
            variation: Some(7),
            tint: Some([25, 40, 55]),
            items: alloc::vec![
                SavedItem { slot: LIVERY_SLOT, hash: 0xfdf7_3121 },
                SavedItem { slot: viper::paint::PAINT_SLOT_PRIMARY, hash: 0x7607_d92b },
                SavedItem { slot: 0x0527_1c29, hash: 0xdead_beef },
            ],
            full_items: true,
            dirt: 4.5,
            bulletproof: true,
            invincible: true,
            stance: Some([-25, -40, 15, -20, -35, 20]),
            extras: SavedExtras {
                mud: 1,
                wet: 2,
                power: 3,
                speed: 2,
                lights: 2,
                strong: true,
                no_damage: true,
                tough_lights: false,
                full_beam: true,
                interior: false,
                hazards: true,
            },
        };
        let encoded = s.encode();
        assert!(encoded.starts_with("4|"));
        let d = Saved::decode(3, &encoded).unwrap();
        assert_eq!(d.name, "Grotti   Itali");
        assert_eq!(d.model, s.model);
        assert_eq!(d.paint, s.paint);
        assert_eq!(d.variation, Some(7));
        assert_eq!(d.tint, Some([25, 40, 55]));
        assert_eq!(d.items, s.items);
        assert!(d.full_items);
        assert_eq!(d.livery_item(), Some(0xfdf7_3121));
        assert_eq!(d.primary_paint_item(), Some(0x7607_d92b));
        assert!(d.bulletproof);
        assert!(d.invincible);
        assert_eq!(d.stance, Some([-25, -40, 15, -20, -35, 20]));
        assert_eq!(d.extras, s.extras);

        let none = Saved {
            paint: None,
            tint: None,
            items: Vec::new(),
            stance: None,
            extras: SavedExtras::default(),
            invincible: false,
            ..s
        };
        let d2 = Saved::decode(3, &none.encode()).unwrap();
        assert!(d2.items.is_empty());
        assert_eq!(d2.tint, None);
        assert_eq!(d2.stance, None);
        assert!(d2.extras.is_empty());
    }

    #[test]
    fn decodes_legacy_v1_v2_v3() {
        let v3 = Saved::decode(1, "3|Buffalo STX|46df9e10c2374f08|202,202,202|0.00|0|000000ff.deadbeef|4").unwrap();
        assert_eq!(v3.name, "Buffalo STX");
        assert_eq!(v3.model, 0x46df_9e10_c237_4f08);
        assert_eq!(v3.paint, Some([202, 202, 202]));
        assert_eq!(v3.variation, Some(4));
        assert!(!v3.full_items);
        assert_eq!(
            v3.items,
            alloc::vec![
                SavedItem { slot: 0, hash: 0x0000_00ff },
                SavedItem { slot: 0, hash: 0xdead_beef },
            ]
        );

        let v2 = Saved::decode(2, "2|Emerus|1e24e10baa8f013a|10,20,30|1.50|1|-").unwrap();
        assert_eq!(v2.paint, Some([10, 20, 30]));
        assert_eq!(v2.variation, None);
        assert!(v2.bulletproof);
        assert!(v2.items.is_empty());

        let v1 = Saved::decode(3, "1|Old|1e24e10baa8f013a|10,20,30|0.00|0|-").unwrap();
        assert_eq!(v1.paint, None);
    }
}
