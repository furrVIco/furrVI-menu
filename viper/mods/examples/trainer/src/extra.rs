//! Extra page (2026-12-07): the FurrVI Marketplace items the launcher installed into this game. The launcher patches
//! the game files and lists the items in `mods\viper-trainer\extras.txt` (one item id per line; launcher
//! src-tauri/src/market.rs); each item the menu knows gets a row here: Extra > the item's name > its options. The
//! Extra row only shows when at least one item is installed (the personal Developer build shows them all).
//! A car pack exported from the launcher's Garage needs no row in this file: its line says which car to spawn
//! (`id<TAB>car=<model hash><TAB>name=<row><TAB>preset=<factory configuration>`), see `pack_cars`.

use super::*;
use core::sync::atomic::{AtomicBool, Ordering};
use viper::__private::rt::sys;
use viper::appearance::Item as OutfitItem;
use viper::appearance::Outfit;
use viper::Ped;

/// The Extra page and the items' own pages (well clear of the menu's other page ids).
pub const PAGE: u32 = 870;
pub const SHIRT_PAGE: u32 = 871;
const SHIRT_ROW_WEAR: usize = 0;

const LIST_FILE: &str = "extras.txt";
const SHIRT_ID: &str = "real-madrid-mbappe-shirt";
const SHIRT_NAME: &str = "Mbappe Real Madrid Shirt";

/// One page for every car: what it shows depends on the car picked on the Extra page.
pub const CAR_PAGE: u32 = 872;
const CAR_ROW_SPAWN: usize = 0;

/// The roleplay HUD (Marketplace mod `furrvi-hud`, 2026-12-19): the launcher stages its ScriptHook plugin
/// (furrvi_hud.asi + its WebView host) into shvi\plugins; this page switches it through the file the plugin reads.
pub const HUD_PAGE: u32 = 873;
const HUD_ROW_SHOW: usize = 0;
const HUD_ID: &str = "furrvi-hud";
const HUD_NAME: &str = "Roleplay HUD";
const HUD_FILE: &str = "dev_hud.txt";

/// The items the menu knows: (Marketplace id, row name, the item's page).
const KNOWN: &[(&str, &str, u32)] = &[
    (SHIRT_ID, SHIRT_NAME, SHIRT_PAGE),
    (HUD_ID, HUD_NAME, HUD_PAGE),
    ("nissan-gt-r", "Nissan GT-R", CAR_PAGE),
    ("porsche-911-gt3-rs", "Porsche 911 GT3 RS", CAR_PAGE),
    ("mercedes-amg-gt63s", "Mercedes-AMG GT63 S", CAR_PAGE),
    ("dodge-charger-hellcat", "Dodge Charger SRT Hellcat", CAR_PAGE),
    ("dodge-charger-hellcat-sound", "Hellcat Sound Mod", CAR_PAGE),
    ("lamborghini-aventador-svj", "Lamborghini Aventador SVJ", CAR_PAGE),
    ("ford-mustang-gt", "Ford Mustang GT", CAR_PAGE),
    ("bmw-m4-f82", "BMW M4 F82", CAR_PAGE),
    ("bmw-m3-e46", "BMW M3 E46", CAR_PAGE),
    ("lamborghini-huracan-performante", "Lamborghini Huracan Performante", CAR_PAGE),
    ("koenigsegg-regera", "Koenigsegg Regera", CAR_PAGE),
    ("chevrolet-corvette-c7", "Chevrolet Corvette C7", CAR_PAGE),
    ("toyota-supra", "Toyota GR Supra", CAR_PAGE),
];

/// A car item: the game car its files replace (joaat of the model name), what the row says, and the host's
/// body-kit parts that must come off a spawned car (they would show through the ported body).
struct Car {
    id: &'static str,
    host: u32,
    spawn: &'static str,
    about: &'static str,
    kit: &'static [u32],
    /// a part the host's spawn configuration fits even when it isn't listed as installed (the GT3 RS's front plate)
    extra_part: Option<u32>,
}

const CARS: &[Car] = &[
    Car { id: "nissan-gt-r", host: 0x28EAB80F, spawn: "Spawn GT-R", about: "The Nissan GT-R LB Silhouette (it replaces the Obey 8F Drafter).", kit: &[], extra_part: None },
    Car { id: "porsche-911-gt3-rs", host: 0x440851D8, spawn: "Spawn GT3 RS", about: "The Porsche 911 GT3 RS (it replaces the Pfister Comet).", kit: GT3RS_KIT, extra_part: Some(0xcca6_6195) },
    Car { id: "mercedes-amg-gt63s", host: 0xF38C4245, spawn: "Spawn AMG GT63 S", about: "The Mercedes-AMG GT63 S Coupe (it replaces the Ocelot Jugular).", kit: AMG_KIT, extra_part: None },
    Car { id: "dodge-charger-hellcat", host: 0x36F2D2CF, spawn: "Spawn Hellcat", about: "The Dodge Charger SRT Hellcat (it replaces the '19 Bravado Buffalo).", kit: &[], extra_part: None },
    Car { id: "dodge-charger-hellcat-sound", host: 0x36F2D2CF, spawn: "Spawn a car to hear it", about: "The 2020 Charger Hellcat engine sound. Spawns the '19 Bravado Buffalo (the Hellcat, if you installed it); the Dominator and a few cars that share its engine sound play it too.", kit: &[], extra_part: None },
    Car { id: "lamborghini-aventador-svj", host: 0xD757D97D, spawn: "Spawn SVJ", about: "The Lamborghini Aventador SVJ (it replaces the Pegassi Zorrusso).", kit: &[], extra_part: None },
    Car { id: "ford-mustang-gt", host: 0xC1E908D2, spawn: "Spawn Mustang", about: "The Ford Mustang GT (it replaces the Bravado Banshee).", kit: &[], extra_part: None },
    Car { id: "bmw-m4-f82", host: 0x737DAEC2, spawn: "Spawn M4", about: "The BMW M4 F82 (it replaces the Willard).", kit: &[], extra_part: None },
    Car { id: "bmw-m3-e46", host: 0x39DA2754, spawn: "Spawn E46", about: "The BMW M3 E46 (it replaces the Karin Sultan).", kit: &[], extra_part: None },
    Car { id: "lamborghini-huracan-performante", host: 0xBB78956A, spawn: "Spawn Huracan", about: "The Lamborghini Huracan Performante (it replaces the Grotti Itali RSX).", kit: &[], extra_part: None },
    Car { id: "koenigsegg-regera", host: 0x3E3D1F59, spawn: "Spawn Regera", about: "The Koenigsegg Regera (it replaces the Truffade Thrax).", kit: &[], extra_part: None },
    Car { id: "chevrolet-corvette-c7", host: 0x7B8AB45F, spawn: "Spawn C7", about: "The Chevrolet Corvette C7 (it replaces the Grotti Carbonizzare).", kit: &[], extra_part: None },
    Car { id: "toyota-supra", host: 0xC189E231, spawn: "Spawn Supra", about: "The Toyota GR Supra (it replaces the Pfister Comet Retro).", kit: &[], extra_part: None },
];

/// The car whose page is open.
static CAR: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
/// Set when the open car page is a pack car (`CAR` is then its place in `pack_cars`).
static PACK_CAR: AtomicBool = AtomicBool::new(false);

/// (vehicle, factory configuration hash): puts a whole factory configuration on a car (as the police preset rows).
const CMD_APPLY_FACTORY_PRESET: u64 = 0x6641_A3E9_5C5A_9BCF;

/// A car from a car pack (launcher Garage export): the game model its files change, the row's name and the factory
/// configuration that wears its livery.
struct PackCar {
    name: alloc::string::String,
    host: u32,
    preset: Option<u32>,
}

/// The car packs listed in `extras.txt` that this file has no row for. Lines are `id`, or `id` followed by
/// tab-separated `car=`, `name=` and `preset=` fields; a line without `car=` is not a pack car.
fn pack_cars(text: &str) -> Vec<PackCar> {
    let mut out = Vec::new();
    for line in text.lines() {
        let mut fields = line.split('\t');
        let id = fields.next().unwrap_or("").trim();
        if id.is_empty() || KNOWN.iter().any(|(k, _, _)| *k == id) {
            continue;
        }
        let (mut host, mut name, mut preset) = (None, None, None);
        for f in fields {
            if let Some(v) = f.strip_prefix("car=") {
                host = u32::from_str_radix(v.trim(), 16).ok();
            } else if let Some(v) = f.strip_prefix("name=") {
                name = Some(v.trim());
            } else if let Some(v) = f.strip_prefix("preset=") {
                preset = u32::from_str_radix(v.trim(), 16).ok();
            }
        }
        if let Some(host) = host {
            let name = name.filter(|n| !n.is_empty()).unwrap_or(id);
            out.push(PackCar { name: name.into(), host, preset });
        }
    }
    out
}

fn installed_pack_cars(g: &Game<'_>) -> Vec<PackCar> {
    pack_cars(&g.read_mod_text(LIST_FILE).unwrap_or_default())
}

/// Whether the main page shows the Extra row (set when the main page is built).
static SHOWN: AtomicBool = AtomicBool::new(false);

/// The known items installed into this game, in the menu's order.
fn installed(g: &Game<'_>) -> Vec<&'static (&'static str, &'static str, u32)> {
    // the personal build lists everything (`police`; the public build has `dev` on too, for its Multiplayer section)
    if false {
        return KNOWN.iter().collect();
    }
    let text = g.read_mod_text(LIST_FILE).unwrap_or_default();
    KNOWN.iter().filter(|(id, _, _)| text.lines().any(|l| l.trim() == *id)).collect()
}

/// Whether the Fortnite Emotes Pack is installed (its emotes are the first rows of the Animations page).
pub fn emotes_installed(g: &Game<'_>) -> bool {
    false || g.read_mod_text(LIST_FILE).unwrap_or_default().lines().any(|l| l.trim() == "fortnite-emotes")
}

/// The Extra row for the main page, when anything is installed (and remembers whether it showed).
pub fn main_row(g: &Game<'_>) -> Option<Row> {
    let any = !installed(g).is_empty() || !installed_pack_cars(g).is_empty();
    SHOWN.store(any, Ordering::Relaxed);
    any.then(|| Row::submenu("Extra").description("Items from the FurrVI Marketplace you installed with the launcher."))
}

/// Whether the main page showed the Extra row.
pub fn shown() -> bool {
    SHOWN.load(Ordering::Relaxed)
}

pub fn page(g: &Game<'_>) -> Page {
    let mut rows: Vec<Row> = installed(g).iter().map(|(_, name, _)| Row::submenu(*name)).collect();
    rows.extend(installed_pack_cars(g).into_iter().map(|c| Row::submenu(c.name)));
    if rows.is_empty() {
        rows.push(Row::action("Nothing installed").description("Install items from the Marketplace in the FurrVI launcher."));
    }
    Page::new(PAGE, "Extra", rows)
}

pub fn selected(g: &Game<'_>, menu: &mut Menu, row: usize) -> Result<()> {
    let known = installed(g);
    if let Some((id, name, page)) = known.get(row) {
        if *page == SHIRT_PAGE {
            menu.push(shirt_page());
        } else if *page == HUD_PAGE {
            menu.push(hud_page(g));
        } else if let Some(i) = CARS.iter().position(|c| c.id == *id) {
            CAR.store(i, Ordering::Relaxed);
            PACK_CAR.store(false, Ordering::Relaxed);
            menu.push(car_page(name, &CARS[i]));
        }
    } else if let Some(c) = installed_pack_cars(g).get(row - known.len()) {
        CAR.store(row - known.len(), Ordering::Relaxed);
        PACK_CAR.store(true, Ordering::Relaxed);
        let about = if c.preset.is_some() { "A car pack shared from the FurrVI launcher. Spawns it with its livery." } else { "A car pack shared from the FurrVI launcher." };
        menu.push(Page::new(CAR_PAGE, c.name.clone(), alloc::vec![Row::action("Spawn").description(about)]));
    }
    Ok(())
}

fn car_page(name: &str, car: &Car) -> Page {
    Page::new(CAR_PAGE, name, alloc::vec![Row::action(car.spawn).description(car.about)])
}

/// Spawns the car whose page is open (Extra > the car > Spawn).
pub fn car_selected(g: &Game<'_>, _menu: &mut Menu, row: usize) -> Result<()> {
    if row != CAR_ROW_SPAWN {
        return Ok(());
    }
    if PACK_CAR.load(Ordering::Relaxed) {
        let Some(car) = installed_pack_cars(g).into_iter().nth(CAR.load(Ordering::Relaxed)) else { return Ok(()) };
        let model = g.vehicle_models().into_iter().find(|v| v.name_hash == car.host).map(|v| v.model).ok_or(Error::NotFound)?;
        spawn(g, model)?;
        if let Some(preset) = car.preset {
            wear_preset(g, model, preset);
        }
        return Ok(());
    }
    let Some(car) = CARS.get(CAR.load(Ordering::Relaxed)) else { return Ok(()) };
    let model = g.vehicle_models().into_iter().find(|v| v.name_hash == car.host).map(|v| v.model).ok_or(Error::NotFound)?;
    spawn(g, model)?;
    if !car.kit.is_empty() || car.extra_part.is_some() {
        settle(g, model, car.kit, car.extra_part);
    }
    Ok(())
}

/// Takes the host car's body-kit parts off the spawned car once it is out (the game fits the host's own spawn
/// configurations, whose bonnets, bumpers, spoilers and cages would show through the ported body). As the personal
/// Developer rows do: wait for the car to sit 4 s, remove the installed kit parts, then for `extra_part` repair first
/// (a repair puts it back) and remove it after.
fn settle(g: &Game<'_>, model: Model, kit: &'static [u32], extra_part: Option<u32>) {
    let (mut waited, mut seen_at) = (0u64, 0u64);
    g.every(250, move |g| {
        waited += 250;
        if waited > 20_000 {
            return Ok(viper::Flow::Stop);
        }
        let me = g.player()?;
        let here = me.position()?;
        let found = me.vehicle()?.filter(|v| v.model().is_ok_and(|m| m == model)).or_else(|| {
            g.vehicles()
                .into_iter()
                .filter(|v| v.model().is_ok_and(|m| m == model))
                .filter_map(|v| v.position().ok().map(|p| (p.distance(here), v)))
                .filter(|(d, _)| *d <= 30.0)
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .map(|(_, v)| v)
        });
        let Some(v) = found else { return Ok(viper::Flow::Continue) };
        if seen_at == 0 {
            seen_at = waited;
        }
        if waited - seen_at < 4_000 {
            return Ok(viper::Flow::Continue);
        }
        for i in v.custom_items().unwrap_or_default().iter().filter(|i| i.installed && kit.contains(&i.hash)) {
            let _ = v.remove_custom_item(i.hash);
        }
        if let Some(part) = extra_part {
            let _ = v.repair();
            let _ = v.remove_custom_item(part);
        }
        let _ = v.set_dirt(0.0);
        Ok(viper::Flow::Stop)
    });
}

/// Puts factory configuration `preset` on the car just spawned (the configuration that wears a pack's livery), once
/// it is out: the nearest car of that model within 30 m, after it has been there 1 s; gives up after 20 s.
pub(crate) fn wear_preset(g: &Game<'_>, model: Model, preset: u32) {
    wear_livery(g, model, preset, None)
}

/// `wear_preset`, then the body painted `paint` (sRGB): an add-on car's own livery (addons.rs). The preset brings its
/// configuration's body colour, so the car's own colour goes back on after it, and once more a second later.
pub(crate) fn wear_livery(g: &Game<'_>, model: Model, preset: u32, paint: Option<[u8; 3]>) {
    let (mut waited, mut seen_at) = (0u64, 0u64);
    g.every(250, move |g| {
        waited += 250;
        if waited > 20_000 {
            return Ok(viper::Flow::Stop);
        }
        let me = g.player()?;
        let here = me.position()?;
        let found = me.vehicle()?.filter(|v| v.model().is_ok_and(|m| m == model)).or_else(|| {
            g.vehicles()
                .into_iter()
                .filter(|v| v.model().is_ok_and(|m| m == model))
                .filter_map(|v| v.position().ok().map(|p| (p.distance(here), v)))
                .filter(|(d, _)| *d <= 30.0)
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .map(|(_, v)| v)
        });
        let Some(v) = found else { return Ok(viper::Flow::Continue) };
        if seen_at == 0 {
            seen_at = waited;
        }
        if waited - seen_at < 1_000 {
            return Ok(viper::Flow::Continue);
        }
        let Ok(h) = v.handle() else { return Ok(viper::Flow::Stop) };
        let mut a = viper::commands::Args::new();
        a.handle(h).u32(preset);
        // SAFETY: (vehicle, preset hash) by its table id, as the police preset rows; the handle is a live car's.
        let sent = unsafe { g.call_by_hash(CMD_APPLY_FACTORY_PRESET, &a, 0) }.is_some();
        viper::log!("extra: pack car preset {preset:08x} sent ({sent})");
        if let Some(c) = paint {
            let said = crate::custom::repaint(g, &v, "livery colour", c);
            viper::log!("extra: livery colour {c:02x?}: {said}");
            let addr = v.address();
            g.after(1_000, move |g| {
                if let Some(v) = g.vehicles().into_iter().find(|v| v.address() == addr) {
                    let _ = crate::custom::repaint(g, &v, "livery colour (again)", c);
                }
                Ok(())
            });
        }
        Ok(viper::Flow::Stop)
    });
}

/// The Pfister Comet's (comet7) body-kit customisation items: bonnets, bumper kits, splitters, diffusers, spoilers,
/// towing eyes, roll cage, race seats (vehicles.json; as the personal Developer page's GT3 RS row).
const GT3RS_KIT: &[u32] = &[0x00b3948f, 0x017832a4, 0x090a2f6e, 0x099024cc, 0x2205e453, 0x31ba3175, 0x342c0a07, 0x3855d9d4, 0x3de51923, 0x3e084a11, 0x3e53fa4d, 0x43fd92b4, 0x4481265b, 0x4662c442, 0x493fbd40, 0x49c07ca9, 0x4b78b8b3, 0x584398fb, 0x60095579, 0x63eb7789, 0x6520da88, 0x68e057fa, 0x6a292f05, 0x6fa6fca6, 0x7ac793b4, 0x81e251e4, 0x8eadc7cd, 0x8f2d6c7a, 0x8fa2b4a9, 0x983840b2, 0x9e590ad1, 0x9f074fbc, 0xa5e2658c, 0xa9d0e905, 0xab9f255d, 0xb83e0b7b, 0xc92dc304, 0xcd4dc89f, 0xcee5acc6, 0xd7404bdb, 0xe258d8be, 0xe2749307, 0xe608f6d4, 0xf1521a1c, 0xf2618d5e, 0xfaeb0d88];
/// The Ocelot Jugular's body-kit items (spoilers, bonnet, splitters, diffusers, roof scoop, cage), as the AMG row.
const AMG_KIT: &[u32] = &[0x00df4359, 0x03414fe3, 0x090a2f6e, 0x13a14ab8, 0x2a3d6770, 0x329d5295, 0x37caabcb, 0x3de51923, 0x4307320a, 0x4481265b, 0x465297f3, 0x4662c442, 0x46f2524a, 0x4b901af4, 0x523890c5, 0x5857d04b, 0x5d1abe09, 0x5d677f34, 0x64d036f6, 0x650aa1eb, 0x687bbd4b, 0x6d6bfe54, 0x6fa6fca6, 0x7647d838, 0x76d94588, 0x78f39de2, 0x81e251e4, 0x8f2d6c7a, 0x92d66745, 0x946de78b, 0x955f56b9, 0x9a5e8c92, 0x9d03b32f, 0x9e590ad1, 0x9f67fb04, 0xa07d2b90, 0xa5c11e66, 0xa5e2658c, 0xa695e79f, 0xa795a526, 0xa9e18ff7, 0xab9f255d, 0xcacd4180, 0xd7404bdb, 0xdc702109, 0xe089ac2f, 0xe2749307, 0xe4ffc56e, 0xea874d0d, 0xeb394353, 0xeba9133f, 0xf0068383, 0xf886ed50, 0xfd217241];

pub fn toggled(g: &Game<'_>, _menu: &mut Menu, page: u32, row: usize, on: bool) -> Result<()> {
    if page == SHIRT_PAGE && row == SHIRT_ROW_WEAR {
        if on {
            rm_shirt_on(g)?
        } else {
            rm_shirt_off(g)?
        }
    } else if page == HUD_PAGE && row == HUD_ROW_SHOW {
        let text = alloc::format!("on={}\r\n", on as u8);
        g.write_mod_file(HUD_FILE, text.as_bytes())?;
        viper::log!("extra: hud {}", if on { "on" } else { "off" });
    }
    Ok(())
}

/// Whether the HUD is on: the plugin writes on=0 at each game start, the toggle writes on=1.
fn hud_on(g: &Game<'_>) -> bool {
    g.read_mod_text(HUD_FILE).unwrap_or_default().lines().any(|l| l.trim() == "on=1")
}

fn hud_page(g: &Game<'_>) -> Page {
    Page::new(
        HUD_PAGE,
        HUD_NAME,
        alloc::vec![Row::toggle("Show HUD", hud_on(g)).description(
            "A roleplay HUD over the game: speed, fuel and street in a car, health and armour, a round minimap of Leonida with your waypoint. Off hides it."
        )],
    )
}

fn shirt_page() -> Page {
    Page::new(
        SHIRT_PAGE,
        SHIRT_NAME,
        alloc::vec![Row::toggle("Wear it", RM_ON.load(Ordering::Relaxed)).description(
            "Jason wears the Real Madrid home shirt with MBAPPE 10: your top, jacket or full-body outfit comes off and the shirt goes on. Off puts your clothes back."
        )],
    )
}

/// The Mbappe shirt: Jason's sports tee tshirtsports_mr1_001 (item 4cde554c, preset d8567910) wears the Real Madrid
/// jersey once the launcher installed the item (its data.rpf preset uses decoration 5d477fda, whose texture in
/// decorations_0_3.ttpf is the jersey on UV3). On: every top, outer, full-body, gilet and torso armour item Jason
/// wears comes off and the tee goes on; off: the tee comes off and those items go back on. First made on the
/// personal Developer page and confirmed in game (2026-12-06).
const RM_SHIRT: u32 = 0x4cde554c;
/// Every top/outer/full/gilet/armortorso item of player_story000_01 (SixNG ped-parts), minus the tee.
const RM_TOPS: &[u32] = &[
    0x024fa33c, 0x028692f9, 0x03fc7fc1, 0x0516a00e, 0x07a56dba, 0x0810dda9, 0x0b83a3f0, 0x0db4911c, 0x0ee1c578, 0x14f5b874,
    0x186b6852, 0x19895b59, 0x19eb6048, 0x1da98913, 0x2219dcc4, 0x24323a74, 0x2a434c52, 0x2b0a9b2d, 0x2c4957b3, 0x2f3c502c,
    0x31747345, 0x37291f24, 0x3cb0712c, 0x3ef8012c, 0x40845b23, 0x4236d4c5, 0x4336a5cf, 0x446da60c, 0x46127608, 0x4636b7cd,
    0x48fc8111, 0x4c22a5e7, 0x4f96eaf5, 0x51bf2f7e, 0x522b554f, 0x53d7380e, 0x5d17c2fa, 0x5eeafd66, 0x6042df35, 0x608a5f98,
    0x617b7080, 0x633940b9, 0x64dd5a9b, 0x65181c04, 0x692a9f4d, 0x6a97658e, 0x6be78b02, 0x6e7f7bae, 0x721fedca, 0x72b38006,
    0x7354430c, 0x7641dbfb, 0x7e14276e, 0x82c4094b, 0x858eaa22, 0x9319f3ea, 0x9519b992, 0x953ba154, 0x975df912, 0x98f34eb2,
    0x9d56053b, 0x9e43009e, 0xa0a62666, 0xa4dd177d, 0xa8cd0d66, 0xa981a06b, 0xa9f2d41c, 0xad72fb7e, 0xae054d1c, 0xae080664,
    0xafec22c6, 0xb0e83f77, 0xb244e386, 0xb3a4937e, 0xb5eedcd7, 0xb7c5501d, 0xb7e76c0a, 0xbe83605b, 0xbec96d09, 0xc33746a1,
    0xc4132fdc, 0xcc6500aa, 0xcca1dbf9, 0xd4e2c10d, 0xd673ee71, 0xd8f19181, 0xd91ed529, 0xdcdf535e, 0xdd10f442, 0xdd1de611,
    0xde72c037, 0xe0b76456, 0xe45f1913, 0xea18a12e, 0xee4f4831, 0xf03ef4fc, 0xf09bc121, 0xf622a7d4, 0xf81cf70e, 0xf88f4bc5,
    0xfa02d7a5, 0xfbb41b17, 0xfe635241, 0xfe765e22, 0xfed108bc,
];
/// The variant every item of Jason's own wardrobe is worn with: joaat("base") (seen in game, 2026-12-06: all but
/// one of his 43 worn items carry it; adding the tee with variant 0 was refused).
const RM_BASE: u32 = 0x44e21c90;
/// A jacket of Jason's wardrobe (jacketbomber_mr1_005, layer "outer"), only ever added to a scratch copy: the item
/// it pushes out of that copy is the jacket he wears now, whatever pack it comes from.
const RM_PROBE_OUTER: u32 = 0x9e43009e;
/// A top of his wardrobe (tanktopcasual_mr1_000, layer "top"), the same way for the shirt he wears.
const RM_PROBE_TOP: u32 = 0x0db4911c;
static RM_ON: AtomicBool = AtomicBool::new(false);
/// What Jason wore before (captured, never streamed): applied as it is when the shirt comes off, so 1:1.
static RM_SAVED: sys::Mutex<Option<Outfit>> = sys::Mutex::new(None);
/// The same, held (streamed) while the tee is on, so items only his creation had loaded stay in.
static RM_HELD: sys::Mutex<Option<Outfit>> = sys::Mutex::new(None);

fn rm_list(items: &[OutfitItem]) -> alloc::string::String {
    let v: Vec<alloc::string::String> = items.iter().map(|i| alloc::format!("{:08x}:{:x}", i.hash, i.variant)).collect();
    v.join(" ")
}

fn rm_minus(a: &[OutfitItem], b: &[OutfitItem]) -> Vec<OutfitItem> {
    a.iter().filter(|i| !b.iter().any(|j| j.hash == i.hash)).copied().collect()
}

/// References from Jason's wardrobe (SixNG ped-parts slots), to find which item-definition field tells a garment's
/// slot: shirts, jackets, trousers, shoes.
const RM_REF_TOP: &[u32] = &[0x4cde554c, 0x0810dda9, 0x7641dbfb, 0xbec96d09, 0x186b6852, 0x5d17c2fa];
const RM_REF_OUTER: &[u32] = &[0x522b554f, 0x9519b992, 0x9e43009e, 0x446da60c, 0xc33746a1, 0x4c22a5e7];
const RM_REF_BOTTOM: &[u32] = &[0x278b48a0, 0x6de3646c, 0x7cd3ec69, 0xbeec3933, 0x420477ea, 0x992c932e];
const RM_REF_FEET: &[u32] = &[0xcf058940, 0xe49462f2, 0xa66d06e4, 0x01f714f7, 0xf9ea65e1, 0x1193fb76];
const RM_FEATURES: usize = 27;

/// An item's features: the 24 words of its item-definition record (0 when the game has none), then what three
/// int-only item commands answer for it (_GET_DEFAULT_ITEM_SLOT_INFO, _ITEMDATABASE_GET_FITS_SLOT_COUNT,
/// _ITEMDATABASE_GET_HAS_SLOT_COUNT).
fn rm_features(g: &Game<'_>, hash: u32) -> Option<[u32; RM_FEATURES]> {
    use viper::__private::rt::layout::game as lg;
    use viper::__private::rt::link::game_addr;
    // SAFETY: the registry global and finder are the verified sites the item API uses; the record is read only.
    let rec = unsafe {
        let reg = core::ptr::read_volatile(game_addr(lg::ITEMDEF_REGISTRY) as *const usize);
        if reg == 0 {
            return None;
        }
        let find: extern "C" fn(usize, u32) -> usize = core::mem::transmute(game_addr(lg::ITEMDEF_FIND.rva));
        find(reg, hash)
    };
    if rec == 0 {
        return None;
    }
    let mut f = [0u32; RM_FEATURES];
    for (i, w) in f.iter_mut().take(24).enumerate() {
        // SAFETY: inside the game's item record (entries are 104 bytes; the record is entry + 8).
        *w = unsafe { core::ptr::read_volatile((rec + 4 * i) as *const u32) };
    }
    let call = |h: u64, n: usize| {
        let mut a = viper::commands::Args::new();
        a.u32(hash);
        for _ in 1..n {
            a.u32(0);
        }
        // SAFETY: these commands read only ints.
        unsafe { g.call_by_hash(h, &a, 1) }.map_or(0xFFFF_FFFF, |r| r.0[0] as u32)
    };
    f[24] = call(0xA827E8BD9BAD4E2C, 3);
    f[25] = call(0x403064B9D68F2E29, 2);
    f[26] = call(0xA86288EFBB6EAF97, 2);
    Some(f)
}

/// Record word 3 is the garment's category (seen in game, 2026-12-06: tee e1452659, jacket 6f58734f, trousers
/// 53215604, shoes ce9d7306; his blazer "Black" 2e9d4408 shares the jacket's). Word 4 is the item kind (clothing
/// c2286f01). The categories of every shirt and jacket reference (and of RM_TOPS), less those of trousers and
/// shoes: what the tee replaces.
const RM_CAT: usize = 3;
const RM_KIND: usize = 4;
const RM_KIND_CLOTHING: u32 = 0xc2286f01;
fn rm_upper_cats(g: &Game<'_>) -> Vec<u32> {
    let cats = |refs: &[u32]| -> Vec<u32> {
        refs.iter().filter_map(|&h| rm_features(g, h)).filter(|x| x[RM_KIND] == RM_KIND_CLOTHING).map(|x| x[RM_CAT]).collect()
    };
    let lower: Vec<u32> = cats(RM_REF_BOTTOM).into_iter().chain(cats(RM_REF_FEET)).collect();
    let mut up: Vec<u32> = Vec::new();
    for c in cats(RM_REF_TOP).into_iter().chain(cats(RM_REF_OUTER)).chain(cats(RM_TOPS)) {
        if c != 0 && !lower.contains(&c) && !up.contains(&c) {
            up.push(c);
        }
    }
    viper::log!("rm shirt: shirt/jacket categories {:08x?}, trouser/shoe categories {:08x?}", up, lower);
    up
}

/// The items `ped`'s outfit loses when `probe` is added to a scratch copy of it (the game swaps out what shares
/// the probe's slot), or None when the game refuses the probe.
fn rm_displaced(g: &Game<'_>, ped: &Ped<'_>, probe: u32) -> Option<Vec<OutfitItem>> {
    let p = Outfit::of(g, ped).ok()?;
    let before = p.items(g);
    let r = p.add(g, OutfitItem { hash: probe, variant: RM_BASE });
    let after = p.items(g);
    p.release(g);
    match r {
        Ok(()) => Some(rm_minus(&before, &after)),
        Err(e) => {
            viper::log!("rm shirt: probe {probe:08x} refused: {e}");
            None
        }
    }
}

fn rm_shirt_on(g: &Game<'_>) -> Result<()> {
    let me = g.player()?;
    let o = Outfit::of(g, &me)?;
    let before = o.items(g);
    viper::log!("rm shirt: wearing {} items [{}]", before.len(), rm_list(&before));
    // 1) known tops/outer/full/gilets/armour of his wardrobe
    for i in before.iter().filter(|i| i.hash != RM_SHIRT && RM_TOPS.contains(&i.hash)) {
        if let Err(e) = o.remove(g, i.hash) {
            viper::log!("rm shirt: couldn't take {:08x} off the outfit: {e}", i.hash);
        }
    }
    // 2) every worn shirt or jacket, from any pack: by the item-definition field the references show is the slot
    let up = rm_upper_cats(g);
    for i in &before {
        let info = g.item_info(viper::Item::from_hash(i.hash));
        let name = info.and_then(|x| x.name).unwrap_or_default();
        let feats = rm_features(g, i.hash);
        let words = feats.map_or(alloc::string::String::from("-"), |x| {
            let w: Vec<alloc::string::String> = x.iter().map(|v| alloc::format!("{v:08x}")).collect();
            w.join(" ")
        });
        let upper = feats.is_some_and(|x| x[RM_KIND] == RM_KIND_CLOTHING && up.contains(&x[RM_CAT]));
        viper::log!("rm shirt:   item {:08x} upper {upper} \"{name}\" [{words}]", i.hash);
        if upper && i.hash != RM_SHIRT {
            let _ = o.remove(g, i.hash);
        }
    }
    // 3) the probes (an add that pushes an item out names its slot; seen in game: it doesn't, kept for the log)
    for (probe, what) in [(RM_PROBE_OUTER, "outer"), (RM_PROBE_TOP, "top")] {
        if let Some(out) = rm_displaced(g, &me, probe) {
            viper::log!("rm shirt: {what} probe pushes out [{}]", rm_list(&out));
            for i in &out {
                let _ = o.remove(g, i.hash);
            }
        }
    }
    // 4) the tee
    let mid = o.items(g);
    if !mid.iter().any(|i| i.hash == RM_SHIRT) {
        let mut r = o.add(g, OutfitItem { hash: RM_SHIRT, variant: RM_BASE });
        if r.is_err() {
            viper::log!("rm shirt: tee with variant base refused, trying variant 0");
            r = o.add(g, OutfitItem { hash: RM_SHIRT, variant: 0 });
        }
        if let Err(e) = r {
            o.release(g);
            viper::log!("rm shirt: adding the tee {RM_SHIRT:08x} failed: {e}");
            say(g, "Mbappe shirt: the game refused the shirt (see viper.log)");
            return Err(e);
        }
    }
    let after = o.items(g);
    viper::log!("rm shirt: taking off [{}]", rm_list(&rm_minus(&before, &after)));
    viper::log!("rm shirt: applying {} items [{}]", after.len(), rm_list(&after));
    // keep what he wore: captured for the 1:1 restore, and a second copy held streamed while dressed over
    if RM_SAVED.lock().is_none() {
        if let Ok(s) = Outfit::of(g, &me) {
            *RM_SAVED.lock() = Some(s);
        }
        if let Ok(h) = Outfit::of(g, &me) {
            let _ = h.stream(g);
            if let Some(old) = RM_HELD.lock().replace(h) {
                old.release(g);
            }
        }
    }
    RM_ON.store(true, Ordering::Relaxed);
    if let Err(e) = o.apply_as_is(g, &me, move |g, r| {
        o.release(g);
        viper::log!("rm shirt: on -> {r:?}");
        say(g, if r.is_ok() { "Mbappe shirt: on" } else { "Mbappe shirt: the game didn't dress Jason (see viper.log)" });
        Ok(())
    }) {
        o.release(g);
        viper::log!("rm shirt: apply failed: {e}");
        say(g, "Mbappe shirt: the game didn't dress Jason (see viper.log)");
        return Err(e);
    }
    Ok(())
}

fn rm_shirt_off(g: &Game<'_>) -> Result<()> {
    RM_ON.store(false, Ordering::Relaxed);
    let me = g.player()?;
    let held = RM_HELD.lock().take();
    let release_held = move |g: &Game<'_>| {
        if let Some(h) = held {
            h.release(g);
        }
    };
    let Some(saved) = RM_SAVED.lock().take() else {
        release_held(g);
        viper::log!("rm shirt: off, nothing saved to put back");
        say(g, "Mbappe shirt: off");
        return Ok(());
    };
    viper::log!("rm shirt: off, putting back [{}]", rm_list(&saved.items(g)));
    if let Err(e) = saved.apply_as_is(g, &me, move |g, r| {
        saved.release(g);
        release_held(g);
        viper::log!("rm shirt: off -> {r:?}");
        say(g, "Mbappe shirt: off");
        Ok(())
    }) {
        saved.release(g);
        release_held(g);
        viper::log!("rm shirt: off apply failed: {e}");
        return Err(e);
    }
    Ok(())
}
