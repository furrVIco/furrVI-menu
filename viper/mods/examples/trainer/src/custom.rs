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
//! colour command (none sorts where `SET_VEHICLE_COLOURS` would in the native table), and the "tint"
//! VIper writes changed nothing visible (seen in game), so it is off the menu; paint is likely one of
//! the unnamed item groups. A fitted part can't be taken off and the game can't be asked for the
//! original, so "Reset car to stock" swaps in a fresh car of the same model.
//! The game can't be asked for most of these, so the menu shows what it last set on this vehicle.

use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;

use viper::{Game, Result, Vehicle};

use crate::logic::{mod_label, mod_part, slot_part, vehicle_internal_name, vehicle_mod_name};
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

pub struct Slot {
    pub label: String,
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
    pub neons_off: bool,
    pub alarm: bool,
}

/// What the customisation pages work on: one vehicle.
pub struct Session {
    pub vehicle: usize,
    pub name: String,
    pub slots: Vec<Slot>,
    /// Groups whose options have no names (2 or more options; a lone unnamed item once removed a
    /// car's whole body, so those stay out). Paint is likely one of them: GTA VI has no colour command.
    pub unnamed: Vec<Slot>,
    pub set: Set,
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
    let mut slots = Vec::new();
    let mut unnamed = Vec::new();
    let mut named_total = 0;
    for (slot, hashes) in &groups {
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
                unnamed.push(Slot { label: String::new(), items });
            }
            continue;
        }
        let parts: Vec<String> = named.iter().map(|n| mod_part(n.1, internal)).collect();
        let label = slot_part(&parts).map(|p| slot_name(&p)).unwrap_or_else(|| format!("Parts {}", slots.len() + 1));
        let mut list: Vec<(u32, String)> = named.iter().map(|&(h, n)| (h, mod_label(n, internal))).collect();
        list.sort_by(|a, b| a.1.cmp(&b.1));
        slots.push(Slot { label, items: list });
    }
    slots.sort_by(|a, b| a.label.cmp(&b.label));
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
    Ok(Session { vehicle: addr, name: display, slots, unnamed, set: Set::default() })
}

/// Fits a part.
pub fn fit(v: &Vehicle<'_>, item: u32, label: &str) -> Result<String> {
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
        "Neon lights" => {
            s.neons_off = !on;
            call(g, "SUPPRESS_NEONS_ON_VEHICLE", b(!on));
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
            call(g, "_SET_VEHICLE_MUD_LEVEL", &format!("f:{}", LEVELS[s.mud].1));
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

/// Runs an action row by its label; returns what to report.
pub fn action(g: &Game<'_>, s: &mut Set, label: &str) -> Option<String> {
    Some(match label {
        "Wash" => {
            s.dirt = 0;
            s.mud = 0;
            call(g, "SET_VEHICLE_DIRT_LEVEL", "f:0");
            call(g, "_SET_VEHICLE_MUD_LEVEL", "f:0");
            call(g, "WASH_DECALS_FROM_VEHICLE", "f:1");
            call(g, "REMOVE_DECALS_FROM_VEHICLE", "");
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
