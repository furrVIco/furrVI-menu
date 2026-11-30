//! The trainer's pure logic: amount and time parsing, vehicle classes, mod slot names. No game
//! calls, so `tests_host` runs it on the build machine.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::gen_data::{CLASSES, GAME_NAME_CLASSES, PAINTS, PED_HUMANS, VEHICLES, VEHICLE_MOD_INDEX, VEHICLE_MOD_NAMES, WEAPON_MODS};

/// One-at-a-time hash, lower-cased first (the game's name hash).
pub const fn joaat(s: &str) -> u32 {
    let b = s.as_bytes();
    let mut h: u32 = 0;
    let mut i = 0;
    while i < b.len() {
        h = h.wrapping_add(b[i].to_ascii_lowercase() as u32);
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
        i += 1;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

// --- Money ---------------------------------------------------------------------------------------

/// The most Set Money asks for (the game caps what each money container holds; the readback says
/// what it kept).
pub const MAX_MONEY: u32 = 1_000_000;

/// `$1,234,567`.
pub fn dollars(n: u32) -> String {
    let digits = format!("{n}");
    let mut out = String::from("$");
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// A typed dollar amount: digits with optional `$`, `,`, `_` or space separators. Whole dollars,
/// 0 to [`MAX_MONEY`].
pub fn parse_amount(text: &str) -> Result<u32, &'static str> {
    let t = text.trim();
    let t = t.strip_prefix('$').unwrap_or(t);
    if t.is_empty() {
        return Err("Type an amount");
    }
    let mut v: u64 = 0;
    let mut any = false;
    for c in t.chars() {
        match c {
            '0'..='9' => {
                v = v * 10 + (c as u64 - '0' as u64);
                any = true;
                if v > MAX_MONEY as u64 {
                    return Err("The most is $1,000,000");
                }
            }
            ',' | '_' | ' ' => {}
            '.' => return Err("Whole dollars only"),
            '-' => return Err("No negative amounts"),
            _ => return Err("Digits only"),
        }
    }
    if !any {
        return Err("Type an amount");
    }
    Ok(v as u32)
}

// --- Time of day ---------------------------------------------------------------------------------

/// Seconds of the day moved by `hours` and `minutes`, wrapping past midnight (23:59 + 1 min = 00:00).
pub fn shift_time(seconds: u32, hours: i32, minutes: i32) -> u32 {
    (seconds as i64 + hours as i64 * 3600 + minutes as i64 * 60).rem_euclid(86_400) as u32
}

/// Time-of-day presets: name, seconds of the day.
pub const TIME_PRESETS: [(&str, u32); 7] = [
    ("Dawn", 6 * 3600),
    ("Morning", 8 * 3600),
    ("Noon", 12 * 3600),
    ("Afternoon", 15 * 3600),
    ("Sunset", 19 * 3600 + 30 * 60),
    ("Night", 22 * 3600),
    ("Midnight", 0),
];

/// Clock speeds, as multiples of the game's own rate.
pub const TIME_SPEEDS: [(&str, f32); 8] =
    [("0.25x", 0.25), ("0.5x", 0.5), ("1x", 1.0), ("2x", 2.0), ("5x", 5.0), ("10x", 10.0), ("30x", 30.0), ("60x", 60.0)];
/// [`TIME_SPEEDS`] index of normal speed.
pub const NORMAL_SPEED: usize = 2;

/// `i` moved by `delta` within `0..n`, wrapping.
pub fn cycle(i: usize, delta: i32, n: usize) -> usize {
    (i as i64 + delta as i64).rem_euclid(n as i64) as usize
}

/// Seconds of the day as `HH:MM`.
pub fn hhmm(seconds: u32) -> String {
    format!("{:02}:{:02}", seconds / 3600 % 24, seconds / 60 % 60)
}

/// One step of driving the clock at `speed` times its own rate: the game moved it `natural`
/// seconds since the last step, so add `natural * (speed - 1)` more. `carry` keeps the fraction
/// between steps. Returns the whole seconds to add (negative to slow it). A jump of over an hour
/// is someone setting the clock, not time passing: nothing is added.
pub fn speed_step(natural: u32, speed: f32, carry: &mut f32) -> i32 {
    if natural > 3600 {
        *carry = 0.0;
        return 0;
    }
    let extra = natural as f32 * (speed - 1.0) + *carry;
    let whole = libm_floor(extra);
    *carry = extra - whole;
    whole as i32
}

fn libm_floor(x: f32) -> f32 {
    let t = x as i32 as f32;
    if t > x { t - 1.0 } else { t }
}

/// Seconds from `from` to `to` going forward around the day.
pub fn seconds_between(from: u32, to: u32) -> u32 {
    (to + 86_400 - from % 86_400) % 86_400
}

// --- Weapons -------------------------------------------------------------------------------------

/// The weapon categories, in menu order.
pub const WEAPON_CATEGORIES: [&str; 10] = [
    "Melee",
    "Handguns",
    "Submachine Guns",
    "Assault Rifles",
    "Shotguns",
    "Light Machine Guns",
    "Sniper Rifles",
    "Heavy Weapons",
    "Throwables",
    "Miscellaneous",
];

/// The category of a weapon by the game's group for it (`joaat("group_pistol")`, ...); `None` for
/// the unarmed group (fists, animal attacks).
pub fn weapon_category(group: u32) -> Option<usize> {
    Some(match group {
        g if g == joaat("group_unarmed") => return None,
        g if g == joaat("group_melee") => 0,
        g if g == joaat("group_pistol") || g == joaat("group_revolver") || g == joaat("group_stungun") => 1,
        g if g == joaat("group_smg") => 2,
        g if g == joaat("group_rifle") => 3,
        g if g == joaat("group_shotgun") => 4,
        // `group_heavy` holds the machine guns (combat MG, GPMG); 0x451B04BC is VIper's "Machine gun".
        g if g == joaat("group_heavy") || g == 0x451B_04BC => 5,
        g if g == joaat("group_sniper") => 6,
        g if g == joaat("group_launcher") => 7,
        g if g == joaat("group_thrown") => 8,
        _ => 9,
    })
}

/// Weapon item hash -> category (index into `WEAPON_CATEGORIES`), sorted by hash: the 117 weapons the
/// menu lists in 1.0.2.1 (read from viper.log), sorted by hand from their names with the weapon lists of
/// gtabase.com and playday.one. The game's group field read 0 for nearly all of them.
pub const WEAPON_CATEGORY_BY_HASH: [(u32, u8); 117] = [
    (0x01B42DD9, 3), // Kozlov Hind
    (0x0208AC5F, 0), // Golf Club
    (0x027DF103, 0), // Sledgehammer
    (0x13A8DC79, 6), // Fortune & Son Laird 350
    (0x1CDD313E, 3), // Hillinger Heathen
    (0x1D1EABBB, 0), // Golf Club
    (0x1F1A340C, 0), // Fillet Knife
    (0x1FEF3CBD, 7), // Hauners H-AT
    (0x218CBD7D, 4), // Girardi Verro
    (0x241C85A2, 2), // Wortham W-10
    (0x25DCBACC, 0), // Pool Cue
    (0x25EAE03C, 8), // Sticky Bomb
    (0x298D4E30, 3), // Duke 556
    (0x29E48687, 0), // Baseball Bat
    (0x29EB8AE0, 1), // Fairview Kalinga .50
    (0x2ADA4BA0, 0), // Pipe Wrench
    (0x2B14D923, 0), // Golf Club
    (0x2E40179C, 4), // Girardi AZ1200
    (0x2EDAFB4B, 0), // Pipe
    (0x2F824957, 6), // Fairview FF-SR
    (0x300AEA9F, 9), // Football
    (0x304358ED, 0), // Baton
    (0x362C337E, 1), // Girardi ES9
    (0x3A7F4DE1, 4), // Shrewsbury Drifter
    (0x3B209582, 2), // Deever Tech DSG
    (0x3BB4EDF6, 0), // Claw Hammer
    (0x3DB03763, 6), // Shrewsbury SM-69
    (0x3DEF9F33, 0), // Switchblade
    (0x40C2BFB8, 1), // Wortham WCR1
    (0x42A2194A, 2), // Schlamm DW-9
    (0x44B3E022, 0), // Spade
    (0x48281305, 9), // Wheee Disc
    (0x4969611C, 0), // Combat Knife
    (0x517AB3F0, 8), // Molotov
    (0x535741A4, 0), // Wrench
    (0x5694B416, 6), // Wortham W-22
    (0x573FE73A, 0), // Claw Hammer
    (0x57DF654F, 0), // Shovel
    (0x5875B5DC, 1), // Klose K17
    (0x58A6DAA2, 1), // Klose K17 MCD
    (0x5DD5E66D, 3), // Kozlov KZ-59
    (0x5DDF8E20, 7), // Hauners H-AT
    (0x5EA6E528, 2), // BZI Vatra
    (0x62315124, 4), // Kozlov KVGA-12
    (0x63701876, 1), // Duke 1922
    (0x63900E61, 1), // Duke Mustang .357
    (0x6531E559, 0), // Wrench
    (0x665A20B5, 9), // Basketball
    (0x6B992EEE, 0), // Hunting Knife
    (0x6D3C24F6, 0), // Golf Club
    (0x6EE185AC, 4), // Mason & Keen Longshot
    (0x7115D13A, 7), // Deever Tech GLR40
    (0x72E7B75C, 0), // Mallet
    (0x73C0E6BD, 4), // Fortune & Son Gorse 425
    (0x74FBF8D2, 0), // Golf Club
    (0x77080F3E, 6), // Wortham W-14
    (0x78F78BAD, 2), // AdB PD-90
    (0x796A1F2A, 1), // Hawk & Little Morgan
    (0x7B806ACE, 0), // Tennis Racket
    (0x7F0243FE, 1), // Pistol
    (0x817F229B, 2), // Zhang Wu Type 9
    (0x82ACE2D4, 8), // Flash Grenade
    (0x8A47693C, 4), // Goodwin Comshot 12
    (0x8A545EC9, 0), // Vegetable Knife
    (0x8D6185FC, 0), // Bushcraft Knife
    (0x92B24A47, 0), // Club Hammer
    (0x98E79C22, 0), // Chef's Knife
    (0x9A605B86, 7), // Hillinger Boomer
    (0x9B1C613C, 9), // Binoculars
    (0x9B877501, 2), // Vom Feuer VF5
    (0x9BFBEA47, 9), // Mini Football
    (0x9C7767FE, 7), // Arras Bullhead
    (0x9FCAD864, 1), // Schlamm DRX
    (0xA0F6D6A7, 1), // Scorpio Nipper .38
    (0xA120AF7B, 9), // Binoculars
    (0xA13BCF8E, 3), // Assault Rifle
    (0xA17B7528, 0), // Survival Knife
    (0xA2FB1CAE, 9), // Gas Can
    (0xA4C51AAE, 4), // Girardi Super400
    (0xA6023444, 9), // Camera
    (0xA856495A, 0), // Aluminum Bat
    (0xA96D4140, 1), // Scorpio Akulus
    (0xACBF3E81, 6), // Hillinger M306
    (0xB0942FB7, 1), // Hawk & Little .38
    (0xB371B958, 3), // Vom Feuer VF-G1
    (0xB46F4EFE, 1), // Girardi ES18
    (0xB77A8708, 8), // Easter Egg
    (0xBB98E9A9, 0), // EDC Knife
    (0xC24E18BF, 8), // Frag Grenade
    (0xC35C9BF1, 9), // Volleyball
    (0xC4E9D4ED, 6), // Shrewsbury SMS-01
    (0xC64CC482, 0), // Torque Wrench
    (0xCCCA787D, 9), // Fishing Rod
    (0xCD41EFD4, 0), // Shovel
    (0xCECD88AB, 1), // Arras Flasher
    (0xCF339C0D, 6), // Hillinger M306 TMR
    (0xD17E2826, 9), // Metal Detector
    (0xD1882243, 5), // AdB M350
    (0xD20C3144, 3), // AdB FRA
    (0xD39BACD9, 0), // Crowbar
    (0xD5B28DE0, 0), // Cleaver
    (0xDC972F17, 0), // Pipe Wrench
    (0xDD26FA33, 4), // Mason & Keen Shortstraw
    (0xE33BF980, 4), // Shotgun
    (0xE685E32F, 6), // Hawk & Little Mediator
    (0xE9578D10, 0), // Brass Knuckles
    (0xEBA4BBDE, 9), // Flashlight
    (0xEC26DA4A, 0), // Diving Knife
    (0xED6E6008, 0), // Machete
    (0xEDDA1BF8, 2), // Vom Feuer VF5C
    (0xF238661C, 4), // Fortune & Son Moreland 850
    (0xF2FB85F4, 5), // Goodwin LMG 6
    (0xF591E1D5, 1), // Coil Shocker
    (0xF59F9D17, 0), // Claw Hammer
    (0xF6A49C8C, 4), // Shrewsbury Hobo
    (0xF6F083A9, 6), // Fairview FF-50
    (0xFB1F3128, 0), // Shovel
];

/// The category of a weapon: the table above by its item hash, else its game group.
pub fn weapon_category_of(hash: u32, group: u32) -> Option<usize> {
    // Unarmed: fists, not a weapon to list.
    if hash == 0x5595_784F {
        return None;
    }
    match WEAPON_CATEGORY_BY_HASH.binary_search_by_key(&hash, |e| e.0) {
        Ok(i) => Some(WEAPON_CATEGORY_BY_HASH[i].1 as usize),
        Err(_) => weapon_category(group),
    }
}

/// `(part item hash, label)` of the parts seen in game data for a weapon.
pub fn weapon_parts(weapon: u32) -> Vec<(u32, &'static str)> {
    let start = WEAPON_MODS.partition_point(|e| e.0 < weapon);
    WEAPON_MODS[start..].iter().take_while(|e| e.0 == weapon).map(|e| (e.1, e.2)).collect()
}

/// Whether a part is a finish rather than a fitted attachment (tints, camo, engraving).
pub fn is_finish(label: &str) -> bool {
    let l = label.to_lowercase();
    ["decoration", "engraved", "camo", "tint", "finish", "livery", "wrap"].iter().any(|w| l.contains(w))
}

/// A saved loadout: `weapon:ammo` pairs (hex weapon hash), comma-separated.
pub fn encode_loadout(items: &[(u32, u32)]) -> String {
    let parts: Vec<String> = items.iter().map(|(w, a)| format!("{w:08x}:{a}")).collect();
    parts.join(",")
}

pub fn decode_loadout(s: &str) -> Vec<(u32, u32)> {
    s.split(',')
        .filter_map(|p| {
            let (w, a) = p.trim().split_once(':')?;
            Some((u32::from_str_radix(w, 16).ok()?, a.parse().ok()?))
        })
        .collect()
}

// --- Vehicle classes -----------------------------------------------------------------------------

/// The class of a vehicle the metadata doesn't list.
pub const UNKNOWN_CLASS: u8 = u8::MAX;

/// The game's class for a vehicle model: by its internal name hash, else by its display name label.
pub fn vehicle_class(name_hash: u32, name_label: u32) -> u8 {
    if let Ok(i) = VEHICLES.binary_search_by_key(&name_hash, |e| e.0) {
        return VEHICLES[i].1;
    }
    match GAME_NAME_CLASSES.binary_search_by_key(&name_label, |e| e.0) {
        Ok(i) => GAME_NAME_CLASSES[i].1,
        Err(_) => UNKNOWN_CLASS,
    }
}

pub fn class_name(class: u8) -> &'static str {
    CLASSES.iter().find(|c| c.0 == class).map_or("Unknown class", |c| c.1)
}

/// The internal model name for a vehicle name hash (`"ganado"`), if the metadata has it.
pub fn vehicle_internal_name(name_hash: u32) -> Option<&'static str> {
    VEHICLES.binary_search_by_key(&name_hash, |e| e.0).ok().map(|i| VEHICLES[i].2)
}

// --- Peds ----------------------------------------------------------------------------------------

/// `(display name, group)` of a person ped model, by its internal name hash.
pub fn ped_human(name_hash: u32) -> Option<(&'static str, u8)> {
    PED_HUMANS.binary_search_by_key(&name_hash, |e| e.0).ok().map(|i| (PED_HUMANS[i].1, PED_HUMANS[i].2))
}

pub fn ped_group_name(group: u8) -> &'static str {
    match group {
        0 => "Story",
        1 => "Character",
        2 => "Local",
        3 => "Gang",
        _ => "Extra",
    }
}

/// Whether `label` has every word of `query` (case-insensitive). An empty query matches.
pub fn words_match(label: &str, query: &str) -> bool {
    let l = label.to_lowercase();
    query.split_whitespace().all(|w| l.contains(&w.to_lowercase()))
}

// --- Vehicle customisation -----------------------------------------------------------------------

/// The mod slot kinds the game names `slotid_vmod_<vehicle>_base_<suffix>`: suffix, label, sort
/// order (performance first, then looks, then body parts).
pub const SLOT_KINDS: &[(&str, &str, u8)] = &[
    ("engine", "Engine", 0),
    ("transmission", "Transmission", 1),
    ("brakediscs", "Brakes", 2),
    ("boost", "Turbo / boost", 3),
    ("tyre_presets", "Tyres", 4),
    ("manufacturer_paint", "Paint (factory)", 10),
    ("manufacturer_paint_type", "Paint finish", 11),
    ("paynspray_paint", "Paint (respray)", 12),
    ("livery", "Livery", 13),
    ("rims", "Wheels", 14),
    ("wheel_rim_size", "Wheel size", 15),
    ("respray_wheel_brake_caliper", "Wheel / caliper colour", 16),
    ("manufacturer_window_tints", "Window tint", 17),
    ("light_tint_front", "Headlight tint", 18),
    ("plate_base", "Plate style", 19),
    ("plate_front_rear", "Plates front / rear", 20),
    ("respray_ext_roof_colour", "Roof colour", 21),
    ("kits", "Body kits", 30),
    ("body_kit", "Body kit", 31),
    ("bumper_f", "Front bumper", 32),
    ("bumper_r", "Rear bumper", 33),
    ("bonnet", "Bonnet", 34),
    ("bonnet_catches", "Bonnet catches", 35),
    ("spoiler", "Spoiler", 36),
    ("splitter", "Splitter", 37),
    ("exhaust", "Exhaust", 38),
    ("exhaust_vfx", "Exhaust effect", 39),
    ("intakes", "Intakes", 40),
    ("roof", "Roof", 41),
    ("roof_attachments", "Roof attachments", 42),
    ("aerials", "Aerials", 43),
    ("plaques", "Plaques", 44),
    ("truckbed_accessories", "Truck bed", 45),
    ("seats", "Seats", 50),
    ("steering", "Steering wheel", 51),
    ("interior_shifter_head", "Gear knob", 52),
    ("tyres_sidewall_sticker", "Tyre stickers", 53),
    ("respray_chs_frame", "Respray: chassis", 60),
    ("respray_eng_exh_tips", "Respray: exhaust tips", 61),
    ("respray_ext_bonnet", "Respray: bonnet", 62),
    ("respray_ext_bumper_f", "Respray: front bumper", 63),
    ("respray_ext_bumper_r", "Respray: rear bumper", 64),
    ("respray_ext_mirrors", "Respray: mirrors", 65),
    ("respray_ext_roof", "Respray: roof", 66),
    ("respray_ext_spoiler_body", "Respray: spoiler", 67),
    ("respray_ext_trim1", "Respray: trim", 68),
    ("respray_int_stitching", "Respray: stitching", 69),
    ("restoration_bumper_f", "Restore: front bumper", 70),
    ("restoration_bumper_r", "Restore: rear bumper", 71),
    ("restoration_chassis", "Restore: chassis", 72),
    ("restoration_trim", "Restore: trim", 73),
    ("wear_bodywork", "Wear: bodywork", 80),
    ("wear_engine", "Wear: engine", 81),
    ("wear_exhaust", "Wear: exhaust", 82),
    ("wear_interior", "Wear: interior", 83),
    ("wear_tires", "Wear: tyres", 84),
    ("wear_wheels", "Wear: wheels", 85),
];

/// The mod model name of a vehicle customisation item (`joaat("vehiclemod_" + name)`), if known.
pub fn vehicle_mod_name(item: u32) -> Option<&'static str> {
    let i = VEHICLE_MOD_INDEX.binary_search_by_key(&item, |e| e.0).ok()?;
    let (_, at, len) = VEHICLE_MOD_INDEX[i];
    VEHICLE_MOD_NAMES.get(at as usize..at as usize + len as usize)
}

/// Words for the abbreviations in mod model names; `""` drops the token.
fn mod_word(t: &str) -> &str {
    match t {
        "bumf" | "fbum" => "front bumper",
        "bumr" | "rbum" => "rear bumper",
        "bon" => "bonnet",
        "att" => "attachment",
        "acc" => "accessory",
        "mnt" => "mount",
        "tb" => "truck bed",
        "stwheel" => "steering wheel",
        "int" => "interior",
        "nplate" => "number plate",
        "pframe" => "plate frame",
        "vstack" => "stacks",
        "sidestep" => "side steps",
        "skidplate" => "skid plate",
        "towbar" | "towing" => "tow bar",
        "bullbar" => "bull bar",
        "lightbar" => "light bar",
        "roofbar1" | "topbar" => "roof bar",
        "curbfeeler" => "curb feelers",
        "wheeliebar" => "wheelie bar",
        "sumpguard" => "sump guard",
        "brakedisc" => "brake discs",
        "dside" => "driver side",
        "pside" => "passenger side",
        "offr" | "offroad" => "off-road",
        "histr" | "street" => "street",
        "hrmu" => "hot-rod",
        "mu" | "muscle" => "muscle",
        "lr" | "lowrider" => "lowrider",
        "highend" | "hiend" => "high-end",
        "lowpro" => "low-profile",
        "rim" => "rim",
        "caliper" => "caliper",
        "sprtbk" => "sport bike",
        "offrbk" => "dirt bike",
        "scootbk" => "scooter",
        "chopbk" => "chopper",
        "tourbk" => "tourer",
        "quadbk" => "quad",
        "allbk" => "bike",
        "pol" => "police",
        "xsml" => "extra small",
        "sml" => "small",
        "med" | "medium" => "medium",
        "lrg" => "large",
        "xlrg" => "extra large",
        "std" => "stock",
        "uni" => "universal",
        "dmg" => "damaged",
        "cmn" | "mod" | "l" | "r" | "lf" | "rf" | "rr" | "f" | "a" | "b" | "c" => "",
        _ => t,
    }
}

/// Style and size tokens: they describe an option, not the part.
fn is_style(t: &str) -> bool {
    matches!(
        t,
        "offr" | "offroad" | "histr" | "street" | "hrmu" | "mu" | "muscle" | "lr" | "lowrider" | "retro" | "race"
            | "sports" | "sport" | "highend" | "hiend" | "derby" | "donk" | "police" | "pol" | "taxi" | "heavy"
            | "rusty" | "tarnished" | "worn" | "classic" | "hotrod" | "xsml" | "sml" | "med" | "medium" | "lrg"
            | "xlrg" | "std" | "uni" | "dmg" | "alloy" | "drag" | "industrial" | "suv" | "pickup" | "truck"
            | "boat" | "motorbike" | "sprtbk" | "offrbk" | "scootbk" | "chopbk" | "tourbk" | "quadbk" | "allbk"
            | "x1" | "x2" | "x3" | "x4" | "x5" | "x6" | "x8" | "lowpro"
    )
}

fn is_variant(t: &str) -> bool {
    t.bytes().next().is_some_and(|b| b.is_ascii_digit())
}

/// The tokens of a mod model name after the vehicle (or `cmn_`) prefix.
fn mod_tokens<'a>(name: &'a str, vehicle: Option<&str>) -> Vec<&'a str> {
    let rest = vehicle.and_then(|v| name.strip_prefix(v).and_then(|r| r.strip_prefix('_'))).unwrap_or(name);
    rest.split('_').filter(|t| !t.is_empty()).collect()
}

fn sentence(words: &[&str]) -> String {
    let mut s = words.iter().filter(|w| !w.is_empty()).copied().collect::<Vec<_>>().join(" ");
    if let Some(c) = s.get(..1) {
        let up = c.to_uppercase();
        s.replace_range(..1, &up);
    }
    s
}

/// A readable name for a mod model, e.g. `tempesta_spoiler_histr_12` -> `Spoiler street 12`.
pub fn mod_label(name: &str, vehicle: Option<&str>) -> String {
    let tokens = mod_tokens(name, vehicle);
    let mut words: Vec<&str> = tokens.iter().filter(|t| !is_variant(t)).map(|t| mod_word(t)).collect();
    let number = tokens.iter().rev().find(|t| is_variant(t)).map(|t| t.trim_start_matches('0'));
    if let Some(n) = number.filter(|n| !n.is_empty()) {
        words.push(n);
    }
    sentence(&words)
}

/// The part a mod model is (no style, size or number), e.g. `Spoiler`, `Front bumper canards`.
pub fn mod_part(name: &str, vehicle: Option<&str>) -> String {
    let tokens = mod_tokens(name, vehicle);
    let words: Vec<&str> = tokens.iter().filter(|t| !is_variant(t) && !is_style(t)).map(|t| mod_word(t)).collect();
    sentence(&words)
}

/// A slot's name from the parts of its options: the part most of them are.
pub fn slot_part(parts: &[String]) -> Option<String> {
    let mut best: Option<(&String, usize)> = None;
    for p in parts.iter().filter(|p| !p.is_empty()) {
        let n = parts.iter().filter(|q| *q == p).count();
        if best.map_or(true, |(b, bn)| n > bn || (n == bn && p.len() < b.len())) {
            best = Some((p, n));
        }
    }
    best.map(|(p, _)| p.clone())
}

/// What the menu calls a mod slot: `(label, sort order)`. Named slots need the vehicle's internal
/// name; others show their hash.
pub fn slot_label(vehicle: Option<&str>, slot: u32) -> (String, u8) {
    if let Some(v) = vehicle {
        for &(suffix, label, order) in SLOT_KINDS {
            if joaat(&format!("slotid_vmod_{v}_base_{suffix}")) == slot {
                return (String::from(label), order);
            }
        }
    }
    (format!("Slot {slot:#010x}"), 200)
}

/// `(name, 0xRRGGBB)` of a game paint colour hash.
pub fn paint(hash: u32) -> Option<(&'static str, u32)> {
    PAINTS.binary_search_by_key(&hash, |e| e.0).ok().map(|i| (PAINTS[i].1, PAINTS[i].2))
}

/// One colour per name (the first of each), for tint presets.
pub fn paint_presets() -> Vec<(&'static str, u32)> {
    let mut out: Vec<(&'static str, u32)> = Vec::new();
    for &(_, name, rgb) in PAINTS {
        if name.bytes().last().is_some_and(|b| b.is_ascii_digit()) || out.iter().any(|o| o.0 == name) {
            continue;
        }
        out.push((name, rgb));
    }
    out.sort_by(|a, b| a.0.cmp(b.0));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joaat_matches_the_game() {
        assert_eq!(joaat("currency_cash"), 0x7C40_7083);
        assert_eq!(joaat("airtug"), 0x5D0A_AC8F);
        assert_eq!(joaat("AIRTUG"), 0x5D0A_AC8F);
        assert_eq!(joaat("player_story000_00"), 0xE472_B687);
    }

    #[test]
    fn tables_are_sorted_for_binary_search() {
        assert!(VEHICLES.windows(2).all(|w| w[0].0 < w[1].0));
        assert!(GAME_NAME_CLASSES.windows(2).all(|w| w[0].0 < w[1].0));
        assert!(PED_HUMANS.windows(2).all(|w| w[0].0 < w[1].0));
        assert!(PAINTS.windows(2).all(|w| w[0].0 < w[1].0));
        assert!(VEHICLES.iter().all(|v| joaat(v.2) == v.0), "hash is joaat(name)");
    }

    #[test]
    fn dollars_group_thousands() {
        assert_eq!(dollars(0), "$0");
        assert_eq!(dollars(999), "$999");
        assert_eq!(dollars(1_000), "$1,000");
        assert_eq!(dollars(1_234_567), "$1,234,567");
    }

    #[test]
    fn amounts_parse_and_refuse() {
        assert_eq!(parse_amount("15000"), Ok(15_000));
        assert_eq!(parse_amount("$15,000"), Ok(15_000));
        assert_eq!(parse_amount(" 1 000 000 "), Ok(1_000_000));
        assert_eq!(parse_amount("0"), Ok(0));
        assert!(parse_amount("1000001").is_err());
        assert!(parse_amount("99999999999999999999").is_err(), "no overflow");
        assert!(parse_amount("12.50").is_err());
        assert!(parse_amount("-5").is_err());
        assert!(parse_amount("abc").is_err());
        assert!(parse_amount("").is_err());
        assert!(parse_amount("$").is_err());
        assert!(parse_amount(",,").is_err());
    }

    #[test]
    fn time_shifts_wrap_past_midnight() {
        let t = 23 * 3600 + 59 * 60 + 30;
        assert_eq!(hhmm(shift_time(t, 0, 1)), "00:00");
        assert_eq!(shift_time(t, 0, 1) % 60, 30, "seconds kept");
        assert_eq!(hhmm(shift_time(0, -1, 0)), "23:00");
        assert_eq!(hhmm(shift_time(9 * 3600, 25, 15)), "10:15");
        assert_eq!(hhmm(shift_time(0, 0, -24 * 60 * 3 - 1)), "23:59");
    }

    #[test]
    fn classes_by_name_then_label() {
        assert_eq!(vehicle_class(joaat("airtug"), 0), 11);
        assert_eq!(class_name(11), "Utility");
        assert_eq!(vehicle_class(0, joaat("airtug")), 11, "display-name label fallback");
        assert_eq!(vehicle_class(1, 2), UNKNOWN_CLASS);
        assert_eq!(class_name(UNKNOWN_CLASS), "Unknown class");
        assert_eq!(vehicle_internal_name(joaat("airtug")), Some("airtug"));
    }

    #[test]
    fn slots_get_names_from_the_vehicle() {
        let slot = joaat("slotid_vmod_ganado_base_transmission");
        assert_eq!(slot_label(Some("ganado"), slot), (String::from("Transmission"), 1));
        assert_eq!(slot_label(Some("ganado"), joaat("slotid_vmod_ganado_base_engine")).1, 0, "performance sorts first");
        let (l, o) = slot_label(None, slot);
        assert!(l.starts_with("Slot 0x") && o == 200);
        assert_eq!(slot_label(Some("ganado"), joaat("slotid_vmod_ganado_base_livery")).0, "Livery");
    }

    #[test]
    fn clock_speed_steps() {
        let mut carry = 0.0;
        assert_eq!(speed_step(10, 2.0, &mut carry), 10, "2x adds what passed");
        assert_eq!(speed_step(10, 1.0, &mut carry), 0);
        assert_eq!(speed_step(9, 60.0, &mut carry), 531);
        let mut total = 0;
        for _ in 0..4 {
            total += speed_step(1, 0.5, &mut carry);
        }
        assert_eq!(total, -2, "half speed takes back half, fractions carried");
        assert_eq!(speed_step(7200, 2.0, &mut carry), 0, "a big jump is a set, not time passing");
        assert_eq!(seconds_between(86_399, 1), 2);
        assert_eq!(hhmm(19 * 3600 + 30 * 60), "19:30");
        assert_eq!(cycle(0, -1, 7), 6);
        assert_eq!(cycle(6, 1, 7), 0);
    }

    #[test]
    fn weapons_sort_into_categories() {
        assert_eq!(weapon_category(0x18D5_FA97), Some(1), "group_pistol (VIper's live hash)");
        assert_eq!(weapon_category(joaat("group_revolver")), Some(1));
        assert_eq!(weapon_category(joaat("group_heavy")), Some(5));
        assert_eq!(weapon_category(joaat("group_launcher")), Some(7));
        assert_eq!(weapon_category(joaat("group_sports")), Some(9));
        assert_eq!(weapon_category(joaat("group_unarmed")), None);
        assert!(WEAPON_CATEGORY_BY_HASH.windows(2).all(|w| w[0].0 < w[1].0), "sorted for binary search");
        assert_eq!(weapon_category_of(0x5875_B5DC, 0), Some(1), "Klose K17");
        assert_eq!(weapon_category_of(0x817F_229B, 0), Some(2), "Zhang Wu Type 9");
        assert_eq!(weapon_category_of(0x517A_B3F0, 0), Some(8), "Molotov");
        assert_eq!(weapon_category_of(0x5595_784F, 0), None, "Unarmed");
        // Customisation items read off the Emerus in game: joaat of the part model's name.
        assert_eq!(vehicle_mod_name(0x1434_72DB), Some("rim_highend_021"));
        assert_eq!(vehicle_mod_name(0xE00A_A295), Some("tyre_lowpro_001"));
        assert_eq!(vehicle_mod_name(0x183E_3CFF), Some("brakedisc_race_003"));
        assert_eq!(vehicle_mod_name(0xC494_76C1), Some("caliper_6pot_003"));
        assert_eq!(mod_label("rim_highend_021", None), "Rim high-end 21");
        assert_eq!(mod_part("tyre_lowpro_001", None), "Tyre");
        assert_eq!(mod_part("brakedisc_race_003", None), "Brake discs");
        let parts = weapon_parts(joaat("weapon_pistol_civilian"));
        assert!(parts.iter().any(|p| p.1.contains("suppressor")), "{parts:?}");
        assert!(WEAPON_MODS.windows(2).all(|w| w[0].0 <= w[1].0));
        assert!(is_finish("Decoration") && !is_finish("Muzzle suppressor"));
        let l = alloc::vec![(0x8092_94A5, 250), (0x0000_0001, 0)];
        assert_eq!(decode_loadout(&encode_loadout(&l)), l);
        assert!(decode_loadout("").is_empty() && decode_loadout("zz:1,1:x").is_empty());
    }

    #[test]
    fn vehicle_mods_get_readable_names() {
        assert_eq!(vehicle_mod_name(joaat("vehiclemod_brakedisc_sport_001")), Some("brakedisc_sport_001"));
        assert_eq!(vehicle_mod_name(joaat("vehiclemod_tempesta_spoiler_histr_12")), Some("tempesta_spoiler_histr_12"));
        assert_eq!(vehicle_mod_name(1), None);
        let v = Some("tempesta");
        assert_eq!(mod_label("tempesta_spoiler_histr_12", v), "Spoiler street 12");
        assert_eq!(mod_part("tempesta_spoiler_histr_12", v), "Spoiler");
        assert_eq!(mod_label("tempesta_bumf_canards_l_histr_01", v), "Front bumper canards street 1");
        assert_eq!(mod_part("tempesta_roof_att_retro_sml_mnt_01", v), "Roof attachment mount");
        assert_eq!(mod_label("brakedisc_sport_001", None), "Brake discs sport 1");
        assert_eq!(mod_label("tempesta_bonnet_01", v), "Bonnet 1");
        assert_eq!(slot_part(&[String::from("Spoiler"), String::from("Spoiler"), String::from("Wing")]).as_deref(), Some("Spoiler"));
        assert_eq!(slot_part(&[]), None);
        assert!(VEHICLE_MOD_INDEX.windows(2).all(|w| w[0].0 < w[1].0));
    }

    #[test]
    fn peds_and_paints() {
        assert_eq!(ped_human(joaat("cs_boobie_ike")), Some(("Boobie Ike", 1)));
        assert_eq!(ped_human(joaat("crm_dog_boxer_m_00")), None, "animals are not listed");
        assert!(words_match("Boobie Ike", "ike BOO"));
        assert!(!words_match("Boobie Ike", "cal"));
        assert_eq!(paint(0x0016_7241), Some(("Bright green", 0x47_783C)));
        let p = paint_presets();
        assert!(p.len() > 10 && p.windows(2).all(|w| w[0].0 < w[1].0));
    }
}

/// The longest stream delay a vote waits for (seconds).
pub const MAX_VOTE_DELAY_SECS: u64 = 30;

/// How long one chaos round lasts, in ms. With chat voting, viewers watch the stream `delay_secs`
/// behind the game: they see the options that much later and their votes reach the game that much
/// later too, so a voting round stays open `delay_secs` longer than the interval before it is counted.
pub fn chaos_round_ms(interval_secs: u64, voting: bool, delay_secs: u64) -> u64 {
    let extra = if voting { delay_secs.min(MAX_VOTE_DELAY_SECS) } else { 0 };
    (interval_secs + extra) * 1000
}

/// The chat vote panel's content (`Game::set_vote_panel`): the heading, then one bar per option,
/// `"<n> <name>\t<share>"` with the share of the votes from 0 to 1 (three decimals). `winner` marks
/// that option with `> ` (the result after a round).
pub fn vote_panel_spec(heading: &str, names: &[&str], counts: &[usize], winner: Option<usize>) -> String {
    let total: usize = counts.iter().take(names.len()).sum();
    let mut text = String::from(heading);
    for (n, name) in names.iter().enumerate() {
        let c = counts.get(n).copied().unwrap_or(0);
        let share = if total == 0 {
            if winner == Some(n) { 1.0 } else { 0.0 }
        } else {
            c as f32 / total as f32
        };
        let mark = if winner == Some(n) { "> " } else { "" };
        text.push_str(&format!("\n{mark}{} {name}\t{share:.3}", n + 1));
    }
    text
}
