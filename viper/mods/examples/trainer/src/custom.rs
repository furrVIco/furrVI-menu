//! Vehicle customisation (Vehicle > Customise, on the vehicle you're in).
//!
//! **Parts.** GTA VI fits parts as customisation items on the vehicle's appearance component; each
//! item the vehicle allows has a slot. An item's hash is joaat of its part model's name
//! (`rim_highend_021`, `tyre_lowpro_001`, `brakedisc_race_003`, `caliper_6pot_003`: matched in game on
//! the Emerus; SixNG's `vehicles.rs` documents the same for mod parts), so the names come from the
//! game's drawable and fragment lists. Only slots whose options are mostly named are shown: an
//! unnamed item removed a car's whole body once, with no way back. Fitting replaces the slot's part on
//! the component's next update.
//!
//! **Paint, condition, performance, durability, lights and doors** go through the game's own commands,
//! called by SHVI's trainer (`call NATIVE veh ...`, see [`crate::shvi`]): dirt, mud and wet levels,
//! decal wash, engine power, top speed, strong body, visible damage, unbreakable lights, headlights,
//! full beam, interior light, hazards, neons, alarm, doors and windows. Tyres use VIper. GTA VI has no
//! colour command (none sorts where `SET_VEHICLE_COLOURS` would in the native table). A fitted part
//! can't be taken off and the game can't be asked for the original, so "Reset car to stock" swaps in
//! a fresh car of the same model.
//! The game can't be asked for most of these, so the menu shows what it last set on this vehicle.
//!
//! **Paint** (2026-12-17). GTA VI has no colour setter: a paint is a customisation item in a paint
//! slot. The game's catalogue holds thousands of paint items, each with an RGB colour; the menu picks
//! the nearest one to the requested colour and fits it the way the mod shop does (the item in the slot
//! off, the new one on). The colour the game shows can differ slightly from the preset.

use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;

use viper::{Game, Result, Vehicle};

use crate::logic::{mod_label, mod_part, slot_label, slot_part, vehicle_internal_name, vehicle_mod_name};
use crate::shvi;

/// Dirt levels the game takes (0 clean to 15 filthy).
pub const DIRT: [(&str, f32); 4] = [("Clean", 0.0), ("Dusty", 5.0), ("Dirty", 10.0), ("Filthy", 15.0)];
/// Mud and wet levels (0 to 1).
pub const LEVELS: [(&str, f32); 3] = [("None", 0.0), ("Some", 0.5), ("Lots", 1.0)];
/// Engine power multipliers.
pub const POWER: [(&str, f32); 6] = [("Stock", 1.0), ("x1.5", 1.5), ("x2", 2.0), ("x3", 3.0), ("x5", 5.0), ("x10", 10.0)];
/// Top speed changes, in percent.
pub const SPEED: [(&str, f32); 5] = [("Stock", 0.0), ("+25%", 25.0), ("+50%", 50.0), ("+100%", 100.0), ("+200%", 200.0)];
/// Headlight states the game takes (0 normal, 1 off, 2 on).
pub const LIGHTS: [(&str, i32); 3] = [("Normal", 0), ("Off", 1), ("On", 2)];

/// Body paint presets, in sRGB (as a colour picker shows them).
pub const PAINTS: [(&str, [u8; 3]); 20] = [
    ("Black", [0x0B, 0x0B, 0x0C]),
    ("Graphite", [0x2B, 0x2C, 0x30]),
    ("Gunmetal", [0x4A, 0x4E, 0x55]),
    ("Silver", [0xA9, 0xAD, 0xB2]),
    ("White", [0xF0, 0xF0, 0xEE]),
    ("Red", [0xB0, 0x12, 0x0E]),
    ("Candy red", [0x6E, 0x05, 0x08]),
    ("Orange", [0xE0, 0x5A, 0x10]),
    ("Yellow", [0xF2, 0xC2, 0x00]),
    ("Lime", [0x7C, 0xC2, 0x1A]),
    ("Green", [0x0E, 0x6B, 0x2E]),
    ("Teal", [0x0C, 0x7C, 0x80]),
    ("Sky blue", [0x3E, 0x8F, 0xD8]),
    ("Blue", [0x10, 0x3E, 0xA8]),
    ("Navy", [0x0B, 0x1C, 0x45]),
    ("Purple", [0x4E, 0x1F, 0x7A]),
    ("Pink", [0xE0, 0x42, 0x8C]),
    ("Hot pink", [0xFF, 0x14, 0x93]),
    ("Brown", [0x4A, 0x2A, 0x14]),
    ("Gold", [0xB0, 0x8A, 0x2E]),
];
/// The step of the Custom red / green / blue rows (16 steps from 0 to 255).
pub const RGB_STEP: i32 = 17;
/// How long a vehicle must have been in the world before it is painted: the colour command crashed the
/// game on cars changed moments after spawning (2026-12-02), and the game's reset overwrote early paint.
pub const SETTLE_MS: u64 = 4_000;

/// sRGB 0..255 to linear 0..255, rounded.
const SRGB_TO_LINEAR: [u8; 256] = [
    0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 3, 3, 3, 3, 3, 3, 4, 4, 4, 4, 4, 5, 5, 5, 5,
    6, 6, 6, 6, 7, 7, 7, 8, 8, 8, 8, 9, 9, 9, 10, 10, 10, 11, 11, 12, 12, 12, 13, 13, 13, 14, 14, 15, 15, 16, 16, 17, 17, 17,
    18, 18, 19, 19, 20, 20, 21, 22, 22, 23, 23, 24, 24, 25, 25, 26, 27, 27, 28, 29, 29, 30, 30, 31, 32, 32, 33, 34, 35, 35, 36,
    37, 37, 38, 39, 40, 41, 41, 42, 43, 44, 45, 45, 46, 47, 48, 49, 50, 51, 51, 52, 53, 54, 55, 56, 57, 58, 59, 60, 61, 62, 63,
    64, 65, 66, 67, 68, 69, 70, 71, 72, 73, 74, 76, 77, 78, 79, 80, 81, 82, 84, 85, 86, 87, 88, 90, 91, 92, 93, 95, 96, 97, 99,
    100, 101, 103, 104, 105, 107, 108, 109, 111, 112, 114, 115, 116, 118, 119, 121, 122, 124, 125, 127, 128, 130, 131, 133,
    134, 136, 138, 139, 141, 142, 144, 146, 147, 149, 151, 152, 154, 156, 157, 159, 161, 163, 164, 166, 168, 170, 171, 173,
    175, 177, 179, 181, 183, 184, 186, 188, 190, 192, 194, 196, 198, 200, 202, 204, 206, 208, 210, 212, 214, 216, 218, 220,
    222, 224, 226, 229, 231, 233, 235, 237, 239, 242, 244, 246, 248, 250, 253, 255,
];

/// The sRGB colour closest to a linear one.
pub fn to_srgb(l: [u8; 3]) -> [u8; 3] {
    let one = |x: u8| {
        let mut best = 0usize;
        for (i, &v) in SRGB_TO_LINEAR.iter().enumerate() {
            if (v as i32 - x as i32).abs() < (SRGB_TO_LINEAR[best] as i32 - x as i32).abs() {
                best = i;
            }
        }
        // a run of equal values: the middle of it
        let end = (best..256).take_while(|&i| SRGB_TO_LINEAR[i] == SRGB_TO_LINEAR[best]).last().unwrap_or(best);
        ((best + end) / 2) as u8
    };
    [one(l[0]), one(l[1]), one(l[2])]
}

/// `#RRGGBB`.
pub fn hex(c: [u8; 3]) -> String {
    format!("#{:02X}{:02X}{:02X}", c[0], c[1], c[2])
}

/// The paint as the game stores it (linear), or `None` when it can't be read.
pub fn raw_paint(v: &Vehicle<'_>) -> Option<[u8; 3]> {
    v.paint().ok().map(|(r, g, b)| [r, g, b])
}

/// Puts `item` in the primary paint slot the way the mod shop does: the item in the slot off first,
/// then the new one on. `Ok(false)` when it was already fitted.
fn put_paint(v: &Vehicle<'_>, item: u32) -> Result<bool> {
    let slot = viper::paint::PAINT_SLOT_PRIMARY;
    let cur = v.item_in_slot(slot)?;
    if cur == Some(item) {
        return Ok(false);
    }
    viper::log!("paint: {:#x} slot {slot:#x} holds {cur:?}: putting item {item:#x}", v.address());
    if let Some(c) = cur {
        v.remove_custom_item(c)?;
        viper::log!("paint: {:#x} removed item {c:#x}", v.address());
    }
    v.add_custom_item(item)?;
    viper::log!("paint: {:#x} added item {item:#x}", v.address());
    Ok(true)
}

/// Paints the car you're in the sRGB colour `srgb` with the game's nearest paint item; returns what to
/// report. Logs what the paint field and the slot hold half a second later.
pub fn repaint(g: &Game<'_>, v: &Vehicle<'_>, label: &str, srgb: [u8; 3]) -> String {
    viper::log!("paint: {:#x} {label}: looking up the nearest paint to {srgb:?} in the catalogue", v.address());
    let Some(paint) = g.nearest_paint(viper::paint::PAINT_SLOT_PRIMARY, srgb) else {
        viper::log!("paint: catalogue empty: no paint applied");
        return String::from("Paint: the game's paint catalogue couldn't be read");
    };
    match put_paint(v, paint.item) {
        Ok(fitted) => {
            viper::log!(
                "paint: {:#x} {label}: item {:#x} in slot {:#x}, rgb {:?} (asked {:?}){}",
                v.address(),
                paint.item,
                paint.slot,
                paint.rgb,
                srgb,
                if fitted { "" } else { " (already fitted)" }
            );
            write_paint_colour(g, v, &paint, label);
            format!("Paint: {label} ({})", hex(paint.rgb))
        }
        Err(e) => format!("Paint not set: {e}"),
    }
}

/// Writes the colour the fitted paint item carries onto the appearance component and asks the game to
/// rebuild the car's look.
///
/// Fitting the item outside the mod shop left the slot holding it but the body unchanged
/// (2026-12-18: the slot read back the new item, the car kept its colour), so the colour is written
/// where the game keeps a car's body colour, and the appearance update queued the way the game's own
/// paint variation setter does. What the field and the slot hold half a second later is logged.
fn write_paint_colour(g: &Game<'_>, v: &Vehicle<'_>, paint: &viper::paint::PaintItem, label: &str) {
    let before = raw_paint(v);
    let allowed = v.custom_items().map(|c| c.iter().any(|i| i.hash == paint.item)).unwrap_or(false);
    let wrote = v.set_paint(paint.rgb[0], paint.rgb[1], paint.rgb[2]).is_ok();
    viper::log!(
        "paint: {:#x} {label}: colour {before:?} -> {:?} (written {wrote}, item allowed on this car {allowed}), flags {:?}",
        v.address(),
        raw_paint(v),
        v.appearance_flags().ok()
    );
    check_later(g, v.address(), Some(paint.rgb));
    check_item_later(g, v.address(), paint.item);
}

/// Logs the primary paint slot's item 0.5 s from now, and whether it is `wanted`.
pub fn check_item_later(g: &Game<'_>, addr: usize, wanted: u32) {
    g.after(500, move |g| {
        if let Some(v) = g.vehicles().into_iter().find(|v| v.address() == addr) {
            let now = v.item_in_slot(viper::paint::PAINT_SLOT_PRIMARY).ok().flatten();
            viper::log!(
                "paint: {addr:#x} after 0.5 s: slot item {now:?}{}",
                match now {
                    Some(h) if h == wanted => " (as set)",
                    _ => " (NOT as set: the game ignored it or replaced it)",
                }
            );
        }
        Ok(())
    });
}

/// Logs the car's paint, variation and update flags 0.5 s from now (flags 0x20 = update still queued).
pub fn check_later(g: &Game<'_>, addr: usize, wanted: Option<[u8; 3]>) {
    g.after(500, move |g| {
        if let Some(v) = g.vehicles().into_iter().find(|v| v.address() == addr) {
            let p = raw_paint(&v);
            viper::log!(
                "paint: {addr:#x} after 0.5 s: paint {p:?}{}, variation {:?}, flags {:?}",
                match wanted {
                    Some(w) if p == Some(w) => " (as set)",
                    // Normal: the game takes the colour from the fitted paint item, not the write.
                    Some(_) => " (the game's own colour for the item)",
                    None => "",
                },
                v.paint_variation().ok(),
                v.appearance_flags().ok()
            );
        }
        Ok(())
    });
}

/// Steps the car's colour scheme (the model's own paint variations) by `delta`; returns what to report.
pub fn step_variation(g: &Game<'_>, v: &Vehicle<'_>, delta: i32) -> String {
    let (now, n) = match v.paint_variation() {
        Ok(x) if x.1 > 0 => x,
        Ok(_) => return String::from("This car has no colour schemes to pick from"),
        Err(e) => return format!("Colour scheme: {e}"),
    };
    let next = (i32::from(now) + delta).rem_euclid(i32::from(n.min(256))) as u8;
    match v.set_paint_variation(next) {
        Ok(()) => {
            viper::log!("paint: {:#x} colour scheme {now} -> {next} of {n}", v.address());
            check_later(g, v.address(), None);
            format!("Colour scheme {} of {n}", u16::from(next) + 1)
        }
        Err(e) => format!("Colour scheme: {e}"),
    }
}

pub struct Slot {
    pub label: String,
    /// Where the slot sorts: the game's slot order (performance, looks, body), 200 for an unknown one.
    pub order: u8,
    /// `(item hash, readable name)`, named options only.
    pub items: Vec<(u32, String)>,
}

/// What the menu set on this vehicle (the game can't be asked for most of it).
#[derive(Default, Clone)]
pub struct Set {
    pub dirt: usize,
    pub mud: usize,
    pub wet: usize,
    pub power: usize,
    pub speed: usize,
    pub lights: usize,
    pub strong: bool,
    pub no_damage: bool,
    pub tough_lights: bool,
    pub full_beam: bool,
    pub interior: bool,
    pub hazards: bool,
    pub alarm: bool,
    /// The Custom red / green / blue rows (sRGB).
    pub rgb: [u8; 3],
}

/// What the customisation pages work on: one vehicle.
pub struct Session {
    pub vehicle: usize,
    pub name: String,
    pub slots: Vec<Slot>,
    /// Groups whose options have no names (2 or more options; a lone unnamed item once removed a
    /// car's whole body, so those stay out). Shown as Customise > Unnamed parts, options as "Option N".
    pub unnamed: Vec<Slot>,
    pub set: Set,
    /// The paint item the car had when the Mod shop was opened on it, for "Original paint".
    pub original_paint: Option<u32>,
}

#[derive(Default)]
pub struct CustomState {
    pub status: String,
    pub version: u32,
}

pub type Shared = Rc<RefCell<CustomState>>;

pub fn status(st: &Shared, text: String) {
    viper::log!("customise: {text}");
    let mut s = st.borrow_mut();
    s.status = text;
    s.version = s.version.wrapping_add(1);
}

/// A slot's name in plural, as a menu row (`Rims`, `Spoiler`).
fn slot_name(part: &str) -> String {
    let p = part.trim();
    let mut s = String::from(p);
    for (one, many) in [("Rim", "Rims"), ("Tyre", "Tyres"), ("Caliper", "Calipers"), ("Brake disc", "Brake discs")] {
        if p.eq_ignore_ascii_case(one) {
            s = String::from(many);
        }
    }
    s
}

/// Reads the vehicle (or keeps `previous` when it is the same vehicle, so what was set stays).
pub fn open(g: &Game<'_>, v: &Vehicle<'_>, display: String, previous: Option<Session>) -> Result<Session> {
    let addr = v.address();
    let internal = v.model().ok().and_then(|m| g.model_name_hash(m)).and_then(vehicle_internal_name);
    let items = v.custom_items().unwrap_or_default();
    let mut groups: Vec<(u32, Vec<u32>)> = Vec::new();
    for it in &items {
        match groups.iter_mut().find(|s| s.0 == it.slot) {
            Some(gr) => gr.1.push(it.hash),
            None => groups.push((it.slot, alloc::vec![it.hash])),
        }
    }
    let mut slots: Vec<Slot> = Vec::new();
    let mut unnamed: Vec<Slot> = Vec::new();
    let mut named_total = 0;
    for (slot, hashes) in &groups {
        // Paint slots are handled by the Paint page, not as parts.
        if viper::paint::PAINT_SLOTS.contains(slot) {
            continue;
        }
        let named: Vec<(u32, &str)> = hashes.iter().filter_map(|&h| vehicle_mod_name(h).map(|n| (h, n))).collect();
        named_total += named.len();
        viper::log!("customise:   slot {slot:#x}: {} options, {} named{}", hashes.len(), named.len(), if named.is_empty() {
            String::new()
        } else {
            format!(" ({})", named.iter().take(3).map(|n| n.1).collect::<Vec<_>>().join(", "))
        });
        // Mostly unnamed: offered separately (experimental), never a lone unnamed item.
        if named.is_empty() || named.len() * 2 < hashes.len() {
            if hashes.len() >= 2 {
                let items = hashes.iter().enumerate().map(|(i, &h)| (h, format!("Option {}", i + 1))).collect();
                unnamed.push(Slot { label: String::new(), order: 200, items });
            }
            continue;
        }
        let parts: Vec<String> = named.iter().map(|n| mod_part(n.1, internal)).collect();
        let (known, order) = slot_label(internal, *slot);
        let base = if order < 200 {
            known
        } else {
            slot_part(&parts).map(|p| slot_name(&p)).unwrap_or_else(|| format!("Other parts {}", slots.len() + 1))
        };
        let mut label = base.clone();
        let mut n = 2;
        while slots.iter().any(|s| s.label == label) {
            label = format!("{base} {n}");
            n += 1;
        }
        let mut list: Vec<(u32, String)> = named.iter().map(|&(h, n)| (h, mod_label(n, internal))).collect();
        list.sort_by(|a, b| a.1.cmp(&b.1));
        slots.push(Slot { label, order, items: list });
    }
    slots.sort_by(|a, b| a.order.cmp(&b.order).then_with(|| a.label.cmp(&b.label)));
    unnamed.sort_by(|a, b| b.items.len().cmp(&a.items.len()));
    for (i, u) in unnamed.iter_mut().enumerate() {
        u.label = format!("Group {} ({} options)", i + 1, u.items.len());
    }
    viper::log!(
        "customise: {display} ({}): {} items in {} slots, {named_total} named; {} slots shown",
        internal.unwrap_or("unknown model"),
        items.len(),
        groups.len(),
        slots.len()
    );
    if let Some(p) = previous.filter(|p| p.vehicle == addr) {
        return Ok(Session { name: display, slots, unnamed, ..p });
    }
    viper::log!("paint: {display}: reading the primary slot item");
    let original_paint = v.item_in_slot(viper::paint::PAINT_SLOT_PRIMARY).ok().flatten();
    viper::log!("paint: {display}: primary slot item {original_paint:?}");
    let rgb = original_paint.and_then(|item| g.paint_colour(item)).unwrap_or([0x80, 0x80, 0x80]);
    viper::log!("paint: {display}: fitted colour {rgb:?}");
    let set = Set { rgb, ..Set::default() };
    Ok(Session { vehicle: addr, name: display, slots, unnamed, set, original_paint })
}

/// Runs a Body paint row (Enter) by its label; returns what to report, `None` for other rows.
pub fn paint_action(g: &Game<'_>, sess: &mut Session, v: &Vehicle<'_>, label: &str) -> Option<String> {
    if label == "Original paint" {
        return Some(match sess.original_paint {
            Some(item) => match put_paint(v, item) {
                Ok(true) => {
                    viper::log!("paint: {:#x} original item {item:#x} back on", v.address());
                    check_item_later(g, v.address(), item);
                    String::from("Paint: original")
                }
                Ok(false) => String::from("Paint: original (already fitted)"),
                Err(e) => format!("Paint not set: {e}"),
            },
            None => String::from("This car has no paint item in its primary slot"),
        });
    }
    if label == "Apply custom colour" {
        let c = sess.set.rgb;
        return Some(repaint(g, v, "custom", c));
    }
    let &(name, c) = PAINTS.iter().find(|p| p.0 == label)?;
    sess.set.rgb = c;
    Some(repaint(g, v, name, c))
}

/// Applies a Left / Right change on a Custom red / green / blue row (Apply custom colour paints it).
pub fn paint_adjust(sess: &mut Session, label: &str, delta: i32) -> Option<String> {
    let i = ["Custom red", "Custom green", "Custom blue"].iter().position(|l| *l == label)?;
    let now = sess.set.rgb[i] as i32;
    // steps of 17 from 0 to 255, wrapping
    let next = (now / RGB_STEP + delta).rem_euclid(255 / RGB_STEP + 1) * RGB_STEP;
    sess.set.rgb[i] = next as u8;
    Some(format!("Custom colour {}: Apply custom colour paints the car", hex(sess.set.rgb)))
}

/// Fits a part.
pub fn fit(v: &Vehicle<'_>, item: u32, label: &str) -> Result<String> {
    // The mod shop takes the slot's current item off before fitting the new one.
    let items = v.custom_items()?;
    if let Some(slot) = items.iter().find(|c| c.hash == item).map(|c| c.slot) {
        if let Some(cur) = items.iter().find(|c| c.slot == slot && c.installed && c.hash != item) {
            v.remove_custom_item(cur.hash)?;
        }
    }
    v.add_custom_item(item)?;
    Ok(format!("Fitting {label}"))
}

/// Calls a game command on the vehicle you're in, through SHVI.
pub fn call(g: &Game<'_>, native: &str, args: &str) {
    shvi::line(g, &format!("call {native} veh {args}"));
}

fn b(on: bool) -> &'static str {
    if on { "b:1" } else { "b:0" }
}

/// Applies a toggle by its row label; returns what to report.
pub fn toggle(g: &Game<'_>, s: &mut Set, label: &str, on: bool) -> Option<String> {
    match label {
        "Strong body" => {
            s.strong = on;
            call(g, "SET_VEHICLE_STRONG", b(on));
            call(g, "SET_VEHICLE_HAS_STRONG_AXLES", b(on));
        }
        "No visible damage" => {
            s.no_damage = on;
            call(g, "SET_VEHICLE_CAN_BE_VISIBLY_DAMAGED", b(!on));
        }
        "Unbreakable lights" => {
            s.tough_lights = on;
            call(g, "SET_VEHICLE_HAS_UNBREAKABLE_LIGHTS", b(on));
        }
        "Full beam" => {
            s.full_beam = on;
            call(g, "SET_VEHICLE_FULLBEAM", b(on));
        }
        "Interior light" => {
            s.interior = on;
            call(g, "SET_VEHICLE_INTERIORLIGHT", b(on));
        }
        "Hazard lights" => {
            s.hazards = on;
            call(g, "SET_VEHICLE_INDICATOR_LIGHTS", &format!("b:0 {}", b(on)));
            call(g, "SET_VEHICLE_INDICATOR_LIGHTS", &format!("b:1 {}", b(on)));
        }
        "Alarm" => {
            s.alarm = on;
            call(g, "SET_VEHICLE_ALARM", b(on));
        }
        _ => return None,
    }
    Some(format!("{label}: {}", if on { "on" } else { "off" }))
}

fn step(i: usize, delta: i32, n: usize) -> usize {
    (i as i32 + delta).rem_euclid(n as i32) as usize
}

/// Applies a Left / Right value change by its row label; returns what to report.
pub fn adjust(g: &Game<'_>, s: &mut Set, label: &str, delta: i32) -> Option<String> {
    Some(match label {
        "Dirt" => {
            s.dirt = step(s.dirt, delta, DIRT.len());
            call(g, "SET_VEHICLE_DIRT_LEVEL", &format!("f:{}", DIRT[s.dirt].1));
            format!("Dirt: {}", DIRT[s.dirt].0)
        }
        "Mud" => {
            s.mud = step(s.mud, delta, LEVELS.len());
            // 1.0.2.1's name for it (GTA V's `_SET_VEHICLE_MUD_LEVEL` is not in this build).
            call(g, "_SET_MUD_LEVEL_FOR_VEHICLE", &format!("f:{}", LEVELS[s.mud].1));
            format!("Mud: {}", LEVELS[s.mud].0)
        }
        "Wet" => {
            s.wet = step(s.wet, delta, LEVELS.len());
            call(g, "_SET_VEHICLE_WET_LEVEL", &format!("f:{}", LEVELS[s.wet].1));
            format!("Wet: {}", LEVELS[s.wet].0)
        }
        "Engine power" => {
            s.power = step(s.power, delta, POWER.len());
            call(g, "SET_VEHICLE_CHEAT_POWER_INCREASE", &format!("f:{}", POWER[s.power].1));
            format!("Engine power: {}", POWER[s.power].0)
        }
        "Top speed" => {
            s.speed = step(s.speed, delta, SPEED.len());
            call(g, "MODIFY_VEHICLE_TOP_SPEED", &format!("f:{}", SPEED[s.speed].1));
            format!("Top speed: {}", SPEED[s.speed].0)
        }
        "Headlights" => {
            s.lights = step(s.lights, delta, LIGHTS.len());
            call(g, "SET_VEHICLE_LIGHTS", &format!("i:{}", LIGHTS[s.lights].1));
            format!("Headlights: {}", LIGHTS[s.lights].0)
        }
        _ => return None,
    })
}

/// Cleans the vehicle you're in: no dirt, mud or decals.
pub fn wash(g: &Game<'_>) {
    call(g, "SET_VEHICLE_DIRT_LEVEL", "f:0");
    call(g, "_SET_MUD_LEVEL_FOR_VEHICLE", "f:0");
    call(g, "WASH_DECALS_FROM_VEHICLE", "f:1");
    call(g, "REMOVE_DECALS_FROM_VEHICLE", "");
}

/// Runs an action row by its label; returns what to report.
pub fn action(g: &Game<'_>, s: &mut Set, label: &str) -> Option<String> {
    Some(match label {
        "Wash" => {
            s.dirt = 0;
            s.mud = 0;
            wash(g);
            String::from("Washed")
        }
        "Open all doors" => {
            shvi::line(g, "veh.opendoors");
            String::from("Doors open")
        }
        "Close all doors" => {
            shvi::line(g, "veh.closedoors");
            String::from("Doors closed")
        }
        "Remove windows" => {
            for i in 0..4 {
                call(g, "REMOVE_VEHICLE_WINDOW", &format!("i:{i}"));
            }
            String::from("Windows removed")
        }
        _ => return None,
    })
}

/// Applies every non-default Customise setting from `s` onto the vehicle the player is seated in
/// (SHVI's `call ... veh ...` commands target the driven vehicle).
pub fn apply_extras(g: &Game<'_>, s: &Set) {
    if s.mud > 0 && s.mud < LEVELS.len() {
        call(g, "_SET_MUD_LEVEL_FOR_VEHICLE", &format!("f:{}", LEVELS[s.mud].1));
    }
    if s.wet > 0 && s.wet < LEVELS.len() {
        call(g, "_SET_VEHICLE_WET_LEVEL", &format!("f:{}", LEVELS[s.wet].1));
    }
    if s.power > 0 && s.power < POWER.len() {
        call(g, "SET_VEHICLE_CHEAT_POWER_INCREASE", &format!("f:{}", POWER[s.power].1));
    }
    if s.speed > 0 && s.speed < SPEED.len() {
        call(g, "MODIFY_VEHICLE_TOP_SPEED", &format!("f:{}", SPEED[s.speed].1));
    }
    if s.lights > 0 && s.lights < LIGHTS.len() {
        call(g, "SET_VEHICLE_LIGHTS", &format!("i:{}", LIGHTS[s.lights].1));
    }
    if s.strong {
        call(g, "SET_VEHICLE_STRONG", "b:1");
        call(g, "SET_VEHICLE_HAS_STRONG_AXLES", "b:1");
    }
    if s.no_damage {
        call(g, "SET_VEHICLE_CAN_BE_VISIBLY_DAMAGED", "b:0");
    }
    if s.tough_lights {
        call(g, "SET_VEHICLE_HAS_UNBREAKABLE_LIGHTS", "b:1");
    }
    if s.full_beam {
        call(g, "SET_VEHICLE_FULLBEAM", "b:1");
    }
    if s.interior {
        call(g, "SET_VEHICLE_INTERIORLIGHT", "b:1");
    }
    if s.hazards {
        call(g, "SET_VEHICLE_INDICATOR_LIGHTS", "b:0 b:1");
        call(g, "SET_VEHICLE_INDICATOR_LIGHTS", "b:1 b:1");
    }
}
