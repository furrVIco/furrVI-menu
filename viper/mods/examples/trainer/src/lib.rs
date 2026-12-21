//! A trainer, as an example VIper mod.
//!
//! **F4** opens the trainer menu: *Player* (heal, invincible, infinite ammo, infinite stamina, fast
//! run, never wanted, remove clothing, set model, ped scale, set money), *Vehicle* (spawn by class,
//! repair, invincible, boost, flip upright, customise), *Weapons* (every weapon you can carry, by
//! name), *Object spooner* and *World* (teleport to the map waypoint, time of day picker, freeze
//! time, weather, slow motion, clear the area). Results show in the menu rows and in viper.log.
//! Arrows or the numpad move, Enter selects, Backspace or Escape goes back.
//!
//! | Action          | Default | What it does                                                         |
//! |-----------------|---------|----------------------------------------------------------------------|
//! | `spawn_vehicle` | F5      | Spawns a vehicle 5 m ahead of the player and seats them in it.        |
//! | `give_weapons`  | F6      | Gives the configured weapons with ammo and draws the first.           |
//! | `clear_wanted`  | F7      | Clears the wanted level.                                              |
//! | `never_wanted`  | F8      | Toggles "never wanted" (no wanted level, police ignore your crimes).  |
//! | `invincible`    | F9      | Toggles invincibility (the player takes no damage).                   |
//!
//! Settings (`[mod]` in viper.toml):
//! * `vehicle`: the vehicle to spawn, by the name the game shows (`"Banshee"`, `"Bravado Banshee"`;
//!   the best search match is used) or by 64-bit model hash. Default: the model of the nearest
//!   vehicle, or the first model of the game's own vehicle cheats when no vehicle is near.
//! * `weapons`: comma-separated weapons, by name or by 32-bit hash (`0x63701876`); `ammo` (default
//!   250). No default: GTA VI's weapon names differ from earlier games'.
//!
//! A model that isn't streamed in is force-loaded through the game's vehicle cheat (counts as a
//! cheat used), then spawned again with [`Game::spawn_vehicle`] so the player can be seated.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

mod addons;
mod anims;
mod arsenal;
mod body;
mod bodies;
mod camera;
mod chaos;
mod character;
mod clothing;
mod clothing_data;
#[rustfmt::skip]
mod cast_data;
mod clock;
mod custom;
mod extra;
#[allow(dead_code)] // ped and mod-name tables kept for when body parts are mapped
mod gen_data;
mod garage;
#[allow(dead_code)]
mod logic;
mod looks;
mod money;
mod obj_fallback_d3d12;
mod obj_fallback_raster;
mod obj_native_prep;
mod obj_tex_decode;
mod objects;
mod outfits;
mod persist;
mod scale;
mod shvi;
mod stance;
pub mod spawnset;
mod twitch;

// A personal build's extra section: compiled only with `--features dev`, from the file FURRVI_DEV_MENU names at
// build time (kept outside this source tree). Public builds carry none of it.
#[cfg(feature = "dev")]
include!(env!("FURRVI_DEV_MENU"));

use alloc::string::String;
use alloc::vec::Vec;

use viper::audio;
use viper::menu::{Event, Menu, MenuHandler, Page, Row, RowKind};
use viper::{catalog, vehicle, Error, Game, Key, Mod, Model, Result, VehicleModel, Weapon, WeaponModel};

use logic::{dollars, hhmm, shift_time, MAX_MONEY, NORMAL_SPEED, TIME_PRESETS, TIME_SPEEDS, UNKNOWN_CLASS, WEAPON_CATEGORIES};

/// Game HUD menu sound set + select chirp (same hashes as the outfit-editor example).
const MENU_SOUNDS: u32 = 0xC39B_8368;
const SOUND_OK: u32 = 0x2290_93E8;

/// How far to look for a vehicle to copy when no model is configured.
const COPY_RADIUS_M: f32 = 80.0;

#[cfg(not(test))]
viper::register!(register);

fn register(m: &mut Mod) {
    // The img:// ImageRuntime is disabled for this trainer build. In recent crash logs,
    // VIctory's injected image module faults while the external Scaleform image movie is
    // invoked. Keep the ordinary trainer/menu path active while that pipeline is isolated.

    let configured: Option<Choice> = m.setting("vehicle").map(|v| {
        let v = v.trim();
        let hash = match v.strip_prefix("0x").or_else(|| v.strip_prefix("0X")) {
            Some(hex) => u64::from_str_radix(&hex.replace('_', ""), 16).ok(),
            None => v.parse::<u64>().ok(),
        };
        match hash {
            Some(h) => Choice::Hash(Model::from_hash(h)),
            None => Choice::Name(v.into()),
        }
    });
    let weapons: Vec<Weapon> = match m.setting("weapons") {
        Some(list) => list
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|w| match w.strip_prefix("0x").map(|h| u32::from_str_radix(&h.replace('_', ""), 16)) {
                Some(Ok(hash)) => Weapon::from_hash(hash),
                _ => Weapon::from_name(w),
            })
            .collect(),
        None => Vec::new(),
    };
    let ammo = m.setting_u64("ammo").map_or(250, |a| a.min(9999) as u32);

    m.action("spawn_vehicle", Key::F5, move |g| {
        let me = g.player()?;
        if me.vehicle()?.is_some() {
            return Err(Error::Refused("already in a vehicle"));
        }
        let model = match &configured {
            Some(Choice::Hash(m)) => *m,
            Some(Choice::Name(name)) => match g.find_vehicle_models(name).first() {
                Some(v) => v.model,
                None => return Err(Error::NotFound),
            },
            None => nearest_vehicle_model(g)?,
        };
        spawn(g, model)
    });

    let mut menu = TrainerMenu::default();
    // `vote_delay_secs`: the stream's delay, so chat votes are still counted when they arrive late
    let vote_delay = m.setting_u64("vote_delay_secs").unwrap_or(0).min(logic::MAX_VOTE_DELAY_SECS);
    menu.chaos = chaos::new(m.setting("twitch_channel").map(String::from), vote_delay);
    chaos::attach_character(&menu.chaos, menu.character.clone());
    objects::attach_character(&menu.objects, menu.character.clone());
    #[cfg(feature = "dev")]
    dev::attach_character(menu.character.clone());
    // (personal build only: the public build has `dev` on for its Multiplayer section, which has neither of these)
    // Time and weather from the last session, once the game has loaded.
    let saved_clock = menu.clock.clone();
    let stance_st = menu.stance.clone();
    let objects_st = menu.objects.clone();
    m.on_start(move |g| {
        spawnset::load(g);
        camera::start(g);
        body::start(g);
        stance::start(g, &stance_st);
        objects::start(g, &objects_st);
        #[cfg(feature = "dev")]
        dev::start(g);
        persist::restore(g, &saved_clock);
        Ok(())
    });
    m.menu(Key::F4, menu);

    m.action("give_weapons", Key::F6, move |g| {
        if weapons.is_empty() {
            return Err(Error::InvalidArgument("no weapons configured: set `weapons` in viper.toml"));
        }
        let me = g.player()?;
        // The last weapon given is the one drawn, so give the first one last.
        for w in weapons.iter().rev() {
            me.give_weapon(*w, ammo)?;
        }
        Ok(())
    });

    m.action("clear_wanted", Key::F7, |g| g.player()?.clear_wanted_level());

    // Police field actions: the next step for whoever is in front of you (stop, cuff, escort, seat, book)
    // Traffic stop: Shift (lights on) pulls over the car you look at; B opens the traffic-stop menu

    m.action("body_swap_toggle", Key::F10, |g| body::toggle(g));

    m.action("invincible", Key::F9, |g| {
        let me = g.player()?;
        let on = !me.is_invincible()?;
        me.set_invincible(on)?;
        viper::log!("invincible: {}", if on { "on" } else { "off" });
        Ok(())
    });

    m.action("never_wanted", Key::F8, |g| {
        let on = g.max_wanted_level() != 0;
        spawnset::calm_cancel();
        // The engine's own Never wanted is the one that holds; SHVI's command only raced with it.
        g.player()?.never_wanted(on)?;
        viper::log!("never wanted: {}", if on { "on" } else { "off" });
        Ok(())
    });
}

/// Spawns `model` ahead of the player and seats them in it.
///
/// Always uses the game's vehicle cheat for a *visible* car, then claims it and seats. If you're
/// already in a car, that one is warped-out-of and deleted first so you aren't stuck mid-seat.
fn spawn(g: &Game<'_>, model: Model) -> Result<()> {
    // how it arrives: Vehicle > Spawn settings
    spawnset::spawn(g, model)
}

/// Whether the invincible-vehicle repair loop is running.
static NO_DENTS: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Invincible vehicles (Vehicle > Invincible vehicle, Spawn settings > Invincible): the damage-proof bits keep the
/// vehicle's health, but dents and scratches still drew (2026-12-05). So the game is also asked for no visible
/// damage and no breaking parts on the vehicle you're in (through SHVI), and while you sit in an invincible vehicle
/// it's repaired every second, so no dent can stay.
fn invincible_looks(g: &Game<'_>, on: bool) {
    let flag = if on { "b:0" } else { "b:1" };
    custom::call(g, "SET_VEHICLE_CAN_BE_VISIBLY_DAMAGED", flag);
    custom::call(g, "SET_VEHICLE_CAN_BREAK", flag);
    if on {
        invincible_repairs(g);
    }
}

/// Starts the once-a-second repair of the invincible vehicle you sit in (no-op while it already runs).
fn invincible_repairs(g: &Game<'_>) {
    if NO_DENTS.swap(true, core::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let mut idle = 0u32;
    g.every(1000, move |g| {
        let Ok(me) = g.player() else { return Ok(viper::Flow::Continue) };
        let mine = me.vehicle().ok().flatten();
        match mine.filter(|v| v.is_invincible().unwrap_or(false)) {
            Some(v) => {
                idle = 0;
                let _ = v.repair();
            }
            None => {
                idle += 1;
                // nobody in an invincible vehicle for 5 minutes: stop until one is made invincible again
                if idle > 300 {
                    NO_DENTS.store(false, core::sync::atomic::Ordering::Relaxed);
                    return Ok(viper::Flow::Stop);
                }
            }
        }
        Ok(viper::Flow::Continue)
    });
}

/// Writes a command file SHVI's trainer polls: `shvi	rainer_cmd.txt` beside the running game (the
/// folder VIper writes `viper.log` to, whichever package is running). `false` while an earlier command
/// is still waiting there. (A path fixed to `package-1.0.2.1` sent every command from the asset-port
/// package to a folder no game read, and its leftover file then refused all later ones: 2026-11-29 12:01.)
pub(crate) fn request_shvi_cmd(body: &[u8]) -> bool {
    use viper::__private::rt::sys::{self, File, WidePath};
    let dir = sys::exe_dir();
    if dir.is_empty() {
        return false;
    }
    let path = WidePath::join(&[&dir], r"shvi\trainer_cmd.txt");
    let Some(mut f) = File::create_new_exclusive(&path) else { return false };
    let ok = f.write(body);
    f.flush();
    ok
}

fn spawn_mandy(g: &Game<'_>) -> Result<()> {
    if request_shvi_cmd(b"settings.experimental on\r\nspawn.mandy\r\n") {
        say(g, "Asked SHVI to spawn friendly Mandy…");
        Ok(())
    } else {
        say(g, "Couldn't reach SHVI (is shvi_core loaded?)");
        Err(Error::Refused("SHVI spawn request failed"))
    }
}

fn revert_player_toggle(menu: &mut Menu, row: usize, on: bool) {
    revert_toggle(menu, PLAYER, row, on);
}

/// Puts a toggle row back after a refused change (the menu flips it before dispatch).
fn revert_toggle(menu: &mut Menu, page: u32, row: usize, on: bool) {
    if let Some(p) = menu.page_mut().filter(|p| p.id == page) {
        if let Some(entry) = p.rows.get_mut(row) {
            entry.kind = RowKind::Toggle(!on);
        }
    }
}

// Menu pages, and the rows of the fixed pages.
const MAIN: u32 = 0;
const SPAWN: u32 = 1;
const PLAYER: u32 = 2;
const VEHICLE: u32 = 3;
const WEAPONS: u32 = 4;
const WORLD: u32 = 5;
const WEATHER: u32 = 6;
const PEDS: u32 = 7;
const PLAYER_MODELS: u32 = 8;
const MONEY: u32 = 9;
const MONEY_AMOUNT: u32 = 10;
const TIME: u32 = 11;
const SPAWN_CLASSES: u32 = 12;
const PED_SCALE: u32 = 13;
const VEH_CUSTOM: u32 = 14;
// Customise sections (rows dispatch by label: they depend on the vehicle).
const CUST_PARTS: u32 = 24;
const CUST_SLOT: u32 = 25;
const CUST_PAINT: u32 = 26;
const CUST_PERF: u32 = 27;
const CUST_LIGHTS: u32 = 29;
const CUST_UNNAMED: u32 = 30;
/// Customise > Paint.
const CUST_BODY: u32 = 45;
/// Vehicle > Saved vehicles, and one saved vehicle.
const GARAGE: u32 = 43;
const GARAGE_ONE: u32 = 44;
/// Top-level "Cars" page (saved vehicles, plus staged test-package cars when `addon_cars` is on).
const CARS: u32 = 895;
const WEAPON_CATS: u32 = 17;
const WEAPON_LIST: u32 = 18;
const WEAPON_ONE: u32 = 19;
const WEAPON_PARTS: u32 = 20;
const LOADOUTS: u32 = 21;
const LOADOUT_SLOT: u32 = 22;
const CHAOS: u32 = 23;
const ANIMS: u32 = 31;
/// Set model > More characters (searchable).
const PLAYER_CAST: u32 = 40;
/// World > Chaos > Try an effect.
const CHAOS_FX: u32 = 41;
const MAIN_PLAYER: usize = 0;
/// the looks saved in the launcher
const MAIN_OUTFITS: usize = 1;
/// the bodies VicePeds registered (bodies.rs), and Stock body
const MAIN_BODIES: usize = 2;
const MAIN_VEHICLE: usize = 3;
const MAIN_WEAPONS: usize = 4;
const MAIN_SPOONER: usize = 5;
const MAIN_WORLD: usize = 6;
const MAIN_ANIMS: usize = 7;
const MAIN_CAMERA: usize = 8;
/// Extra (when the launcher installed Marketplace items), then Cars, then Police / Developer.
const MAIN_EXTRA: usize = 9;
fn main_cars_row() -> usize {
    MAIN_EXTRA + extra::shown() as usize
}
const PLAYER_STRIP: usize = 5;
const PLAYER_MODEL: usize = 6;
const PLAYER_SCALE: usize = 7;
const PLAYER_MONEY: usize = 8;
// Weapons page rows.
const W_INDIVIDUAL: usize = 0;
const W_LOADOUTS: usize = 1;
const W_GIVE_ALL: usize = 2;
const W_REMOVE_ALL: usize = 3;
const W_REFILL: usize = 4;
const W_INFINITE: usize = 5;
const W_NO_RELOAD: usize = 6;
// One weapon's page rows (Attachments and Tints & Camo follow when the gun has any).
const W1_EQUIP: usize = 0;
const W1_REMOVE: usize = 1;
const W1_MAX_AMMO: usize = 2;
const PARTS_ROW: &str = "Attachments";
const FINISHES_ROW: &str = "Tints & Camo";
// A loadout slot's rows.
const L_EQUIP: usize = 0;
const L_SAVE: usize = 1;
const L_CLEAR: usize = 2;
/// Set model rows before the characters: restore.
const MODELS_FIRST: usize = 1;
const WORLD_TELEPORT: usize = 0;
const WORLD_TIME: usize = 1;
const WORLD_FREEZE: usize = 2;
const WORLD_WEATHER: usize = 3;
const WORLD_SLOW: usize = 4;
const WORLD_CLEAR: usize = 5;
const WORLD_TRAFFIC: usize = 6;
const WORLD_CHAOS: usize = 7;
/// World > Traffic density steps (moving and parked vehicles); 1x hands the game its own amount back.
const TRAFFIC_STEPS: [f32; 13] = [0.0, 0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 2.0, 2.25, 2.5, 2.75, 3.0];
const TRAFFIC_DEFAULT: usize = 4;
/// The Traffic density step in use (an index into `TRAFFIC_STEPS`).
static TRAFFIC: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(TRAFFIC_DEFAULT);

/// "1x", "0.25x", "2.5x".
fn traffic_label(i: usize) -> String {
    let d = TRAFFIC_STEPS[i];
    let s = alloc::format!("{d:.2}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    alloc::format!("{s}x")
}

/// Applies a Traffic density step to moving and parked vehicles.
fn set_traffic(g: &Game<'_>, i: usize) -> Result<()> {
    let d = (i != TRAFFIC_DEFAULT).then_some(TRAFFIC_STEPS[i]);
    g.set_traffic_density(d)?;
    g.set_parked_vehicle_density(d)
}
// Chaos page rows.
const X_ON: usize = 0;
const X_INTERVAL: usize = 1;
const X_TWITCH: usize = 2;
const X_NOW: usize = 3;
const X_TRY: usize = 4;
// Time page rows.
const T_PRESET: usize = 0;
const T_HOUR: usize = 1;
const T_MINUTE: usize = 2;
const T_FREEZE: usize = 3;
const T_SPEED: usize = 4;
const T_SYNC: usize = 5;
/// Enter on the minute row jumps this many minutes.
const MINUTE_JUMP: i32 = 15;
/// The slow-motion scale.
const SLOW: f32 = 0.3;
/// The radius "Clear area" clears, in metres.
const CLEAR_RADIUS: f32 = 60.0;
// Vehicle page rows dispatch by label (the in-vehicle rows come and go).
/// The speed "Boost" sends the vehicle forward at, in m/s (about 180 km/h).
const BOOST_SPEED: f32 = 50.0;
const PLAYER_HEAL: usize = 0;
const PLAYER_INVINCIBLE: usize = 1;
const PLAYER_STAMINA: usize = 2;
const PLAYER_RUN: usize = 3;
const PLAYER_NEVER_WANTED: usize = 4;
/// The sprint multiplier of "Fast run".
const FAST_RUN: f32 = 1.5;
// Money page rows.
const M_EXACT: usize = 0;
const M_UNDO: usize = 1;
const M_STEPS: usize = 2;
/// Money page quick changes, from row [`M_STEPS`].
const MONEY_STEPS: [i64; 5] = [1_000, 10_000, 100_000, -1_000, -10_000];
// Spawn class page sentinels.
const ALL_CLASSES: u8 = 254;

/// The trainer menu: a vehicle picker and the player's abilities.
#[derive(Default)]
struct TrainerMenu {
    character: character::Shared,
    /// Remove clothing: the outfit saved for each stripped ped (that ped's only).
    clothing: clothing::Shared,
    /// Outfits: the looks saved in the launcher.
    outfits: outfits::Shared,
    /// The `cast_data::CAST` entries the More characters page lists, in row order.
    cast_shown: Vec<usize>,
    /// The search text typed on the More characters page.
    cast_filter: String,
    /// The player ped (address, model, stripped) the Player page was drawn for: redrawn on change.
    player_sig: (usize, u64, bool),
    /// Every vehicle model, read when the picker first opens.
    vehicles: Vec<VehicleModel>,
    /// The class of each of `vehicles`.
    classes: Vec<u8>,
    /// The class each row of the class page opens.
    class_rows: Vec<u8>,
    /// The vehicles of the class being browsed, in display order.
    class_vehicles: Vec<VehicleModel>,
    /// The models on the picker page, in row order.
    listed: Vec<Model>,
    /// Every weapon the player could carry, with its category, read when Weapons first opens.
    arsenal_all: Vec<(WeaponModel, usize)>,
    /// The category each row of the Individual Weapons page opens.
    cat_rows: Vec<usize>,
    chaos: chaos::Shared,
    anims: anims::Shared,
    /// The weapons of the category being browsed, in row order.
    weapon_listed: Vec<(Weapon, String)>,
    /// The weapon whose page is open.
    weapon_open: Option<(Weapon, String)>,
    /// The parts on the parts page after its status row.
    parts_listed: Vec<(u32, String)>,
    /// Whether the parts page shows finishes (tints, camo) rather than attachments.
    parts_finishes: bool,
    arsenal: arsenal::Shared,
    loadout_open: usize,
    /// The weather types on the weather page after "Natural", in row order.
    weathers: Vec<u32>,
    money: money::Shared,
    money_typed: String,
    clock: clock::Shared,
    /// The preset the Preset row shows.
    preset: usize,
    scale: scale::Shared,
    custom: Option<custom::Session>,
    custom_st: custom::Shared,
    /// Mod shop > Stance (ride height, camber, track width): kept on by a task, so shared with it.
    stance: stance::Shared,
    /// Objects > Custom Objects runtime & placement mode.
    objects: objects::Shared,
    /// The part slot whose page is open, and whether it is an unnamed group.
    slot_open: usize,
    slot_unnamed: bool,
    /// The saved vehicle whose page is open.
    garage_open: Option<garage::Saved>,
    /// Which list page (`GARAGE` or `CARS`) opened `GARAGE_ONE`, so Delete refreshes it on back.
    garage_return: u32,
    /// Bumped when the saved vehicles change, to redraw their page.
    garage_version: u32,
    /// What the last save said, shown on the Vehicle page.
    garage_status: String,
    /// The page and status version the menu last drew, to redraw after a timer's change.
    shown: (u32, u32),
}

/// The player ped as the Player page shows it: address, model, and whether it is stripped.
fn player_sig(g: &Game<'_>, clothing: &clothing::Shared) -> (usize, u64, bool) {
    let Ok(me) = g.player() else { return (0, 0, false) };
    let model = me.model().map_or(0, |m| m.hash());
    (me.address(), model, clothing::is_stripped(g, clothing))
}

/// Logs `msg` and plays the menu select sound — no on-screen notify card.
fn say(g: &Game<'_>, msg: &str) {
    viper::log!("{msg}");
    let _ = audio::play_frontend(g, MENU_SOUNDS, SOUND_OK);
}

impl TrainerMenu {
    /// Fills the picker with the vehicles of the class being browsed that match `query`.
    fn list(&mut self, query: &str) -> Vec<Row> {
        let found = catalog::search(&self.class_vehicles, query);
        self.listed = found.iter().map(|v| v.model).collect();
        found
            .into_iter()
            .map(|v| {
                let name = if v.name.is_empty() { v.label() } else { v.name.clone() };
                Row::action(name).detail(v.make.clone())
            })
            .collect()
    }

    fn load_vehicles(&mut self, g: &Game<'_>) {
        if !self.vehicles.is_empty() {
            return;
        }
        self.vehicles = g.vehicle_models();
        self.classes = self.vehicles.iter().map(|v| logic::vehicle_class(v.name_hash, v.name_label)).collect();
        let unknown = self.classes.iter().filter(|&&c| c == UNKNOWN_CLASS).count();
        viper::log!("vehicle classes: {} of {} vehicles classified ({unknown} unknown)", self.vehicles.len() - unknown, self.vehicles.len());
    }

    /// The class page: all vehicles, then each class the game's metadata has, with counts.
    fn class_page(&mut self, g: &Game<'_>) -> Page {
        self.load_vehicles(g);
        let mut rows = alloc::vec![
            Row::submenu("Spawn settings").description("Sit in it, delete or keep the previous vehicle, engine, invincible, clean."),
            Row::submenu("All vehicles").detail(alloc::format!("{}", self.vehicles.len())),
        ];
        self.class_rows = alloc::vec![ALL_CLASSES];
        let mut order: Vec<u8> = gen_data::CLASSES.iter().map(|c| c.0).collect();
        order.push(UNKNOWN_CLASS);
        for c in order {
            let n = self.classes.iter().filter(|&&k| k == c).count();
            if n > 0 {
                rows.push(Row::submenu(logic::class_name(c)).detail(alloc::format!("{n}")));
                self.class_rows.push(c);
            }
        }
        Page::new(SPAWN_CLASSES, "Vehicle spawner", rows)
    }

    fn open_class(&mut self, row: usize) -> Option<Page> {
        let class = *self.class_rows.get(row)?;
        let mut list: Vec<VehicleModel> = if class == ALL_CLASSES {
            self.vehicles.clone()
        } else {
            self.vehicles.iter().zip(&self.classes).filter(|(_, &c)| c == class).map(|(v, _)| v.clone()).collect()
        };
        if class != ALL_CLASSES {
            list.sort_by(|a, b| {
                let key = |v: &VehicleModel| (v.name.is_empty(), v.name.to_lowercase(), v.make.to_lowercase());
                key(a).cmp(&key(b))
            });
        }
        self.class_vehicles = list;
        let title = if class == ALL_CLASSES { "All vehicles" } else { logic::class_name(class) };
        let rows = self.list("");
        Some(Page::new(SPAWN, title, rows).with_search())
    }

    /// Friendly name for the active player model (Lucia / Jason / Mandy / a named ped), else "Player".
    fn character_label(&self, g: &Game<'_>) -> String {
        let Ok(model) = g.player().and_then(|me| me.model()) else {
            return String::from("Player");
        };
        character::CHARACTERS
            .iter()
            .find(|c| model == Model::from_hash(c.1))
            .map(|c| String::from(c.0))
            .or_else(|| character::cast_name(&self.character, model).map(String::from))
            .unwrap_or_else(|| String::from("Player"))
    }

    /// The player page, showing what is on now.
    fn player_page(&self, g: &Game<'_>) -> Result<Page> {
        let me = g.player()?;
        let never_wanted = g.max_wanted_level() == 0;
        let who = self.character_label(g);
        let pct = (self.scale.borrow().scale * 100.0 + 0.5) as u32;
        Ok(Page::new(
            PLAYER,
            who,
            alloc::vec![
                Row::action("Heal").description("Full health; gets you up if you're down."),
                Row::toggle("Invincible", me.is_invincible()?).description("You take no damage from anything."),
                Row::toggle("Infinite stamina", me.has_infinite_stamina()?).description("Sprint and swim without tiring."),
                Row::toggle("Fast run", me.run_speed() > 1.0).description("Sprint half again as fast."),
                Row::toggle("Never wanted", never_wanted)
                    .description("Clears stars, blocks new wanted level, police ignore crimes."),
                Row::toggle("Remove clothing", clothing::is_stripped(g, &self.clothing))
                    .description("On: strip after saving what you wear. Off: put that outfit back."),
                Row::submenu("Set model").description("Play as Jason, Lucia or Mandy."),
                Row::submenu("Ped scale").detail(alloc::format!("{pct}%")).description("Experimental: draw your character smaller or bigger."),
                Row::submenu("Set money").description("Add, take or set your money (cash and bank items)."),
            ],
        ))
    }

    /// The Set model rows: restore, then the characters.
    fn model_rows(&self, g: &Game<'_>) -> Vec<Row> {
        let now = self.character_label(g);
        let mut rows = alloc::vec![Row::action("Restore original character").description("Back to the character you started as.")];
        rows.extend(character::CHARACTERS.iter().map(|c| {
            Row::action(c.0).detail(if c.0 == now { "current" } else { "" }).description("Brought to you, then you take control. Outside cutscenes.")
        }));
        rows.push(Row::submenu("More characters").description("Hundreds of story and side characters. Type a name to search (Shift+W / Shift+S for W and S)."));
        rows
    }

    /// The More characters rows for `filter`: the entries are remembered in `cast_shown`.
    fn cast_rows(&mut self, g: &Game<'_>, filter: &str) -> Vec<Row> {
        self.cast_shown = character::cast_list(g, &self.character, filter);
        if self.cast_shown.is_empty() {
            return alloc::vec![Row::action("No characters match").description("Try another name.")];
        }
        self.cast_shown
            .iter()
            .map(|&i| {
                let (_, name, model, _) = cast_data::CAST[i];
                Row::action(name).description(alloc::format!("{model}. Type to search (Shift+W/S for W, S); Backspace erases."))
            })
            .collect()
    }

    fn scale_rows(&self) -> Vec<Row> {
        let s = self.scale.borrow();
        let rows: Vec<Row> = scale::CHOICES
            .iter()
            .map(|&(name, f)| Row::action(name).detail(if (s.scale - f).abs() < 1e-3 { "current" } else { "" }))
            .collect();
        rows
    }

    fn money_rows(&self, g: &Game<'_>) -> Vec<Row> {
        let now = money::read(g).ok();
        let st = self.money.borrow();
        let mut rows = alloc::vec![
            Row::submenu("Set exact amount").detail(now.map(dollars).unwrap_or_default()).description("Type a whole-dollar amount, 0 to $1,000,000."),
            Row::action("Undo last change")
                .detail(st.undo_to.map(dollars).unwrap_or_default())
                .description("Puts the money back to what it was before the last change."),
        ];
        for d in MONEY_STEPS {
            let label = if d > 0 { alloc::format!("Add {}", dollars(d as u32)) } else { alloc::format!("Take {}", dollars((-d) as u32)) };
            rows.push(Row::action(label));
        }
        rows
    }

    fn money_amount_rows(&self, g: &Game<'_>) -> Vec<Row> {
        let now = money::read(g).map(dollars).unwrap_or_default();
        let typed = logic::parse_amount(&self.money_typed);
        let label = match &typed {
            Ok(n) => alloc::format!("Set money to {}", dollars(*n)),
            Err(_) => String::from("Set money"),
        };
        let help = match typed {
            Ok(_) => String::from("Enter sets it."),
            Err(why) => alloc::format!("{why}. Type digits: 25000 or 25,000, up to $1,000,000."),
        };
        alloc::vec![Row::action(label).detail(now).description(help)]
    }

    /// Starts a money change to `target`; the status row reports how it went.
    fn set_money(&mut self, g: &Game<'_>, target: u32) {
        let _ = money::set(g, &self.money, target);
    }

    /// The time page: six rows that change the game clock as soon as they are moved.
    fn time_rows(&self, g: &Game<'_>) -> Vec<Row> {
        let now = g.clock_seconds();
        let c = self.clock.borrow();
        let (preset, at) = TIME_PRESETS[self.preset];
        alloc::vec![
            Row::value(alloc::format!("Preset: {preset}"), hhmm(at)).description("Left / Right picks a time of day; it applies at once."),
            Row::value("Hour", alloc::format!("{:02}", now / 3600)).description("Left / Right: one hour."),
            Row::value("Minute", alloc::format!("{:02}", now / 60 % 60)).description("Left / Right: one minute. Enter: 15 minutes."),
            Row::toggle("Freeze time", c.frozen).description("Stops the clock where it is."),
            Row::value("Time speed", TIME_SPEEDS[c.speed].0).description("How fast days pass, against the game's own speed."),
            Row::toggle("Sync with real-world time", c.sync).description("The game clock follows your PC's clock."),
        ]
    }

    /// Sets the clock to `seconds` of the day; a manual change ends real-world sync.
    fn set_time(&mut self, g: &Game<'_>, seconds: u32) {
        if self.clock.borrow().sync {
            self.clock.borrow_mut().sync = false;
            clock::update(g, &self.clock);
        }
        g.set_clock_seconds(seconds);
        viper::log!("time: set {} (reads {})", hhmm(seconds), hhmm(g.clock_seconds()));
        persist::save_clock(g, &self.clock);
    }

    fn load_arsenal(&mut self, g: &Game<'_>) {
        if self.arsenal_all.is_empty() {
            self.arsenal_all = arsenal::load(g);
            viper::log!("weapons: {} weapons in {} categories", self.arsenal_all.len(), WEAPON_CATEGORIES.len());
        }
    }

    fn weapons_rows(&self, g: &Game<'_>) -> Vec<Row> {
        let infinite = g.player().map(|p| p.has_infinite_ammo()).unwrap_or(false);
        alloc::vec![
            Row::submenu("Individual Weapons").description("Weapons by category: give, remove, ammo, attachments."),
            Row::submenu("Saved Loadouts").description("Save the weapons you carry, and equip them again later."),
            Row::action("Give All Weapons").description("Every weapon you can carry, with full ammo."),
            Row::action("Remove All Weapons"),
            Row::action("Refill All Ammo").description("Full ammo and clips for every weapon you carry."),
            Row::toggle("Infinite Ammo", infinite).description("Shots use no ammo; reserve never runs out."),
            Row::toggle("No Reload", arsenal::no_reload_on(&self.arsenal)).description("Keeps the clip in your hand full from your reserve."),
        ]
    }

    /// The categories that have weapons, with their counts; `cat_rows` maps each row to its category.
    fn weapon_category_rows(&mut self) -> Vec<Row> {
        self.cat_rows.clear();
        let mut rows = Vec::new();
        for (i, name) in WEAPON_CATEGORIES.iter().enumerate() {
            let n = self.arsenal_all.iter().filter(|(_, c)| *c == i).count();
            if n > 0 {
                self.cat_rows.push(i);
                rows.push(Row::submenu(*name).detail(alloc::format!("{n}")));
            }
        }
        rows
    }

    fn open_weapon_category(&mut self, g: &Game<'_>, cat: usize) -> Page {
        self.weapon_listed = self.arsenal_all.iter().filter(|(_, c)| *c == cat).map(|(w, _)| (w.weapon, w.label())).collect();
        Page::new(WEAPON_LIST, WEAPON_CATEGORIES[cat], self.weapon_list_rows(g))
    }

    fn weapon_list_rows(&self, g: &Game<'_>) -> Vec<Row> {
        let me = g.player().ok();
        self.weapon_listed
            .iter()
            .map(|(w, name)| {
                let have = me.as_ref().is_some_and(|p| p.has_weapon(*w).unwrap_or(false));
                Row::submenu(name.clone()).detail(if have { "owned" } else { "" })
            })
            .collect()
    }

    fn weapon_rows(&self, g: &Game<'_>) -> Vec<Row> {
        let Some((w, _)) = self.weapon_open else { return Vec::new() };
        let me = g.player().ok();
        let have = me.as_ref().is_some_and(|p| p.has_weapon(w).unwrap_or(false));
        let ammo = me.as_ref().and_then(|p| Some((p.ammo(w).ok()?, p.max_ammo(w).ok()?)));
        let carried = match (have, ammo) {
            (false, _) => String::new(),
            (true, Some((a, m))) if m > 0 => alloc::format!("{a} / {m}"),
            (true, _) => String::from("carried"),
        };
        let parts = arsenal::parts(g, w, false).len();
        let finishes = arsenal::parts(g, w, true).len();
        let mut rows = alloc::vec![
            Row::action("Equip / Give Weapon").detail(carried).description("Gives it if needed, fills the ammo and puts it in your hands."),
            Row::action("Remove Weapon"),
            Row::action("Max Ammo"),
        ];
        if parts > 0 {
            rows.push(Row::submenu(PARTS_ROW).detail(alloc::format!("{parts}")).description("Experimental: weapon parts the game has for this gun."));
        }
        if finishes > 0 {
            rows.push(Row::submenu(FINISHES_ROW).detail(alloc::format!("{finishes}")).description("Experimental: finishes the game has for this gun."));
        }
        rows
    }

    fn parts_rows(&mut self, g: &Game<'_>) -> Vec<Row> {
        let Some((w, _)) = self.weapon_open else { return Vec::new() };
        self.parts_listed = arsenal::parts(g, w, self.parts_finishes);
        let me = g.player().ok();
        let mut rows = Vec::new();
        for (h, name) in &self.parts_listed {
            let n = me.as_ref().and_then(|p| p.item_count(viper::Item::from_hash(*h)).ok()).unwrap_or(0);
            rows.push(Row::action(name.clone()).detail(if n > 0 { "have" } else { "" }).description(
                "Enter adds it, again takes it out. It goes into your inventory like a pickup; the game decides if it goes on the gun.",
            ));
        }
        rows
    }

    fn loadouts_rows(&self, g: &Game<'_>) -> Vec<Row> {
        (0..arsenal::LOADOUTS)
            .map(|i| {
                let n = arsenal::loadout(g, i).len();
                Row::submenu(alloc::format!("Loadout {}", i + 1)).detail(if n == 0 { String::from("empty") } else { alloc::format!("{n} weapons") })
            })
            .collect()
    }

    fn loadout_rows(&self, g: &Game<'_>) -> Vec<Row> {
        let n = arsenal::loadout(g, self.loadout_open).len();
        alloc::vec![
            Row::action("Equip This Loadout").detail(if n == 0 { String::from("empty") } else { alloc::format!("{n} weapons") }).description("Swaps your weapons for the saved ones."),
            Row::action("Save Current Weapons Here").description("Saves what you carry, with its ammo."),
            Row::action("Clear"),
        ]
    }

    /// Display name of a vehicle from the catalog.
    fn vehicle_name(&mut self, g: &Game<'_>, v: &viper::Vehicle<'_>) -> String {
        self.load_vehicles(g);
        let Ok(model) = v.model() else { return String::from("Vehicle") };
        self.vehicles.iter().find(|m| m.model == model).map_or_else(|| String::from("Vehicle"), |m| m.label())
    }

    /// Opens (or reopens) the customisation session on the vehicle the player is in.
    fn open_custom(&mut self, g: &Game<'_>) {
        let me = g.player();
        let v = match me.as_ref().map(|p| p.vehicle()) {
            Ok(Ok(Some(v))) => v,
            _ => {
                self.custom = None;
                custom::status(&self.custom_st, String::from("Get in a vehicle first"));
                return;
            }
        };
        let name = self.vehicle_name(g, &v);
        match custom::open(g, &v, name, self.custom.take()) {
            Ok(s) => {
                self.custom = Some(s);
                custom::status(&self.custom_st, String::from("Ready"));
            }
            Err(e) => custom::status(&self.custom_st, alloc::format!("Can't read this vehicle: {e}")),
        }
    }

    /// Runs a Body paint change on the vehicle you're in (reopening the session if it's another car).
    fn body_paint(
        &mut self,
        g: &Game<'_>,
        f: impl FnOnce(&Game<'_>, &mut custom::Session, &viper::Vehicle<'_>) -> Option<String>,
    ) -> Option<String> {
        let me = g.player().ok()?;
        let Ok(Some(v)) = me.vehicle() else { return Some(String::from("Get in a vehicle first")) };
        if self.custom.as_ref().map_or(true, |s| s.vehicle != v.address()) {
            self.open_custom(g);
        }
        let sess = self.custom.as_mut()?;
        f(g, sess, &v)
    }

    /// The Customise page: its sections.
    fn custom_rows(&self, _g: &Game<'_>) -> Vec<Row> {
        let slots = self.custom.as_ref().map_or(0, |s| s.slots.len());
        let unnamed = self.custom.as_ref().map_or(0, |s| s.unnamed.len());
        let mut rows = alloc::vec![Row::submenu("Paint")
            .description("Repaints the car: a colour from the list or your own red / green / blue.")];
        if slots > 0 {
            rows.push(Row::submenu("Parts").detail(alloc::format!("{slots}")).description(
                "Wheels, tyres, brakes, body parts and the other parts this car takes.",
            ));
        }
        if unnamed > 0 {
            rows.push(Row::submenu("Unnamed parts").detail(alloc::format!("{unnamed}")).description(
                "Parts the game gives no names for, listed as options. Fitting one can change the body; Reset to stock puts it right.",
            ));
        }
        rows.extend([
            Row::submenu("Performance").description("Engine power and top speed."),
            Row::action("Reset to stock").description("Swaps this car for a fresh one of the same model, with every part stock. You stay in it."),
        ]);
        rows
    }

    /// The rows of a Customise section.
    fn cust_rows(&self, g: &Game<'_>, id: u32) -> Vec<Row> {
        let Some(sess) = self.custom.as_ref() else { return Vec::new() };
        let st = &sess.set;
        let me = g.player().ok();
        let v = me.as_ref().and_then(|p| p.vehicle().ok().flatten());
        match id {
            CUST_PARTS => sess.slots.iter().map(|sl| Row::submenu(sl.label.clone()).detail(alloc::format!("{}", sl.items.len()))).collect(),
            CUST_UNNAMED => sess.unnamed.iter().map(|sl| Row::submenu(sl.label.clone())).collect(),
            CUST_SLOT => (if self.slot_unnamed { &sess.unnamed } else { &sess.slots })
                .get(self.slot_open)
                .map(|sl| sl.items.iter().map(|(_, n)| Row::action(n.clone()).description("Enter fits it; it replaces this slot's part.")).collect())
                .unwrap_or_default(),
            CUST_PAINT => {
                alloc::vec![
                    Row::value("Dirt", custom::DIRT[st.dirt].0).description("Left / Right."),
                    Row::value("Mud", custom::LEVELS[st.mud].0).description("Left / Right."),
                    Row::value("Wet", custom::LEVELS[st.wet].0).description("Left / Right."),
                    Row::action("Wash").description("Clean: no dirt, mud or decals."),
                ]
            }
            CUST_BODY => {
                let now = v
                    .as_ref()
                    .and_then(|v| v.item_in_slot(viper::paint::PAINT_SLOT_PRIMARY).ok().flatten())
                    .and_then(|item| g.paint_colour(item));
                let orig = sess.original_paint.and_then(|item| g.paint_colour(item));
                let variation = v.as_ref().and_then(|v| v.paint_variation().ok()).filter(|x| x.1 > 0);
                let mut rows = alloc::vec![Row::value(
                    "Colour scheme",
                    variation.map_or_else(|| String::from("none"), |(i, n)| alloc::format!("{} / {n}", u16::from(i) + 1)),
                )
                .description("Left / Right: the model's own colour schemes, as the game paints them.")];
                rows.push(Row::action("Original paint")
                    .detail(orig.map_or_else(|| String::from("unknown"), custom::hex))
                    .description(alloc::format!(
                        "The paint this car had when you opened Customise. Now: {}.",
                        now.map_or_else(|| String::from("unknown"), custom::hex)
                    )));
                rows.extend(custom::PAINTS.iter().map(|(name, c)| Row::action(*name).detail(custom::hex(*c)).description("Enter paints the car this colour.")));
                for (i, l) in ["Custom red", "Custom green", "Custom blue"].iter().enumerate() {
                    rows.push(Row::value(*l, alloc::format!("{}", st.rgb[i])).description("Left / Right sets the value; Apply custom colour paints the car."));
                }
                rows.push(Row::action("Apply custom colour").detail(custom::hex(st.rgb)).description("Paints the car the custom red / green / blue."));
                rows
            }
            CUST_PERF => alloc::vec![
                Row::value("Engine power", custom::POWER[st.power].0).description("Left / Right: more power from the engine."),
                Row::value("Top speed", custom::SPEED[st.speed].0).description("Left / Right: raises the top speed."),
            ],
            CUST_LIGHTS => alloc::vec![
                Row::value("Headlights", custom::LIGHTS[st.lights].0).description("Left / Right."),
                Row::toggle("Full beam", st.full_beam),
                Row::toggle("Interior light", st.interior),
                Row::toggle("Hazard lights", st.hazards),
                Row::toggle("Alarm", st.alarm),
                Row::action("Open all doors"),
                Row::action("Close all doors"),
                Row::action("Remove windows"),
            ],
            _ => Vec::new(),
        }
    }

    /// What the page's last action reported, shown as the selected row's description.
    fn status_of(&self, id: u32) -> String {
        match id {
            MONEY | MONEY_AMOUNT => self.money.borrow().status.clone(),
            PLAYER_MODELS | PLAYER_CAST => self.character.borrow().status.clone(),
            PED_SCALE => self.scale.borrow().status.clone(),
            VEH_CUSTOM | CUST_PARTS | CUST_SLOT | CUST_PAINT | CUST_PERF | CUST_LIGHTS | CUST_UNNAMED | CUST_BODY => {
                self.custom_st.borrow().status.clone()
            }
            WEAPONS | WEAPON_LIST | WEAPON_ONE | WEAPON_PARTS | LOADOUTS | LOADOUT_SLOT => self.arsenal.borrow().status.clone(),
            CHAOS | CHAOS_FX => self.chaos.borrow().status.clone(),
            ANIMS => self.anims.borrow().status.clone(),
            stance::PAGE => self.stance.borrow().status.clone(),
            VEHICLE | GARAGE | CARS => self.garage_status.clone(),
            _ => String::new(),
        }
    }

    /// Redraws the page on screen when what it shows changed.
    fn refresh(&mut self, g: &Game<'_>, menu: &mut Menu) {
        let Some((id, sel)) = menu.page().map(|p| (p.id, p.selected())) else { return };
        if id == PLAYER {
            // The title and toggles follow the real player ped: a switch made from Set model (or by
            // the game) while this page waited underneath left it naming the old character.
            let sig = player_sig(g, &self.clothing);
            if sig != self.player_sig {
                self.player_sig = sig;
                if let (Ok(fresh), Some(p)) = (self.player_page(g), menu.page_mut()) {
                    p.title = fresh.title;
                    p.set_rows(fresh.rows);
                }
            }
            return;
        }
        let version = match id {
            MONEY | MONEY_AMOUNT => self.money.borrow().version,
            PLAYER_MODELS | PLAYER_CAST => self.character.borrow().version,
            PED_SCALE => self.scale.borrow().version,
            VEH_CUSTOM | CUST_PARTS | CUST_SLOT | CUST_PAINT | CUST_PERF | CUST_LIGHTS | CUST_UNNAMED | CUST_BODY => {
                self.custom_st.borrow().version
            }
            WEAPONS | WEAPON_LIST | WEAPON_ONE | WEAPON_PARTS | LOADOUTS | LOADOUT_SLOT => self.arsenal.borrow().version,
            CHAOS | CHAOS_FX => self.chaos.borrow().version,
            ANIMS => self.anims.borrow().version,
            stance::PAGE => self.stance.borrow().version,
            outfits::PAGE | bodies::PAGE => self.outfits.borrow().version,
            MAIN => self.garage_version,
            VEHICLE => with_vehicle(g, |v| Ok(v.address() as u32)).map_or(0, |a| a | 1) ^ self.garage_version.wrapping_shl(1),
            GARAGE | CARS => self.garage_version,
            TIME => g.clock_seconds() / 60,
            _ => return,
        };
        if self.shown == (id, version) {
            return;
        }
        // A page just opened was built fresh: nothing to report on it yet.
        let first = self.shown.0 != id;
        self.shown = (id, version);
        if first {
            return;
        }
        let mut rows = match id {
            MONEY => self.money_rows(g),
            MONEY_AMOUNT => self.money_amount_rows(g),
            PLAYER_MODELS => self.model_rows(g),
            PLAYER_CAST => {
                let filter = self.cast_filter.clone();
                self.cast_rows(g, &filter)
            }
            PED_SCALE => self.scale_rows(),
            VEH_CUSTOM => self.custom_rows(g),
            CUST_PARTS | CUST_SLOT | CUST_PAINT | CUST_PERF | CUST_LIGHTS | CUST_UNNAMED | CUST_BODY => self.cust_rows(g, id),
            MAIN => self.main_rows(g),
            GARAGE => self.garage_rows(g),
            CARS => self.cars_rows(g),
            stance::PAGE => stance::rows(&self.stance),
            outfits::PAGE => outfits::rows(g, &self.outfits),
            bodies::PAGE => bodies::rows(g, &self.outfits),
            TIME => self.time_rows(g),
            WEAPONS => self.weapons_rows(g),
            WEAPON_LIST => self.weapon_list_rows(g),
            LOADOUTS => self.loadouts_rows(g),
            WEAPON_ONE => self.weapon_rows(g),
            WEAPON_PARTS => self.parts_rows(g),
            LOADOUT_SLOT => self.loadout_rows(g),
            CHAOS => self.chaos_rows(),
            CHAOS_FX => self.chaos_fx_rows(g),
            ANIMS => self.anim_rows(),
            VEHICLE => self.vehicle_page(g).rows,
            _ => return,
        };
        let status = self.status_of(id);
        if !status.is_empty() {
            if let Some(r) = rows.get_mut(sel) {
                r.description = status;
            }
        }
        if let Some(p) = menu.page_mut() {
            p.set_rows(rows);
        }
    }

    fn anim_rows(&self) -> Vec<Row> {
        let st = self.anims.borrow();
        let mut rows: Vec<Row> = anims::CLIPS
            .iter()
            .enumerate()
            .skip(anims::first())
            .map(|(i, c)| {
                let r = Row::action(c.label).description(c.note);
                if st.current == Some(i) { r.detail("playing") } else { r }
            })
            .collect();
        rows.push(Row::toggle("Loop", st.looping).description("Start the clip again whenever it ends."));
        rows.push(Row::action("Stop").description("Stops the clip and the loop."));
        rows
    }

    fn chaos_rows(&self) -> Vec<Row> {
        let c = self.chaos.borrow();
        let channel = match (c.channel.as_deref(), c.twitch_live()) {
            (Some(ch), true) => alloc::format!("#{ch} live"),
            (Some(ch), false) => alloc::format!("#{ch}"),
            (None, _) => String::new(),
        };
        alloc::vec![
            Row::toggle("Chaos mode", c.on).description("A random effect hits you or the world every few seconds."),
            Row::value("Effect every", alloc::format!("{} s", chaos::INTERVALS[c.interval])).description("Left / Right: how often (and how long a chat vote lasts)."),
            Row::toggle("Chat voting", c.twitch).detail(channel).description(
                "Your chat picks the next effect: viewers type 1, 2 or 3. Twitch: twitch_channel in viper.toml. Kick and Rumble: set them in the FurrVI launcher.",
            ),
            Row::action("Trigger an effect now"),
            Row::submenu("Try an effect").description("Run any one effect now, to see it work (it says when it can't run here)."),
        ]
    }

    /// World > Chaos > Try an effect: every effect, marked when it can't run right now.
    fn chaos_fx_rows(&self, g: &Game<'_>) -> Vec<Row> {
        chaos::EFFECTS
            .iter()
            .enumerate()
            .map(|(i, e)| Row::action(e.name).detail(if chaos::ready(g, &self.chaos, i) { "" } else { "not now" }))
            .collect()
    }
}

/// Runs `f` on the vehicle the player is in.
fn with_vehicle<T>(g: &Game<'_>, f: impl FnOnce(&viper::Vehicle<'_>) -> Result<T>) -> Result<T> {
    let me = g.player()?;
    let v = me.vehicle()?.ok_or(Error::Refused("you're not in a vehicle"))?;
    f(&v)
}

impl TrainerMenu {
    /// The vehicle page (laid out like Menyoo's): spawner and saved vehicles, then, while you're in a vehicle, its
    /// sections and the one-press options. Each option is in one place only.
    fn vehicle_page(&self, g: &Game<'_>) -> Page {
        let saved = garage::list(g).len();
        let mut rows = alloc::vec![
            Row::submenu("Vehicle spawner").description("Spawn settings, then every vehicle by class, with search."),
                Row::submenu("Saved vehicles").detail(alloc::format!("{saved}")).description("Save the car you're in, or spawn a saved one again: same model, parts and paint."),
        ];
        let me = g.player().ok();
        if let Some(v) = me.as_ref().and_then(|p| p.vehicle().ok().flatten()) {
            let set = self.custom.as_ref().filter(|s| s.vehicle == v.address()).map(|s| s.set.clone()).unwrap_or_default();
            let invincible = v.is_invincible().unwrap_or(false);
            let bulletproof = v.tyres_can_burst().is_ok_and(|c| !c);
            rows.extend([
                Row::submenu("Customise").description("Paint, parts, performance, reset to stock."),
                Row::submenu("Lights & doors").description("Headlights, full beam, hazards, neons, alarm, doors, windows."),
                Row::submenu("Condition").description("Dirt, mud, wet, wash."),
                Row::action("Repair & clean").description("Fixes the body, engine and burst tyres, and washes it."),
                Row::action("Register vehicle").description(
                    "Makes this car yours: clears its stolen mark (what police track), marks it owned by you, and it no longer raises your wanted level.",
                ),
                Row::action("Flip upright").description("Puts it back on its wheels."),
                Row::action("Boost").description("Shoots it forward."),
                Row::toggle("Invincible", invincible).description("The vehicle you're in takes no damage."),
                Row::toggle("Bulletproof tyres", bulletproof).description("Tyres can't burst."),
                Row::toggle("Strong body", set.strong).description("Tougher body and axles."),
                Row::toggle("No visible damage", set.no_damage).description("Dents and scratches don't show."),
                Row::toggle("Unbreakable lights", set.tough_lights),
            ]);
        }
        Page::new(VEHICLE, "Vehicle", rows)
    }

    /// Vehicle > Saved vehicles.
    fn garage_rows(&self, g: &Game<'_>) -> Vec<Row> {
        let saved = garage::list(g);
        let mut rows = alloc::vec![Row::action("Save current vehicle").description(
            "Saves the car you're in as it is: model, livery, paint, fitted parts, tint, stance, dirt, tyres, invincible.",
        )];
        if saved.is_empty() {
            rows.push(Row::action("No saved vehicles yet").description("Get in a car and pick Save current vehicle."));
        }
        rows.extend(saved.iter().map(|s| Row::submenu(s.name.clone()).description(s.summary())));
        rows
    }

    /// Staged test-package cars (from `shvi\addon_vehicles.txt`) when built with `addon_cars`.
    fn addon_cars_rows() -> Vec<Row> {
        Vec::new()
    }

    /// Top-level Cars page: staged test-package cars (if any), the sections of what was saved into the game (add-on
    /// cars, replacement cars, liveries: addons.rs), then every saved vehicle as a row.
    fn cars_rows(&self, g: &Game<'_>) -> Vec<Row> {
        let mut rows = Self::addon_cars_rows();
        rows.extend(addons::section_rows(g));
        let saved = garage::list(g);
        rows.extend(saved.iter().map(|s| Row::submenu(s.name.clone()).description(s.summary())));
        if saved.is_empty() {
            rows.push(Row::action("Save current vehicle").description(
                "No saved cars yet. Get in a car and press Enter to save it here (or use Vehicle > Saved vehicles).",
            ));
        }
        rows
    }

    /// Top-level FurrVI main page rows (shared by `open` and `refresh`).
    fn main_rows(&self, g: &Game<'_>) -> Vec<Row> {
        let mut rows = alloc::vec![
            Row::submenu("Player").description("Health, model, scale, money, wanted level."),
            outfits::main_row(),
            bodies::main_row(),
            Row::submenu("Vehicle").description("Spawner, saved vehicles, customise, repair, invincible."),
            Row::submenu("Weapons").description("Pick a weapon to carry."),
            objects::main_row(),
            Row::submenu("World").description("Waypoint teleport, time, weather, slow motion."),
            Row::submenu("Animations").description("Dances, workouts and more: GTA VI's own animations on your character."),
            camera::main_row(),
        ];
        // Marketplace items the launcher installed (Extra > the item > its options)
        if let Some(r) = extra::main_row(g) {
            rows.push(r);
        }
        // Saved cars (Cars > {car_name}), plus any staged test-package cars when `addon_cars` is enabled.
        let total_cars = Self::addon_cars_rows().len() + addons::list(g).len() + garage::list(g).len();
        let cars_row = if total_cars > 0 {
            Row::submenu("Cars")
                .detail(alloc::format!("{total_cars}"))
                .description("Your add-on cars, replacement cars, liveries and saved vehicles.")
        } else {
            Row::submenu("Cars").description("Add-on cars, replacement cars, liveries and saved vehicles.")
        };
        rows.push(cars_row);
        // the section of the build (the Developer page here, Multiplayer in the public menu where it is installed)
        #[cfg(feature = "dev")]
        if dev::shown(g) {
            rows.push(dev::main_row());
        }
        rows
    }

    /// Saves the vehicle the player is currently in, capturing its full parts/livery/paint/tint/stance/extras.
    fn save_current_vehicle(&mut self, g: &Game<'_>) -> Result<()> {
        let me = g.player()?;
        let v = me.vehicle()?.ok_or(Error::Refused("you're not in a vehicle"))?;
        let label = self.vehicle_name(g, &v);
        let same = garage::list(g)
            .iter()
            .filter(|s| s.name == label || s.name.starts_with(&alloc::format!("{label} (")))
            .count();
        let name = if same == 0 { label } else { alloc::format!("{label} ({})", same + 1) };
        let set = self.custom.as_ref().filter(|s| s.vehicle == v.address()).map(|s| &s.set);
        self.garage_status = match garage::save(g, &v, &name, &self.stance, set) {
            Ok(s) => alloc::format!("Saved \"{}\": {}", s.name, s.summary()),
            Err(e) => alloc::format!("Not saved: {e}"),
        };
        say(g, &self.garage_status.clone());
        self.garage_version = self.garage_version.wrapping_add(1);
        Ok(())
    }

    /// One saved vehicle's page.
    fn garage_one_page(s: &garage::Saved) -> Page {
        Page::new(
            GARAGE_ONE,
            s.name.clone(),
            alloc::vec![
                Row::action("Spawn").description(alloc::format!("Spawns it as saved ({}). It's finished a few seconds after it arrives.", s.summary())),
                Row::action("Delete").description("Deletes this save."),
            ],
        )
    }
}

impl TrainerMenu {
    /// The world page, showing what is on now.
    fn world_page(g: &Game<'_>) -> Page {
        let (h, m) = g.clock();
        let rows = alloc::vec![
            Row::action("Teleport to waypoint").description("Takes you to the waypoint on your map."),
            Row::submenu("Time of day").detail(alloc::format!("{h:02}:{m:02}")).description("Presets, hour, minute, freeze, speed, real-world sync."),
            Row::toggle("Freeze time", g.is_clock_frozen()).description(alloc::format!("Now {h}:{m:02}.")),
            Row::submenu("Weather"),
            Row::toggle("Slow motion", g.slow_motion().is_some()),
            Row::action("Clear area").description("Removes the traffic and people around you."),
            Row::value("Traffic density", traffic_label(TRAFFIC.load(core::sync::atomic::Ordering::Relaxed)))
                .description("Left / Right: 0x (empty roads) to 3x. Moving and parked cars; 1x is the game's own amount."),
            Row::submenu("Chaos").description("Random effects every few seconds; your Twitch chat can vote."),
        ];
        Page::new(WORLD, "World", rows)
    }
}

impl MenuHandler for TrainerMenu {
    fn open(&mut self, g: &Game<'_>) -> Result<Page> {
        self.shown = (u32::MAX, 0);
        // B on a traffic stop opens the menu on its own page
        Ok(Page::new(MAIN, "FurrVI", self.main_rows(g)))
    }

    fn tick(&mut self, g: &Game<'_>, menu: &mut Menu) {
        // A restore whose items dropped (the ped would stay half invisible): a fresh copy of the character.
        if let Some(a) = clothing::take_broken(&self.clothing) {
            if g.player().is_ok_and(|p| p.address() == a) {
                if character::respawn_player(g, &self.character) {
                    say(g, "Remove clothing: the outfit didn't come back; bringing a fresh copy of the character");
                } else {
                    say(g, "Remove clothing: the outfit didn't fully come back");
                }
            }
        }
        self.refresh(g, menu);
        objects::tick_menu(g, &self.objects, menu);
    }

    fn event(&mut self, g: &Game<'_>, menu: &mut Menu, event: Event) -> Result<()> {
        let on_off = |on: bool| if on { "on" } else { "off" };
        match event {
            Event::Selected { page: MAIN, row: MAIN_OUTFITS } => menu.push(outfits::page(g, &self.outfits)),
            Event::Selected { page: outfits::PAGE, row } => outfits::selected(g, &self.outfits, &self.character, &self.clothing, row)?,
            Event::Selected { page: MAIN, row: MAIN_BODIES } => menu.push(bodies::page(g, &self.outfits)),
            Event::Selected { page: bodies::PAGE, row } => bodies::selected(g, &self.outfits, &self.character, &self.clothing, row)?,
            Event::Selected { page: MAIN, row: MAIN_CAMERA } => menu.push(camera::page(g)),
            Event::Toggled { page: camera::PAGE, row, on } => camera::toggled(g, menu, row, on)?,
            Event::Adjusted { page: camera::PAGE, row, delta } => camera::adjusted(g, menu, row, delta)?,
            Event::Selected { page: MAIN, row: MAIN_EXTRA } if extra::shown() => menu.push(extra::page(g)),
            Event::Selected { page: extra::PAGE, row } => extra::selected(g, menu, row)?,
            Event::Selected { page: extra::CAR_PAGE, row } => extra::car_selected(g, menu, row)?,
            Event::Toggled { page: p @ extra::SHIRT_PAGE, row, on } => extra::toggled(g, menu, p, row, on)?,
            Event::Toggled { page: p @ extra::HUD_PAGE, row, on } => extra::toggled(g, menu, p, row, on)?,
            Event::Selected { page: MAIN, row } if row == main_cars_row() => {
                menu.push(Page::new(CARS, "Cars", self.cars_rows(g)));
                self.shown = (CARS, self.garage_version);
            }
            Event::Selected { page: CARS, row } => {
                let test_n = Self::addon_cars_rows().len();
                let addon_n = test_n + addons::Kind::ALL.len();
                if row < test_n {
                } else if row < addon_n {
                    menu.push(addons::page(g, addons::Kind::ALL[row - test_n]));
                } else if let Some(s) = garage::list(g).into_iter().nth(row - addon_n) {
                    menu.push(Self::garage_one_page(&s));
                    self.garage_open = Some(s);
                    self.garage_return = CARS;
                } else if row == addon_n {
                    self.save_current_vehicle(g)?;
                }
            }
            Event::Selected { page, row } if addons::Kind::of_page(page).is_some() => {
                if let Some(kind) = addons::Kind::of_page(page) {
                    addons::selected(g, kind, row)?;
                }
            }
            #[cfg(feature = "dev")]
            Event::Selected { page: MAIN, row } if row == main_cars_row() + 1 + false as usize => menu.push(dev::page(g)),
            #[cfg(feature = "dev")]
            Event::Selected { page: dev::PAGE, row } => dev::selected(g, menu, row)?,
            #[cfg(feature = "dev")]
            Event::Toggled { page: dev::PAGE, row, on } => dev::toggled(g, menu, row, on)?,
            #[cfg(feature = "dev")]
            Event::Adjusted { page: dev::PAGE, row, delta } => dev::adjusted(g, menu, row, delta)?,
            Event::Selected { page: MAIN, row: MAIN_PLAYER } => {
                menu.push(self.player_page(g)?);
                self.player_sig = player_sig(g, &self.clothing);
            }
            Event::Selected { page: MAIN, row: MAIN_VEHICLE } => menu.push(self.vehicle_page(g)),
            Event::Selected { page: MAIN, row: MAIN_WEAPONS } => {
                self.load_arsenal(g);
                self.arsenal.borrow_mut().status.clear();
                menu.push(Page::new(WEAPONS, "Weapons", self.weapons_rows(g)));
            }
            Event::Selected { page: WEAPONS, row } => match row {
                W_INDIVIDUAL => menu.push(Page::new(WEAPON_CATS, "Individual Weapons", self.weapon_category_rows())),
                W_LOADOUTS => menu.push(Page::new(LOADOUTS, "Saved Loadouts", self.loadouts_rows(g))),
                W_GIVE_ALL => arsenal::give_all(g, &self.arsenal, &self.arsenal_all),
                W_REMOVE_ALL => {
                    let text = match g.player().and_then(|me| me.remove_all_weapons()) {
                        Ok(n) => alloc::format!("Removing {n} weapons"),
                        Err(e) => alloc::format!("Can't remove weapons: {e}"),
                    };
                    arsenal::status(&self.arsenal, text);
                }
                W_REFILL => {
                    let text = arsenal::refill_all(g, &self.arsenal_all).unwrap_or_else(|e| alloc::format!("Can't refill: {e}"));
                    arsenal::status(&self.arsenal, text);
                }
                _ => {}
            },
            Event::Toggled { page: WEAPONS, row: W_INFINITE, on } => {
                match g.player().and_then(|me| me.set_infinite_ammo(on)) {
                    Ok(()) => arsenal::status(&self.arsenal, alloc::format!("Infinite ammo: {}", on_off(on))),
                    Err(e) => {
                        revert_toggle(menu, WEAPONS, W_INFINITE, on);
                        arsenal::status(&self.arsenal, alloc::format!("Infinite ammo: {e}"));
                    }
                }
            }
            Event::Toggled { page: WEAPONS, row: W_NO_RELOAD, on } => arsenal::set_no_reload(g, &self.arsenal, on),
            Event::Selected { page: WEAPON_CATS, row } => {
                if let Some(&cat) = self.cat_rows.get(row) {
                    let page = self.open_weapon_category(g, cat);
                    menu.push(page);
                }
            }
            Event::Selected { page: WEAPON_LIST, row } => {
                if let Some((w, name)) = self.weapon_listed.get(row).cloned() {
                    self.weapon_open = Some((w, name.clone()));
                    self.arsenal.borrow_mut().status.clear();
                    menu.push(Page::new(WEAPON_ONE, name, self.weapon_rows(g)));
                }
            }
            Event::Selected { page: WEAPON_ONE, row } => {
                let Some((w, name)) = self.weapon_open.clone() else { return Ok(()) };
                let label = menu.page().and_then(|p| p.rows.get(row)).map(|r| r.label.clone()).unwrap_or_default();
                let res = match row {
                    W1_EQUIP => Some(arsenal::equip(g, w)),
                    W1_REMOVE => Some(arsenal::remove(g, w)),
                    W1_MAX_AMMO => Some(arsenal::max_ammo(g, w)),
                    _ if label == PARTS_ROW || label == FINISHES_ROW => {
                        self.parts_finishes = label == FINISHES_ROW;
                        self.arsenal.borrow_mut().status.clear();
                        let title = if self.parts_finishes { "Tints & Camo" } else { "Attachments" };
                        let rows = self.parts_rows(g);
                        menu.push(Page::new(WEAPON_PARTS, title, rows));
                        None
                    }
                    _ => None,
                };
                if let Some(res) = res {
                    let text = match res {
                        Ok(t) => alloc::format!("{name}: {t}"),
                        Err(e) => alloc::format!("{name}: {e}"),
                    };
                    arsenal::status(&self.arsenal, text);
                }
            }
            Event::Selected { page: WEAPON_PARTS, row } => {
                if let Some((h, name)) = self.parts_listed.get(row).cloned() {
                    arsenal::toggle_part(g, &self.arsenal, h, name);
                }
            }
            Event::Selected { page: LOADOUTS, row } if row < arsenal::LOADOUTS => {
                self.loadout_open = row;
                self.arsenal.borrow_mut().status.clear();
                menu.push(Page::new(LOADOUT_SLOT, alloc::format!("Loadout {}", row + 1), self.loadout_rows(g)));
            }
            Event::Selected { page: LOADOUT_SLOT, row } => {
                let slot = self.loadout_open;
                match row {
                    L_EQUIP => arsenal::equip_loadout(g, &self.arsenal, slot),
                    L_SAVE | L_CLEAR => {
                        let res = if row == L_SAVE { arsenal::save_loadout(g, slot, &self.arsenal_all) } else { arsenal::clear_loadout(g, slot) };
                        arsenal::status(&self.arsenal, res.unwrap_or_else(|e| alloc::format!("Loadout {}: {e}", slot + 1)));
                    }
                    _ => {}
                }
            }
            Event::Selected { page: MAIN, row: MAIN_SPOONER } => {
                menu.push(objects::root_page(&self.objects));
            }
            Event::Selected { page, row } if objects::handles_page(page) => {
                if let Some(msg) = objects::on_selected(g, &self.objects, menu, page, row) {
                    say(g, &msg);
                }
            }
            Event::Search { page, text } if objects::handles_page(page) => {
                objects::on_search(g, &self.objects, menu, page, text);
            }
            Event::Adjusted { page, row, delta } if objects::handles_page(page) => {
                objects::on_adjusted(g, &self.objects, menu, page, row, delta);
            }
            Event::Toggled { page, row, on } if objects::handles_page(page) => {
                objects::on_toggled(g, &self.objects, menu, page, row, on);
            }
            Event::Closed => {
                objects::on_menu_closed(g, &self.objects);
            }
            Event::Selected { page: MAIN, row: MAIN_WORLD } => menu.push(Self::world_page(g)),
            Event::Selected { page: MAIN, row: MAIN_ANIMS } => {
                self.anims.borrow_mut().status.clear();
                anims::show_ported(extra::emotes_installed(g));
                menu.push(Page::new(ANIMS, "Animations", self.anim_rows()));
            }
            Event::Selected { page: ANIMS, row } if row + anims::first() < anims::CLIPS.len() => anims::play(g, &self.anims, row + anims::first()),
            Event::Toggled { page: ANIMS, row, on } if row + anims::first() == anims::CLIPS.len() => {
                self.anims.borrow_mut().looping = on;
                viper::log!("anim: loop {}", on_off(on));
            }
            Event::Selected { page: ANIMS, row } if row + anims::first() == anims::CLIPS.len() + 1 => anims::stop(g, &self.anims),
            Event::Toggled { page: spawnset::PAGE, row, on } => spawnset::toggled(g, row, on),
            Event::Selected { page: SPAWN_CLASSES, row: 0 } => menu.push(spawnset::page()),
            Event::Selected { page: SPAWN_CLASSES, row } => {
                if let Some(page) = self.open_class(row - 1) {
                    menu.push(page);
                }
            }
            Event::Selected { page: PEDS, row: 0 } => {
                spawn_mandy(g)?;
            }
            Event::Selected { page: WORLD, row: WORLD_TELEPORT } => {
                g.player()?.teleport_to_waypoint()?;
                say(g, "Teleporting to the waypoint");
            }
            Event::Selected { page: WORLD, row: WORLD_TIME } => {
                self.clock.borrow_mut().frozen = g.is_clock_frozen() && !self.clock.borrow().sync;
                menu.push(Page::new(TIME, "Time of day", self.time_rows(g)));
            }
            Event::Toggled { page: WORLD, row: WORLD_FREEZE, on } | Event::Toggled { page: TIME, row: T_FREEZE, on } => {
                self.clock.borrow_mut().frozen = on;
                clock::update(g, &self.clock);
                persist::save_clock(g, &self.clock);
                say(g, &alloc::format!("Freeze time: {}", on_off(on)));
            }
            Event::Toggled { page: TIME, row: T_SYNC, on } => {
                if on && g.local_time().is_none() {
                    revert_toggle(menu, TIME, T_SYNC, on);
                    say(g, "Sync: can't read the PC's clock");
                } else {
                    self.clock.borrow_mut().sync = on;
                    clock::update(g, &self.clock);
                    persist::save_clock(g, &self.clock);
                    say(g, &alloc::format!("Sync with real-world time: {}", on_off(on)));
                }
            }
            Event::Adjusted { page: TIME, row, delta } => {
                let now = g.clock_seconds();
                match row {
                    T_PRESET => {
                        self.preset = logic::cycle(self.preset, delta, TIME_PRESETS.len());
                        self.set_time(g, TIME_PRESETS[self.preset].1);
                    }
                    T_HOUR => self.set_time(g, shift_time(now, delta, 0)),
                    T_MINUTE => self.set_time(g, shift_time(now, 0, delta)),
                    T_SPEED => {
                        let i = logic::cycle(self.clock.borrow().speed, delta, TIME_SPEEDS.len());
                        self.clock.borrow_mut().speed = i;
                        clock::update(g, &self.clock);
                        persist::save_clock(g, &self.clock);
                        say(g, &alloc::format!("Time speed: {}", TIME_SPEEDS[i].0));
                    }
                    _ => {}
                }
                let rows = self.time_rows(g);
                if let Some(p) = menu.page_mut() {
                    p.set_rows(rows);
                }
            }
            Event::Selected { page: TIME, row } => {
                match row {
                    T_PRESET => self.set_time(g, TIME_PRESETS[self.preset].1),
                    T_MINUTE => self.set_time(g, shift_time(g.clock_seconds(), 0, MINUTE_JUMP)),
                    T_SPEED => {
                        self.clock.borrow_mut().speed = NORMAL_SPEED;
                        clock::update(g, &self.clock);
                        persist::save_clock(g, &self.clock);
                    }
                    _ => {}
                }
                let rows = self.time_rows(g);
                if let Some(p) = menu.page_mut() {
                    p.set_rows(rows);
                }
            }
            Event::Toggled { page: WORLD, row: WORLD_SLOW, on } => {
                g.set_slow_motion(on.then_some(SLOW))?;
                say(g, &alloc::format!("Slow motion: {}", on_off(on)));
            }
            Event::Selected { page: WORLD, row: WORLD_CHAOS } => menu.push(Page::new(CHAOS, "Chaos", self.chaos_rows())),
            Event::Toggled { page: CHAOS, row: X_ON, on } => chaos::set_on(g, &self.chaos, on),
            Event::Toggled { page: CHAOS, row: X_TWITCH, on } => {
                // A Twitch error leaves voting on for Kick and Rumble; the status says so.
                let _ = chaos::set_twitch(g, &self.chaos, on);
            }
            Event::Adjusted { page: CHAOS, row: X_INTERVAL, delta } => {
                {
                    let mut c = self.chaos.borrow_mut();
                    c.interval = logic::cycle(c.interval, delta, chaos::INTERVALS.len());
                    c.version = c.version.wrapping_add(1);
                }
                let on = self.chaos.borrow().on;
                if on {
                    chaos::set_on(g, &self.chaos, true);
                }
            }
            Event::Selected { page: CHAOS, row: X_NOW } => chaos::trigger(g, &self.chaos),
            Event::Selected { page: CHAOS, row: X_TRY } => {
                let rows = self.chaos_fx_rows(g);
                menu.push(Page::new(CHAOS_FX, "Try an effect", rows));
            }
            Event::Selected { page: CHAOS_FX, row } => chaos::try_one(g, &self.chaos, row),
            Event::Adjusted { page: WORLD, row: WORLD_TRAFFIC, delta } => {
                use core::sync::atomic::Ordering::Relaxed;
                // Stops at 0x and 3x rather than wrapping from one end to the other.
                let i = (TRAFFIC.load(Relaxed) as i64 + delta as i64).clamp(0, TRAFFIC_STEPS.len() as i64 - 1) as usize;
                set_traffic(g, i)?;
                TRAFFIC.store(i, Relaxed);
                let rows = Self::world_page(g).rows;
                if let Some(p) = menu.page_mut() {
                    p.set_rows(rows);
                }
            }
            Event::Selected { page: WORLD, row: WORLD_CLEAR } => {
                let (vehicles, people) = g.clear_area(CLEAR_RADIUS)?;
                say(g, &alloc::format!("Cleared {vehicles} vehicles and {people} people"));
            }
            Event::Selected { page: WORLD, row: WORLD_WEATHER } => {
                let types = g.weather_types();
                let held = g.held_weather();
                self.weathers = types.iter().map(|&(h, _)| h).collect();
                let mut rows = alloc::vec![Row::action("Natural").description("The weather changes by itself.")];
                rows.extend(types.iter().map(|&(h, name)| {
                    let label = if name.is_empty() { alloc::format!("{h:#010x}") } else { name.into() };
                    Row::action(label).detail(if held == Some(h) { "current" } else { "" })
                }));
                menu.push(Page::new(WEATHER, "Weather", rows));
            }
            Event::Selected { page: WEATHER, row: 0 } => {
                g.clear_weather();
                persist::save_weather(g, None);
                say(g, "Weather: natural");
            }
            Event::Selected { page: WEATHER, row } => {
                if let Some(&h) = self.weathers.get(row - 1) {
                    g.set_weather(h)?;
                    persist::save_weather(g, Some(h));
                    let name = menu.page().and_then(|p| p.rows.get(row)).map(|r| r.label.clone()).unwrap_or_default();
                    say(g, &alloc::format!("Weather: {name}"));
                }
            }
            Event::Selected { page: VEHICLE, row } => {
                let label = menu.page().and_then(|p| p.rows.get(row)).map(|r| r.label.clone()).unwrap_or_default();
                match label.as_str() {
                    "Vehicle spawner" => {
                        let page = self.class_page(g);
                        menu.push(page);
                    }
                    "Saved vehicles" => {
                        menu.push(Page::new(GARAGE, "Saved vehicles", self.garage_rows(g)));
                        self.shown = (GARAGE, self.garage_version);
                    }
                    "Customise" => {
                        self.open_custom(g);
                        let rows = self.custom_rows(g);
                let title = self.custom.as_ref().map_or_else(|| String::from("Customise"), |s| s.name.clone());
                        menu.push(Page::new(VEH_CUSTOM, title, rows));
                    }
                    "Lights & doors" | "Condition" => {
                        self.open_custom(g);
                        let id = if label == "Condition" { CUST_PAINT } else { CUST_LIGHTS };
                        let rows = self.cust_rows(g, id);
                        menu.push(Page::new(id, label, rows));
                    }
                    "Repair & clean" => {
                        let (addr, fixed) = with_vehicle(g, |v| {
                            v.repair()?;
                            let mut n = 0;
                            for w in viper::Wheel::ALL {
                                // `false` for a wheel the vehicle doesn't have.
                                if v.is_tyre_burst(w, false).unwrap_or(false) && v.fix_tyre(w).is_ok() {
                                    n += 1;
                                }
                            }
                            Ok((v.address(), n))
                        })?;
                        // The same wash as Condition > Wash, so the two clean the same amount.
                        custom::wash(g);
                        if let Some(s) = self.custom.as_mut().filter(|s| s.vehicle == addr) {
                            s.set.dirt = 0;
                            s.set.mud = 0;
                        }
                        say(g, &if fixed > 0 { alloc::format!("Repaired and cleaned; {fixed} tyre(s) fixed") } else { String::from("Repaired and cleaned") });
                    }
                    "Register vehicle" => {
                        // The tracker is a custom item in the slot the scripts name "tracker":
                        // 0x5F92584040AFFA8B(vehicle, joaat("tracker")) returns the tracker item this model can take
                        // (searched in the allowed list, appearance +0x304/+0x308); scripts fit it with
                        // ADD_VEHICLE_CUSTOM_ITEM. Remove it only if it is fitted.
                        let slot = crate::logic::joaat("tracker");
                        let (addr, trackers, removed) = with_vehicle(g, |v| {
                            // standard and advanced trackers share the slot: take every item in it
                            let mut all = v.items_in_named_slot(slot)?;
                            if let Some(h) = v.item_in_slot(slot)? {
                                if !all.contains(&h) {
                                    all.push(h);
                                }
                            }
                            let mut removed = Vec::new();
                            for &h in &all {
                                if v.has_custom_item(h)? {
                                    v.remove_custom_item(h)?;
                                    removed.push(h);
                                }
                            }
                            Ok((v.address(), all, removed))
                        })?;
                        let installed = with_vehicle(g, |v| Ok(v.custom_items()?.into_iter().filter(|i| i.installed).map(|i| i.hash).collect::<Vec<_>>())).unwrap_or_default();
                        viper::log!(
                            "vehicle: register {addr:#x}: tracker slot items {trackers:08x?}, fitted and removal asked {removed:08x?}; fitted items {installed:08x?}"
                        );
                        let fitted = !removed.is_empty();
                        if fitted {
                            g.after(1000, move |g| {
                                if let Some(v) = g.vehicles().into_iter().find(|v| v.address() == addr) {
                                    let still: Vec<u32> = removed.iter().copied().filter(|&h| v.has_custom_item(h).unwrap_or(true)).collect();
                                    viper::log!(
                                        "vehicle: register {addr:#x} after 1 s: {}",
                                        if still.is_empty() { alloc::format!("tracker removed") } else { alloc::format!("STILL FITTED {still:08x?}") }
                                    );
                                }
                                Ok(())
                            });
                        }
                        // The game's own flags on the vehicle (1.0.2.1, flags word +0xE0 of its crime component):
                        // stolen 0x8, owned by player 0x2, influences wanted level 0x40.
                        custom::call(g, "SET_VEHICLE_IS_STOLEN", "b:0");
                        custom::call(g, "SET_VEHICLE_HAS_BEEN_OWNED_BY_PLAYER", "b:1");
                        custom::call(g, "SET_VEHICLE_INFLUENCES_WANTED_LEVEL", "b:0");
                        custom::call(g, "SET_VEHICLE_NOT_STEALABLE_AMBIENTLY", "b:1");
                        viper::log!("vehicle: register {addr:#x}: stolen off, owned by player on, influences wanted off, not stealable ambiently on");
                        say(
                            g,
                            if fitted { "Tracker removed; registered to you" } else { "No tracker fitted; registered to you" },
                        );
                    }
                    "Flip upright" => {
                        with_vehicle(g, |v| v.flip_upright())?;
                        say(g, "Flipped upright");
                    }
                    "Boost" => {
                        with_vehicle(g, |v| v.boost(BOOST_SPEED))?;
                        say(g, "Boost");
                    }
                    _ => {}
                }
            }
            Event::Toggled { page: VEHICLE, row, on } => {
                let label = menu.page().and_then(|p| p.rows.get(row)).map(|r| r.label.clone()).unwrap_or_default();
                let text = match label.as_str() {
                    "Invincible" => {
                        with_vehicle(g, |v| v.set_invincible(on))?;
                        if on {
                            let _ = with_vehicle(g, |v| v.repair());
                        }
                        invincible_looks(g, on);
                        alloc::format!("Invincible vehicle: {}", on_off(on))
                    }
                    "Bulletproof tyres" => match with_vehicle(g, |v| {
                        v.set_tyres_can_burst(!on)?;
                        v.tyres_can_burst()
                    }) {
                        Ok(can_burst) if can_burst != on => alloc::format!("Bulletproof tyres: {}", on_off(on)),
                        Ok(_) => {
                            revert_toggle(menu, VEHICLE, row, on);
                            String::from("Bulletproof tyres: the game didn't change it")
                        }
                        Err(e) => {
                            revert_toggle(menu, VEHICLE, row, on);
                            alloc::format!("Bulletproof tyres: {e}")
                        }
                    },
                    _ => {
                        let here = with_vehicle(g, |v| Ok(v.address())).unwrap_or(0);
                        if self.custom.as_ref().map_or(true, |s| s.vehicle != here) {
                            self.open_custom(g);
                        }
                        match self.custom.as_mut().and_then(|s| custom::toggle(g, &mut s.set, &label, on)) {
                            Some(t) => t,
                            None => return Ok(()),
                        }
                    }
                };
                say(g, &text);
            }
            Event::Selected { page: GARAGE, row: 0 } => {
                self.save_current_vehicle(g)?;
            }
            Event::Selected { page: GARAGE, row } => {
                if let Some(s) = garage::list(g).into_iter().nth(row.wrapping_sub(1)) {
                    menu.push(Self::garage_one_page(&s));
                    self.garage_open = Some(s);
                    self.garage_return = GARAGE;
                }
            }
            Event::Selected { page: GARAGE_ONE, row } => {
                let Some(s) = self.garage_open.clone() else { return Ok(()) };
                match row {
                    0 => match garage::spawn(g, &self.custom_st, &self.stance, s.clone(), false) {
                        Ok(()) => {
                            self.custom = None;
                            say(g, &alloc::format!("Spawning {}", s.name));
                        }
                        Err(e) => say(g, &alloc::format!("Can't spawn {}: {e}", s.name)),
                    },
                    1 => {
                        garage::delete(g, s.id);
                        self.garage_open = None;
                        self.garage_version = self.garage_version.wrapping_add(1);
                        // the list underneath redraws when you go back to it
                        self.shown = (if self.garage_return == CARS { CARS } else { GARAGE }, u32::MAX);
                        if let Some(p) = menu.page_mut() {
                            p.set_rows(alloc::vec![Row::action("Deleted").description("Go back to the list.")]);
                        }
                        say(g, &alloc::format!("Deleted {}", s.name));
                    }
                    _ => {}
                }
            }
            Event::Selected { page: VEH_CUSTOM, row } => {
                if self.custom.is_none() {
                    self.open_custom(g);
                }
                let label = menu.page().and_then(|p| p.rows.get(row)).map(|r| r.label.clone()).unwrap_or_default();
                let id = match label.as_str() {
                    "Parts" => CUST_PARTS,
                    "Unnamed parts" => CUST_UNNAMED,
                    "Performance" => CUST_PERF,
                    "Paint" => CUST_BODY,
                    "Reset to stock" => {
                        let model = with_vehicle(g, |v| v.model());
                        let text = match model {
                            Ok(m) => match spawn(g, m) {
                                Ok(()) => {
                                    self.custom = None;
                    String::from("Fresh stock car on its way; open Customise again once you're in it")
                                }
                                Err(e) => alloc::format!("Can't reset: {e}"),
                            },
                            Err(e) => alloc::format!("Can't reset: {e}"),
                        };
                        custom::status(&self.custom_st, text);
                        return Ok(());
                    }
                    _ => return Ok(()),
                };
                let rows = self.cust_rows(g, id);
                menu.push(Page::new(id, label, rows));
            }
            Event::Selected { page: p @ (CUST_PARTS | CUST_UNNAMED), row } => {
                let unnamed = p == CUST_UNNAMED;
                if let Some(sl) = self.custom.as_ref().and_then(|s| if unnamed { s.unnamed.get(row) } else { s.slots.get(row) }) {
                    let title = sl.label.clone();
                    self.slot_open = row;
                    self.slot_unnamed = unnamed;
                    let rows = self.cust_rows(g, CUST_SLOT);
                    menu.push(Page::new(CUST_SLOT, title, rows));
                }
            }
            Event::Selected { page: CUST_SLOT, row } => {
                let unnamed = self.slot_unnamed;
                let item = self
                    .custom
                    .as_ref()
                    .and_then(|s| if unnamed { s.unnamed.get(self.slot_open) } else { s.slots.get(self.slot_open) })
                    .and_then(|sl| sl.items.get(row))
                    .cloned();
                if let Some((h, name)) = item {
                    let text = with_vehicle(g, |v| custom::fit(v, h, &name)).unwrap_or_else(|e| alloc::format!("{name}: {e}"));
                    custom::status(&self.custom_st, text);
                }
            }
            Event::Selected { page: stance::PAGE, row } => stance::selected(g, menu, &self.stance, row),
            Event::Adjusted { page: stance::PAGE, row, delta } => stance::adjusted(g, menu, &self.stance, row, delta),
            Event::Selected { page: CUST_BODY, row } => {
                let label = menu.page().and_then(|pg| pg.rows.get(row)).map(|r| r.label.clone()).unwrap_or_default();
                let text = self.body_paint(g, |g, sess, v| custom::paint_action(g, sess, v, &label));
                if let Some(t) = text {
                    custom::status(&self.custom_st, t);
                }
            }
            Event::Adjusted { page: CUST_BODY, row, delta } => {
                let label = menu.page().and_then(|pg| pg.rows.get(row)).map(|r| r.label.clone()).unwrap_or_default();
                let text = if label == "Colour scheme" {
                    let t = self.body_paint(g, |g, _, v| Some(custom::step_variation(g, v, delta)));
                    // the row shows the new index
                    let rows = self.cust_rows(g, CUST_BODY);
                    if let Some(p) = menu.page_mut() {
                        p.set_rows(rows);
                    }
                    t
                } else {
                    self.body_paint(g, |_, sess, _| custom::paint_adjust(sess, &label, delta))
                };
                if let Some(t) = text {
                    custom::status(&self.custom_st, t);
                }
            }
            Event::Selected { page: CUST_PAINT | CUST_PERF | CUST_LIGHTS, row } => {
                let label = menu.page().and_then(|pg| pg.rows.get(row)).map(|r| r.label.clone()).unwrap_or_default();
                if let Some(t) = self.custom.as_mut().and_then(|s| custom::action(g, &mut s.set, &label)) {
                    custom::status(&self.custom_st, t);
                }
            }
            Event::Adjusted { page: CUST_PAINT | CUST_PERF | CUST_LIGHTS, row, delta } => {
                let label = menu.page().and_then(|pg| pg.rows.get(row)).map(|r| r.label.clone()).unwrap_or_default();
                if let Some(t) = self.custom.as_mut().and_then(|s| custom::adjust(g, &mut s.set, &label, delta)) {
                    custom::status(&self.custom_st, t);
                }
            }
            Event::Toggled { page: CUST_LIGHTS, row, on } => {
                let label = menu.page().and_then(|pg| pg.rows.get(row)).map(|r| r.label.clone()).unwrap_or_default();
                if let Some(t) = self.custom.as_mut().and_then(|s| custom::toggle(g, &mut s.set, &label, on)) {
                    custom::status(&self.custom_st, t);
                }
            }
            Event::Search { page: SPAWN, text } => {
                let rows = self.list(&text);
                if let Some(page) = menu.page_mut() {
                    page.set_rows(rows);
                }
            }
            Event::Selected { page: SPAWN, row } => {
                if let Some(&model) = self.listed.get(row) {
                    spawn(g, model)?;
                }
            }
            Event::Selected { page: PLAYER, row: PLAYER_HEAL } => {
                g.player()?.heal()?;
                say(g, "Healed");
            }
            Event::Selected { page: PLAYER, row: PLAYER_MODEL } => {
                let rows = self.model_rows(g);
                menu.push(Page::new(PLAYER_MODELS, "Set model", rows));
            }
            Event::Selected { page: PLAYER_MODELS, row } => {
                if row == 0 {
                    character::restore(g, &self.character);
                } else if row == MODELS_FIRST + character::CHARACTERS.len() {
                    self.cast_filter.clear();
                    let rows = self.cast_rows(g, "");
                    menu.push(Page::new(PLAYER_CAST, "More characters", rows).with_search());
                } else if let Some(i) = row.checked_sub(MODELS_FIRST) {
                    character::switch_to(g, &self.character, i);
                }
            }
            Event::Search { page: PLAYER_CAST, text } => {
                self.cast_filter = text;
                let filter = self.cast_filter.clone();
                let rows = self.cast_rows(g, &filter);
                if let Some(page) = menu.page_mut() {
                    // The menu draws no search field: the title shows what was typed.
                    page.title = if filter.is_empty() { String::from("More characters") } else { alloc::format!("Search: {filter}") };
                    page.set_rows(rows);
                }
            }
            Event::Selected { page: PLAYER_CAST, row } => {
                if let Some(&i) = self.cast_shown.get(row) {
                    character::switch_to_cast(g, &self.character, i);
                }
            }
            Event::Selected { page: PLAYER, row: PLAYER_SCALE } => {
                menu.push(Page::new(PED_SCALE, "Ped scale", self.scale_rows()));
            }
            Event::Selected { page: PED_SCALE, row } => {
                if let Some(&(name, f)) = scale::CHOICES.get(row) {
                    if let Err(e) = scale::set(g, &self.scale, f) {
                        let mut s = self.scale.borrow_mut();
                        s.status = alloc::format!("{name}: {e}");
                        s.version = s.version.wrapping_add(1);
                    }
                }
            }
            Event::Selected { page: PLAYER, row: PLAYER_MONEY } => {
                menu.push(Page::new(MONEY, "Set money", self.money_rows(g)));
            }
            Event::Selected { page: MONEY, row } => match row {
                M_EXACT => {
                    self.money_typed.clear();
                    menu.push(Page::new(MONEY_AMOUNT, "Set exact amount", self.money_amount_rows(g)).with_search());
                }
                M_UNDO => {
                    let undo = self.money.borrow().undo_to;
                    match undo {
                        Some(to) => self.set_money(g, to),
                        None => {
                            let mut s = self.money.borrow_mut();
                            s.status = String::from("Nothing to undo yet");
                            s.version = s.version.wrapping_add(1);
                        }
                    }
                }
                r if (M_STEPS..M_STEPS + MONEY_STEPS.len()).contains(&r) => {
                    let d = MONEY_STEPS[r - M_STEPS];
                    match money::read(g) {
                        Ok(now) => {
                            let target = (now as i64 + d).clamp(0, MAX_MONEY as i64) as u32;
                            if target == now && d > 0 {
                                let mut s = self.money.borrow_mut();
                                s.status = alloc::format!("Already at the {} limit", dollars(MAX_MONEY));
                                s.version = s.version.wrapping_add(1);
                            } else {
                                self.set_money(g, target);
                            }
                        }
                        Err(e) => {
                            let mut s = self.money.borrow_mut();
                            s.status = alloc::format!("Can't read your money: {e}");
                            s.version = s.version.wrapping_add(1);
                        }
                    }
                }
                _ => {}
            },
            Event::Search { page: MONEY_AMOUNT, text } => {
                self.money_typed = text;
                let rows = self.money_amount_rows(g);
                if let Some(p) = menu.page_mut() {
                    p.set_rows(rows);
                }
            }
            Event::Selected { page: MONEY_AMOUNT, row: 0 } => {
                if let Ok(n) = logic::parse_amount(&self.money_typed) {
                    self.set_money(g, n);
                }
            }
            Event::Toggled { page: PLAYER, row, on } => {
                if row == PLAYER_NEVER_WANTED {
                    spawnset::calm_cancel();
                }
                if row == PLAYER_STRIP {
                    if character::is_loading(&self.character) {
                        revert_player_toggle(menu, row, on);
                        say(g, "Remove clothing: wait, a character is still loading");
                        return Err(Error::Refused("a character is still loading"));
                    }
                    // Mandy and full-list characters: switch to a stripped copy and back (no outfit is
                    // ever put back on a ped; restores by outfit lost items on these characters).
                    let cl = self.clothing.clone();
                    let strip_fn: alloc::rc::Rc<dyn Fn(&Game<'_>)> = alloc::rc::Rc::new(move |g: &Game<'_>| {
                        if let Err(e) = clothing::strip(g, &cl) {
                            viper::log!("Remove clothing: stand-in not stripped ({e})");
                        }
                    });
                    if on && character::strip_with_standin(g, &self.character, strip_fn) {
                        say(g, "Remove clothing: on");
                    } else if !on && character::restore_standin(g, &self.character) {
                        say(g, "Remove clothing: off");
                    } else if on {
                        if let Err(e) = clothing::strip(g, &self.clothing) {
                            revert_player_toggle(menu, row, on);
                            say(g, &alloc::format!("Remove clothing: not stripped ({e})"));
                            return Err(e);
                        }
                        say(g, "Remove clothing: on");
                    } else {
                        let respawnable = g
                            .player()
                            .and_then(|p| p.model())
                            .is_ok_and(|m| character::cast_index_of(g, &self.character, m).is_some());
                        match clothing::restore(g, &self.clothing, respawnable) {
                            Ok(true) => say(g, "Remove clothing: off"),
                            Ok(false) => say(g, "Remove clothing: off (nothing saved for this character)"),
                            Err(e) => {
                                revert_player_toggle(menu, row, on);
                                say(g, "Remove clothing: couldn't restore outfit");
                                return Err(e);
                            }
                        }
                    }
                    self.player_sig = player_sig(g, &self.clothing);
                    return Ok(());
                }
                let me = g.player()?;
                let what = match row {
                    PLAYER_INVINCIBLE => me.set_invincible(on).map(|_| "Invincible"),
                    PLAYER_STAMINA => me.set_infinite_stamina(on).map(|_| "Infinite stamina"),
                    PLAYER_RUN => me.set_run_speed(if on { FAST_RUN } else { 1.0 }).map(|_| "Fast run"),
                    PLAYER_NEVER_WANTED => me.never_wanted(on).map(|_| "Never wanted"),
                    _ => return Ok(()),
                }?;
                say(g, &alloc::format!("{what}: {}", on_off(on)));
            }
            _ => {}
        }
        Ok(())
    }
}

/// The `vehicle` setting.
enum Choice {
    Hash(Model),
    Name(String),
}

/// The model of the nearest vehicle, or the first cheat-table model when none is near.
fn nearest_vehicle_model(g: &Game<'_>) -> Result<Model> {
    match g.nearest_vehicle(COPY_RADIUS_M) {
        Ok(v) => v.model(),
        Err(Error::NotFound) => Ok(vehicle::CHEAT_TABLE[0]),
        Err(e) => Err(e),
    }
}
