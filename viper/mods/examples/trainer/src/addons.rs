//! Add-on cars saved into the game (2026-12-20): cars of their own the Vehicle Workshop's Save to game wrote into
//! the game (tools/vehicle-studio/gameinstall.py). It lists them in `mods\viper-trainer\addon_set.txt`:
//! "set <id hex>" and one "car <key> <key_mid> <key_hi> <name>" line per car (the same file the multiplayer plugin
//! reads). The Cars page has a section for each kind: Add-on cars, Replacement cars and Liveries (on add-on and on stock
//! cars). Picking a row loads the model and spawns it with the Spawn settings, as any other spawn. In multiplayer, add-on cars are refused while a player there lacks this game's set
//! (the plugin's mods\viper-trainer\mp_addons.txt, FurrVI-mp\plugin\mp_addons.h).

use super::*;
use core::sync::atomic::{AtomicU32, Ordering};
use viper::Flow;

const LIST_FILE: &str = "addon_set.txt";
/// replacement cars and liveries on stock cars saved into the game (gameinstall._menu_list):
/// "replace <key> <name>", "livery <key> <preset> <RRGGBB or -> <name>"
const SAVED_FILE: &str = "saved_cars.txt";
const MP_FILE: &str = "mp_addons.txt";
/// how long the model may take to load
const LOAD_MS: u32 = 30_000;
static RUN: AtomicU32 = AtomicU32::new(0);

/// the sections of the Cars page
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Addon,
    Replacement,
    Livery,
}

impl Kind {
    pub const ALL: [Kind; 3] = [Kind::Addon, Kind::Replacement, Kind::Livery];

    pub fn title(self) -> &'static str {
        match self {
            Kind::Addon => "Add-on cars",
            Kind::Replacement => "Replacement cars",
            Kind::Livery => "Liveries",
        }
    }

    pub fn page(self) -> u32 {
        PAGES + self as u32
    }

    pub fn of_page(id: u32) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.page() == id)
    }

    fn about(self) -> &'static str {
        match self {
            Kind::Addon => "Your own cars from the Vehicle Workshop, beside the game's own cars.",
            Kind::Replacement => "Your Vehicle Workshop cars saved in place of a stock car.",
            Kind::Livery => "Cars wearing the liveries you saved to the game.",
        }
    }

    fn empty(self) -> &'static str {
        match self {
            Kind::Addon => "Build a car in the launcher's Vehicle Workshop, open it in the Garage and pick Save to game.",
            Kind::Replacement => "Build a car on a stock car in the launcher's Vehicle Workshop and pick Save to game.",
            Kind::Livery => "Make a livery in the launcher's Garage and pick Save to game.",
        }
    }
}

/// the three section pages: PAGES, PAGES + 1, PAGES + 2
const PAGES: u32 = 8951;

pub struct Car {
    pub kind: Kind,
    pub name: String,
    pub model: Model,
    /// a car of its own (an add-on): spawned invincible as the add-on rows always were; a stock model otherwise
    pub own: bool,
    pub about: &'static str,
    /// its own livery: (factory preset, body colour) from a "livery" line; this row spawns the car wearing it
    pub livery: Option<(u32, Option<[u8; 3]>)>,
}

/// "livery <key> <preset hex> <RRGGBB or ->": the car's own livery, saved with it (gameinstall)
fn parse_livery(l: &str) -> Option<(u64, u32, Option<[u8; 3]>)> {
    let mut w = l.split_whitespace();
    if w.next()? != "livery" {
        return None;
    }
    let key = u64::from_str_radix(w.next()?, 16).ok()?;
    let preset = u32::from_str_radix(w.next()?, 16).ok()?;
    let paint = w.next().filter(|c| c.len() == 6).and_then(|c| u32::from_str_radix(c, 16).ok()).map(|n| [(n >> 16) as u8, (n >> 8) as u8, n as u8]);
    Some((key, preset, paint))
}

/// one line of the list: "car <key> <key_mid> <key_hi> <name...>"
fn parse_line(l: &str) -> Option<Car> {
    let mut w = l.split_whitespace();
    if w.next()? != "car" {
        return None;
    }
    let key = u64::from_str_radix(w.next()?, 16).ok().filter(|&k| k != 0)?;
    w.next()?;
    w.next()?;
    let name: Vec<&str> = w.collect();
    let name = if name.is_empty() { alloc::format!("Add-on car {key:016x}") } else { name.join(" ") };
    Some(Car { kind: Kind::Addon, name, model: Model::from_hash(key), own: true, about: ADDON_ABOUT, livery: None })
}

const ADDON_ABOUT: &str = "Your own car from the Vehicle Workshop (an add-on). Spawns with your Spawn settings.";
const ADDON_LIVERY_ABOUT: &str = "Your own car from the Vehicle Workshop (an add-on), wearing the livery you saved for it. Spawns with your Spawn settings.";
const REPLACE_ABOUT: &str = "Your car from the Vehicle Workshop, saved in place of a stock car: spawns that car. Spawns with your Spawn settings.";
const LIVERY_ABOUT: &str = "A livery saved into your game: spawns the car wearing it. Spawns with your Spawn settings.";

/// the rows of saved_cars.txt: replacement cars, then liveries on stock cars
fn parse_saved(text: &str) -> Vec<Car> {
    let mut reps = Vec::new();
    let mut livs = Vec::new();
    for l in text.lines() {
        let mut w = l.split_whitespace();
        match w.next() {
            Some("replace") => {
                let Some(key) = w.next().and_then(|k| u64::from_str_radix(k, 16).ok()).filter(|&k| k != 0) else { continue };
                let name: Vec<&str> = w.collect();
                reps.push(Car { kind: Kind::Replacement, name: if name.is_empty() { String::from("Replacement car") } else { name.join(" ") }, model: Model::from_hash(key), own: false, about: REPLACE_ABOUT, livery: None });
            }
            Some("livery") => {
                let Some(key) = w.next().and_then(|k| u64::from_str_radix(k, 16).ok()).filter(|&k| k != 0) else { continue };
                let Some(preset) = w.next().and_then(|p| u32::from_str_radix(p, 16).ok()) else { continue };
                let paint = w.next().filter(|c| c.len() == 6).and_then(|c| u32::from_str_radix(c, 16).ok()).map(|n| [(n >> 16) as u8, (n >> 8) as u8, n as u8]);
                let name: Vec<&str> = w.collect();
                let name = if name.is_empty() { String::from("Livery") } else { name.join(" ") };
                livs.push(Car { kind: Kind::Livery, name, model: Model::from_hash(key), own: false, about: LIVERY_ABOUT, livery: Some((preset, paint)) });
            }
            _ => {}
        }
    }
    reps.extend(livs);
    reps
}

/// the add-on set's cars, each with the car wearing its own livery (a Liveries row) when it has one
fn parse_list(text: &str) -> Vec<Car> {
    let liveries: Vec<_> = text.lines().filter_map(parse_livery).collect();
    let mut out = Vec::new();
    for c in text.lines().filter_map(parse_line) {
        if let Some(&(_, p, paint)) = liveries.iter().find(|(k, _, _)| *k == c.model.hash()) {
            out.push(Car { kind: Kind::Livery, name: alloc::format!("{} livery", c.name), model: c.model, own: true, about: ADDON_LIVERY_ABOUT, livery: Some((p, paint)) });
        }
        out.push(c);
    }
    out
}

/// everything saved into the game: add-on cars and their liveries, replacement cars, liveries on stock cars
pub fn list(g: &Game<'_>) -> Vec<Car> {
    let mut out = g.read_mod_text(LIST_FILE).map(|t| parse_list(&t)).unwrap_or_default();
    out.extend(g.read_mod_text(SAVED_FILE).map(|t| parse_saved(&t)).unwrap_or_default());
    out
}

fn section(g: &Game<'_>, kind: Kind) -> Vec<Car> {
    list(g).into_iter().filter(|c| c.kind == kind).collect()
}

/// the Cars page's section rows, in the order of `Kind::ALL`
pub fn section_rows(g: &Game<'_>) -> Vec<Row> {
    let all = list(g);
    Kind::ALL
        .into_iter()
        .map(|k| {
            let n = all.iter().filter(|c| c.kind == k).count();
            let row = Row::submenu(k.title()).description(k.about());
            if n > 0 { row.detail(alloc::format!("{n}")) } else { row }
        })
        .collect()
}

pub fn page(g: &Game<'_>, kind: Kind) -> Page {
    let mut rows: Vec<Row> = section(g, kind).into_iter().map(|c| Row::action(c.name).description(c.about)).collect();
    if rows.is_empty() {
        rows.push(Row::action("Nothing saved yet").description(kind.empty()));
    }
    Page::new(kind.page(), kind.title(), rows)
}

/// "addons <session hex> block <players...>" of the session that is live now: who lacks this game's set
fn mp_blocked_in(text: &str, live_session: u64) -> Option<String> {
    if live_session == 0 {
        return None;
    }
    let mut w = text.split_whitespace();
    if w.next()? != "addons" || u64::from_str_radix(w.next()?, 16).ok()? != live_session || w.next()? != "block" {
        return None;
    }
    let who: Vec<&str> = w.collect();
    Some(if who.is_empty() { String::from("a player") } else { who.join(" ") })
}

fn mp_blocked(g: &Game<'_>) -> Option<String> {
    #[cfg(feature = "dev")]
    {
        let sid = dev::mp_live_session();
        if sid == 0 {
            return None;
        }
        mp_blocked_in(&g.read_mod_text(MP_FILE).ok()?, sid)
    }
    #[cfg(not(feature = "dev"))]
    {
        let _ = (g, MP_FILE, mp_blocked_in as fn(&str, u64) -> Option<String>);
        None
    }
}

pub fn selected(g: &Game<'_>, kind: Kind, row: usize) -> Result<()> {
    let Some(car) = section(g, kind).into_iter().nth(row) else {
        return Ok(());
    };
    let (name, model, livery, own) = (car.name, car.model, car.livery, car.own);
    if let Some(who) = mp_blocked(g).filter(|_| own) {
        viper::log!("addons: {name}: refused, multiplayer players without this game's add-on set: {who}");
        say(g, &alloc::format!("Add-on cars are off in this session: {who} doesn't have your add-on cars. Everyone needs the same add-on set."));
        return Ok(());
    }
    if spawnset::pending(g) {
        say(g, "A vehicle is still spawning");
        return Ok(());
    }
    if !g.vehicle_models().iter().any(|v| v.model == model) {
        viper::log!("addons: {name} ({:016x}) is not registered in this game", model.hash());
        say(g, &alloc::format!("{name} is not in this game. Save it to the game again in the Vehicle Workshop."));
        return Ok(());
    }
    let run = RUN.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    let ready = g.request_model(model)?;
    viper::log!("addons: {name} ({:016x}): load asked for, already loaded: {ready}", model.hash());
    if !ready {
        say(g, &alloc::format!("{name}: loading"));
    }
    let mut waited = 0u32;
    g.every(250, move |g| {
        if RUN.load(Ordering::Relaxed) != run {
            // another add-on car was picked meanwhile: that one goes on
            g.release_model(model);
            return Ok(Flow::Stop);
        }
        if !g.is_model_loaded(model)? {
            waited += 250;
            if waited >= LOAD_MS {
                viper::log!("addons: {name} did not load within {} s", LOAD_MS / 1000);
                say(g, &alloc::format!("{name} did not load"));
                g.release_model(model);
                return Ok(Flow::Stop);
            }
            return Ok(Flow::Continue);
        }
        viper::log!("addons: {name} loaded after {waited} ms, spawning");
        let spawned = if own { spawnset::spawn_addon(g, model) } else { spawnset::spawn_with(g, model, None) };
        match spawned {
            Err(e) => {
                viper::log!("addons: {name}: spawn refused: {e}");
                say(g, &alloc::format!("{name}: {e}"));
            }
            Ok(()) => {
                if let Some((preset, paint)) = livery {
                    viper::log!("addons: {name}: wearing its livery, preset {preset:08x}, colour {paint:02x?}");
                    crate::extra::wear_livery(g, model, preset, paint);
                }
            }
        }
        // the spawn makes the car a few frames from now; the car keeps its own hold on the model after that
        g.after(20_000, move |g| {
            g.release_model(model);
            Ok(())
        });
        Ok(Flow::Stop)
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_lines() {
        let c = parse_line("car 4aa05639cc5b7d03 d29f360ff9d10be7 09a9130cd88f7b2a Chevrolet Corvette C7").unwrap();
        assert_eq!(c.name, "Chevrolet Corvette C7");
        assert_eq!(c.model.hash(), 0x4aa05639cc5b7d03);
        assert!(parse_line("set 9f3a00112233aabb").is_none());
        assert!(parse_line("car 0 1 2 Zero").is_none());
        assert!(parse_line("car 4aa05639cc5b7d03 d29f360ff9d10be7").is_none());
        assert_eq!(parse_line("car 11 22 33").unwrap().name, "Add-on car 0000000000000011");
    }

    #[test]
    fn livery_lines() {
        let l = parse_list("set 9f3a\ncar 4aa05639cc5b7d03 d29f360ff9d10be7 09a9130cd88f7b2a McLaren 600LT\ncar 11 22 33 Ford Mustang\nlivery 4aa05639cc5b7d03 f56de103 cfcfcf\n");
        assert_eq!(l.len(), 3);
        assert_eq!(l[0].name, "McLaren 600LT livery");
        assert_eq!(l.iter().map(|c| c.kind).collect::<Vec<_>>(), [Kind::Livery, Kind::Addon, Kind::Addon]);
        assert_eq!(l[0].livery, Some((0xf56de103, Some([0xcf, 0xcf, 0xcf]))));
        assert_eq!(l[1].name, "McLaren 600LT");
        assert!(l[1].livery.is_none() && l[2].livery.is_none());
        assert_eq!(parse_livery("livery 11 f56de103 -"), Some((0x11, 0xf56de103, None)));
        assert!(parse_livery("car 11 22 33 x").is_none());
    }

    #[test]
    fn saved_lines() {
        let l = parse_saved("replace 4aa05639cc5b7d03 Porsche 911 GT3 RS\nlivery 11 a9be7ff5 - American Airlines\nlivery 22 f56de103 cfcfcf Tempesta mine\nlivery 0 1 - bad\njunk\n");
        assert_eq!(l.len(), 3);
        assert_eq!(l[0].name, "Porsche 911 GT3 RS");
        assert!(!l[0].own && l[0].livery.is_none());
        assert_eq!(l[1].name, "American Airlines");
        assert_eq!(l.iter().map(|c| c.kind).collect::<Vec<_>>(), [Kind::Replacement, Kind::Livery, Kind::Livery]);
        for k in Kind::ALL {
            assert_eq!(Kind::of_page(k.page()), Some(k));
        }
        assert_eq!(Kind::of_page(PAGES + 3), None);
        assert_eq!(l[1].livery, Some((0xa9be7ff5, None)));
        assert_eq!(l[2].livery, Some((0xf56de103, Some([0xcf, 0xcf, 0xcf]))));
    }

    #[test]
    fn multiplayer_block() {
        assert_eq!(mp_blocked_in("addons 1f block Mandy Vicki", 0x1f).as_deref(), Some("Mandy Vicki"));
        assert_eq!(mp_blocked_in("addons 1f block", 0x1f).as_deref(), Some("a player"));
        assert_eq!(mp_blocked_in("addons 1f ok", 0x1f), None);
        assert_eq!(mp_blocked_in("addons 1e block Mandy", 0x1f), None); // an old session's line
        assert_eq!(mp_blocked_in("addons 1f block Mandy", 0), None); // not connected
        assert_eq!(mp_blocked_in("", 0x1f), None);
    }
}
