//! Chaos mode (World > Chaos): every few seconds a random effect hits the world or the player. With
//! chat voting on, viewers pick it instead: each round offers three effects, viewers type `1`, `2` or
//! `3`, and the one with the most votes (one per viewer, the last counts) runs when the round ends.
//!
//! Chat sources: Twitch is read here (`twitch_channel` in viper.toml's `[mod]` section). Kick and
//! Rumble serve their chat only over TLS, which this mod can't speak, so the FurrVI launcher reads them
//! and hands the messages over in `shvi\chaos_chat.txt` (`platform<TAB>user<TAB>text` lines, written
//! only when the file doesn't exist; read and deleted here), the same handshake as SHVI's command file.
//!
//! On screen: a vote panel on the right (`Game::set_vote_panel`): the round's three effects as bars
//! that fill with their share of the votes, the vote count and the seconds left; the winner stays up
//! for a moment before the next round. Without voting it shows the countdown to the next effect.
//!
//! Every effect has a check that it can run right now (in a vehicle, cars nearby, a waypoint set...),
//! and only effects that pass are offered or picked, so what chat votes for is what happens. Effects
//! use VIper's own commands; the few SHVI ones are features SHVI rates corroborated. Removed after the
//! 2026-11-29 test: "Jump" (a single hop, nothing to see) and the SHVI "Flying cars" (parked cars
//! ignored the velocity; now VIper lifts each car first).

use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;

use viper::{camera::shake, Flow, Game, Result, Seat, TaskId, Vec3, Weapon};

use crate::twitch::{vote_of, Chat};

/// Seconds between effects (or the length of a voting round).
pub const INTERVALS: [u64; 5] = [10, 20, 30, 45, 60];
pub const DEFAULT_INTERVAL: usize = 2;
const OPTIONS: usize = 3;
/// How long the winner stays on the panel before the next round opens.
const RESULT_MS: u64 = 3_000;
/// Chat the launcher hands over (Kick, Rumble): beside the running game, in the game folder the
/// launcher writes to (a path fixed to one PC was removed for the public release, 2026-11-29).
const BRIDGE: &str = r"shvi\chaos_chat.txt";

/// Chat lines the launcher left: `(platform:user, text)`. The file is deleted once read.
fn bridge_messages() -> Vec<(String, String)> {
    use viper::__private::rt::sys::{self, WidePath};
    let dir = sys::exe_dir();
    if dir.is_empty() {
        return Vec::new();
    }
    let path = WidePath::join(&[&dir], BRIDGE);
    let Some(data) = sys::read_file(&path, 1 << 20) else { return Vec::new() };
    sys::delete_file(&path);
    String::from_utf8_lossy(&data)
        .lines()
        .filter_map(|l| {
            let mut it = l.splitn(3, '\t');
            let (platform, user, text) = (it.next()?, it.next()?, it.next()?);
            Some((format!("{platform}:{user}"), String::from(text)))
        })
        .collect()
}

/// An effect: its name, whether it can run now, and what it does.
pub struct Effect {
    pub name: &'static str,
    ready: fn(&Game<'_>, &Shared) -> bool,
    run: fn(&Game<'_>, &Shared) -> Result<()>,
}

fn rand(g: &Game<'_>, n: usize) -> usize {
    let mut x = g.now_ms().wrapping_mul(0x2545_F491_4F6C_DD1D) ^ 0x9E37_79B9_7F4A_7C15;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    (x % n.max(1) as u64) as usize
}

/// A second, different random number from `rand` in the same millisecond.
fn rand2(g: &Game<'_>, n: usize, salt: u64) -> usize {
    let mut x = (g.now_ms() ^ salt.wrapping_mul(0xA24B_AED4_963E_E407)).wrapping_add(0x9E37_79B9);
    x ^= x >> 33;
    x = x.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    x ^= x >> 33;
    (x % n.max(1) as u64) as usize
}

fn always(_: &Game<'_>, _: &Shared) -> bool {
    true
}

fn alive(g: &Game<'_>, _: &Shared) -> bool {
    g.player().is_ok_and(|p| p.is_alive())
}

fn in_vehicle(g: &Game<'_>, s: &Shared) -> bool {
    alive(g, s) && g.player().is_ok_and(|p| p.vehicle().ok().flatten().is_some())
}

fn on_foot(g: &Game<'_>, s: &Shared) -> bool {
    alive(g, s) && g.player().is_ok_and(|p| p.vehicle().ok().flatten().is_none())
}

/// How far car effects look for cars (16:53: Flying Cars was offered, but no car was within 60 m when
/// the vote closed).
const CAR_RANGE: f32 = 150.0;

fn cars_near(g: &Game<'_>, _: &Shared) -> bool {
    g.nearby_vehicles(CAR_RANGE).is_ok_and(|v| !v.is_empty())
}

fn peds_near(g: &Game<'_>, _: &Shared) -> bool {
    g.nearby_peds(40.0).is_ok_and(|v| !v.is_empty())
}

/// Runs `f` after `ms`, ignoring its result (the effect is over or undone then).
fn later(g: &Game<'_>, ms: u64, f: impl FnOnce(&Game<'_>) + 'static) {
    let mut f = Some(f);
    g.after(ms, move |g| {
        if let Some(f) = f.take() {
            f(g);
        }
        Ok(())
    });
}

/// Logs after `ms` whether the effect did what it should, for tuning.
fn check(g: &Game<'_>, ms: u64, name: &'static str, ok: impl FnOnce(&Game<'_>) -> bool + 'static) {
    later(g, ms, move |g| {
        if ok(g) {
            viper::log!("chaos: {name}: done");
        } else {
            viper::log!("chaos: {name}: NO VISIBLE EFFECT (check this effect)");
        }
    });
}

/// Moves the player (and the car they sit in) to `to`.
fn move_player(g: &Game<'_>, to: Vec3) -> Result<()> {
    let me = g.player()?;
    match me.vehicle()? {
        Some(v) => v.set_position(to),
        None => me.teleport(to),
    }
}

/// A random spot 300-2,500 m away where a ped stands (on a street or path, so on solid ground).
fn far_spot(g: &Game<'_>) -> Option<Vec3> {
    let here = g.player().ok()?.position().ok()?;
    let spots: Vec<Vec3> = g
        .peds()
        .into_iter()
        .filter(|p| p.vehicle().ok().flatten().is_none())
        .filter_map(|p| p.position().ok())
        .filter(|at| (300.0..2500.0).contains(&at.distance(here)))
        .collect();
    spots.get(rand(g, spots.len())).map(|&at| at + Vec3::new(1.5, 0.0, 0.5))
}

fn land_vehicles(g: &Game<'_>) -> Vec<viper::Model> {
    g.vehicle_models()
        .into_iter()
        .filter(|m| !m.name.is_empty() && !matches!(crate::logic::vehicle_class(m.name_hash, m.name_label), 14 | 15 | 16 | 21))
        .map(|m| m.model)
        .collect()
}

pub static EFFECTS: &[Effect] = &[
    Effect { name: "Slow Motion", ready: always, run: |g, _| {
        g.set_slow_motion(Some(0.3))?;
        later(g, 8_000, |g| { let _ = g.set_slow_motion(None); });
        Ok(())
    } },
    Effect { name: "Random Weather", ready: always, run: |g, _| {
        let types = g.weather_types();
        let &(h, _) = types.get(rand(g, types.len())).ok_or(viper::Error::NotFound)?;
        g.set_weather(h)
    } },
    Effect { name: "Time Warp", ready: always, run: |g, _| {
        g.set_clock_seconds(((g.clock_seconds() / 3600 + 8 + rand(g, 9) as u32) % 24) * 3600);
        Ok(())
    } },
    Effect { name: "Random Weapon", ready: alive, run: |g, _| {
        let me = g.player()?;
        let all: Vec<Weapon> = g.weapons().into_iter().filter(|w| !w.name.is_empty()).map(|w| w.weapon).collect();
        // Some weapons don't fit this character's inventory: try a few.
        for k in 0..8 {
            if let Some(&w) = all.get(rand2(g, all.len(), k)) {
                if me.give_weapon(w, 250).is_ok() {
                    let _ = me.select_weapon(w);
                    return Ok(());
                }
            }
        }
        Err(viper::Error::Refused("no weapon fitted"))
    } },
    Effect { name: "Disarmed", ready: alive, run: |g, _| g.player()?.remove_all_weapons().map(|_| ()) },
    Effect { name: "Super Sprint", ready: on_foot, run: |g, _| {
        g.player()?.set_run_speed(1.5)?;
        later(g, 20_000, |g| { let _ = g.player().and_then(|p| p.set_run_speed(1.0)); });
        Ok(())
    } },
    Effect { name: "Full Heal", ready: alive, run: |g, _| g.player()?.heal() },
    Effect { name: "1 HP", ready: alive, run: |g, _| {
        g.player()?.set_health(1)?;
        check(g, 1_000, "1 HP", |g| g.player().and_then(|p| p.health()).is_ok_and(|h| h <= 10));
        Ok(())
    } },
    Effect { name: "God Mode (30s)", ready: alive, run: |g, _| {
        g.player()?.set_invincible(true)?;
        later(g, 30_000, |g| { let _ = g.player().and_then(|p| p.set_invincible(false)); });
        Ok(())
    } },
    Effect { name: "Infinite Ammo (30s)", ready: alive, run: |g, _| {
        g.player()?.set_infinite_ammo(true)?;
        later(g, 30_000, |g| { let _ = g.player().and_then(|p| p.set_infinite_ammo(false)); });
        Ok(())
    } },
    Effect { name: "Invisible (20s)", ready: alive, run: |g, _| {
        let me = g.player()?;
        me.entity().set_alpha(0)?;
        let address = me.address();
        later(g, 20_000, move |g| {
            if let Some(p) = g.ped_at(address) {
                let _ = p.entity().reset_alpha();
            }
        });
        check(g, 800, "Invisible", |g| g.player().is_ok_and(|p| p.entity().alpha().is_ok_and(|a| a < 128)));
        Ok(())
    } },
    Effect { name: "Teleport To Heaven", ready: alive, run: |g, _| {
        let at = g.player()?.position()?;
        move_player(g, at + Vec3::new(0.0, 0.0, 350.0))?;
        check(g, 800, "Teleport To Heaven", move |g| g.player().and_then(|p| p.position()).is_ok_and(|p| p.z > at.z + 100.0));
        Ok(())
    } },
    Effect { name: "Teleport Somewhere Random", ready: |g, s| alive(g, s) && far_spot(g).is_some(), run: |g, _| {
        let to = far_spot(g).ok_or(viper::Error::NotFound)?;
        let from = g.player()?.position()?;
        move_player(g, to)?;
        check(g, 1_000, "Teleport Somewhere Random", move |g| g.player().and_then(|p| p.position()).is_ok_and(|p| p.distance(from) > 200.0));
        Ok(())
    } },
    Effect { name: "Teleport To Waypoint", ready: |g, s| on_foot(g, s) && g.waypoint().is_some(), run: |g, _| g.player()?.teleport_to_waypoint() },
    Effect { name: "Spawn Random Vehicle", ready: alive, run: |g, _| {
        let models = land_vehicles(g);
        let &m = models.get(rand(g, models.len())).ok_or(viper::Error::NotFound)?;
        crate::spawn(g, m)?;
        check(g, 6_000, "Spawn Random Vehicle", |g| g.player().is_ok_and(|p| p.vehicle().ok().flatten().is_some()));
        Ok(())
    } },
    Effect { name: "Carjack Nearest Car", ready: |g, s| on_foot(g, s) && g.nearby_vehicles(40.0).is_ok_and(|v| !v.is_empty()), run: |g, _| {
        let me = g.player()?;
        let v = g.nearby_vehicles(40.0)?.into_iter().next().ok_or(viper::Error::NotFound)?;
        me.put_in_vehicle(&v, Seat::Driver)?;
        check(g, 1_000, "Carjack Nearest Car", |g| g.player().is_ok_and(|p| p.vehicle().ok().flatten().is_some()));
        Ok(())
    } },
    Effect { name: "Kicked Out Of The Car", ready: in_vehicle, run: |g, _| g.player()?.warp_out() },
    Effect { name: "Vehicle Boost", ready: in_vehicle, run: |g, _| {
        let me = g.player()?;
        let v = me.vehicle()?.ok_or(viper::Error::Refused("not in a vehicle"))?;
        v.boost(60.0)
    } },
    Effect { name: "Rocket Car", ready: in_vehicle, run: |g, _| {
        let me = g.player()?;
        let v = me.vehicle()?.ok_or(viper::Error::Refused("not in a vehicle"))?;
        let at = v.position()?;
        v.set_position(at + Vec3::new(0.0, 0.0, 1.5))?;
        v.set_velocity(Vec3::new(0.0, 0.0, 35.0))
    } },
    Effect { name: "Yeet", ready: alive, run: |g, _| {
        let at = g.player()?.position()?;
        move_player(g, at + Vec3::new(0.0, 0.0, 40.0))
    } },
    Effect { name: "Flying Cars", ready: cars_near, run: |g, _| {
        let cars = g.nearby_vehicles(CAR_RANGE)?;
        let n = cars.len();
        for v in cars.iter().take(12) {
            if let Ok(at) = v.position() {
                let _ = v.set_position(at + Vec3::new(0.0, 0.0, 1.0));
            }
            let _ = v.set_velocity(Vec3::new(0.0, 0.0, 28.0));
        }
        viper::log!("chaos: Flying Cars: lifted {} of {n} cars", n.min(12));
        Ok(())
    } },
    // SHVI's world.explodevehicles: confirmed working in game (2026-11-29).
    Effect { name: "Exploding Cars", ready: cars_near, run: |g, _| {
        crate::shvi::send(g, b"world.explodevehicles\r\n");
        Ok(())
    } },
    Effect { name: "Air Strike", ready: alive, run: |g, _| {
        let at = g.player()?.position()?;
        for k in 0..6u64 {
            // Eight compass directions (no trig in no_std), 8-21 m out.
            const DIRS: [(f32, f32); 8] = [(1.0, 0.0), (0.707, 0.707), (0.0, 1.0), (-0.707, 0.707), (-1.0, 0.0), (-0.707, -0.707), (0.0, -1.0), (0.707, -0.707)];
            let (dx, dy) = DIRS[rand2(g, 8, k)];
            let d = 8.0 + rand2(g, 14, k + 100) as f32;
            let spot = at + Vec3::new(dx * d, dy * d, 0.0);
            later(g, k * 450, move |g| { let _ = g.add_explosion(spot, 0, 1.0, true, false, 1.5); });
        }
        Ok(())
    } },
    Effect { name: "Lightning Strike", ready: alive, run: |g, _| {
        g.lightning_flash();
        let at = g.player()?.ahead(10.0)?;
        g.add_explosion(at, 0, 0.5, true, false, 2.0)
    } },
    Effect { name: "Set On Fire", ready: on_foot, run: |g, _| {
        g.player()?.start_fire()?;
        check(g, 1_000, "Set On Fire", |g| g.player().and_then(|p| p.is_on_fire()).unwrap_or(false));
        Ok(())
    } },
    // Not while the menu's Never wanted is on (the wanted level can't rise then).
    Effect { name: "Five Stars", ready: |g, s| alive(g, s) && g.max_wanted_level() > 0, run: |g, _| {
        g.player()?.set_wanted_level(5)?;
        check(g, 1_000, "Five Stars", |g| g.player().and_then(|p| p.wanted_level()).is_ok_and(|w| w >= 3));
        Ok(())
    } },
    Effect { name: "Cops Forgive You", ready: |g, _| g.player().and_then(|p| p.wanted_level()).is_ok_and(|w| w > 0), run: |g, _| g.player()?.clear_wanted_level() },
    Effect { name: "Mass Panic", ready: peds_near, run: |g, _| {
        crate::shvi::send(g, b"world.flee on\r\n");
        later(g, 15_000, |g| crate::shvi::send(g, b"world.flee off\r\n"));
        Ok(())
    } },
    Effect { name: "Everyone Drops Dead", ready: peds_near, run: |g, _| {
        let peds = g.nearby_peds(40.0)?;
        let killed = peds.iter().take(15).filter(|p| p.kill().is_ok()).count();
        if killed == 0 {
            return Err(viper::Error::Refused("no ped could be killed"));
        }
        Ok(())
    } },
    Effect { name: "Clean Sweep", ready: always, run: |g, _| g.clear_area(80.0).map(|_| ()) },
    Effect { name: "Earthquake", ready: always, run: |g, _| {
        g.shake_gameplay_camera(shake::HAND, 4.0)?;
        later(g, 10_000, |g| g.stop_shaking_gameplay_camera());
        Ok(())
    } },
    Effect { name: "Drunk Mode", ready: always, run: |g, _| {
        g.shake_gameplay_camera(shake::DRUNK, 2.5)?;
        later(g, 20_000, |g| g.stop_shaking_gameplay_camera());
        Ok(())
    } },
    Effect { name: "Random Character", ready: |g, s| on_foot(g, s) && s.borrow().character.is_some(), run: |g, s| {
        let ch = s.borrow().character.clone().ok_or(viper::Error::NotFound)?;
        let list = crate::character::cast_list(g, &ch, "");
        let &i = list.get(rand(g, list.len())).ok_or(viper::Error::NotFound)?;
        crate::character::switch_to_cast(g, &ch, i);
        Ok(())
    } },
];

#[derive(Default)]
pub struct ChaosState {
    pub on: bool,
    pub interval: usize,
    pub twitch: bool,
    pub channel: Option<String>,
    /// The stream's delay behind the game (`vote_delay_secs` in viper.toml): each voting round waits
    /// this much longer for votes.
    pub vote_delay: u64,
    chat: Option<Chat>,
    task: Option<TaskId>,
    next_at: u64,
    /// The effects of the open vote, and each voter's pick.
    options: Vec<usize>,
    votes: Vec<(String, usize)>,
    /// The last round's result on the panel until this time; the next round opens then.
    result_until: u64,
    result: String,
    last: String,
    /// Set model's state, for "Random Character".
    character: Option<crate::character::Shared>,
    pub status: String,
    pub version: u32,
}

impl ChaosState {
    /// Whether Twitch confirmed the channel join.
    pub fn twitch_live(&self) -> bool {
        self.chat.as_ref().is_some_and(|c| c.joined())
    }
}

pub type Shared = Rc<RefCell<ChaosState>>;

pub fn new(channel: Option<String>, vote_delay: u64) -> Shared {
    Rc::new(RefCell::new(ChaosState { interval: DEFAULT_INTERVAL, channel, vote_delay, ..Default::default() }))
}

/// Gives Chaos access to Set model (for "Random Character").
pub fn attach_character(st: &Shared, ch: crate::character::Shared) {
    st.borrow_mut().character = Some(ch);
}

fn status(st: &Shared, text: String) {
    viper::log!("chaos: {text}");
    let mut s = st.borrow_mut();
    s.status = text;
    s.version = s.version.wrapping_add(1);
}

/// The effects that can run right now.
fn ready_effects(g: &Game<'_>, st: &Shared) -> Vec<usize> {
    (0..EFFECTS.len()).filter(|&i| (EFFECTS[i].ready)(g, st)).collect()
}

/// Runs effect `first`, or if it can't run now (or fails), the next one that can. Returns its name.
pub fn run(g: &Game<'_>, st: &Shared, first: usize) -> Option<&'static str> {
    for k in 0..EFFECTS.len() {
        let e = &EFFECTS[(first + k) % EFFECTS.len()];
        if !(e.ready)(g, st) {
            continue;
        }
        match (e.run)(g, st) {
            Ok(()) => {
                viper::log!("chaos: ran {}", e.name);
                return Some(e.name);
            }
            Err(err) => viper::log!("chaos: {} failed: {err}", e.name),
        }
    }
    None
}

/// Whether effect `i` can run right now.
pub fn ready(g: &Game<'_>, st: &Shared, i: usize) -> bool {
    EFFECTS.get(i).is_some_and(|e| (e.ready)(g, st))
}

/// Runs exactly effect `i` (World > Chaos > Try an effect), no stand-in.
pub fn try_one(g: &Game<'_>, st: &Shared, i: usize) {
    let Some(e) = EFFECTS.get(i) else { return };
    if !(e.ready)(g, st) {
        return status(st, format!("{} can't run right now", e.name));
    }
    match (e.run)(g, st) {
        Ok(()) => {
            status(st, format!("Ran {} (viper.log says if it had no visible effect)", e.name));
        }
        Err(err) => status(st, format!("{} failed: {err}", e.name)),
    }
}

/// Runs a random effect now.
pub fn trigger(g: &Game<'_>, st: &Shared) {
    let ready = ready_effects(g, st);
    let first = ready.get(rand(g, ready.len())).copied().unwrap_or(0);
    match run(g, st, first) {
        Some(name) => {
            st.borrow_mut().last = String::from(name);
            status(st, format!("Last effect: {name}"));
        }
        None => status(st, String::from("No effect could run right now")),
    }
}

fn open_vote(g: &Game<'_>, st: &Shared) {
    let mut pool = ready_effects(g, st);
    let mut picks: Vec<usize> = Vec::new();
    let mut k = 0u64;
    while picks.len() < OPTIONS && !pool.is_empty() {
        let i = pool.remove(rand2(g, pool.len(), k));
        picks.push(i);
        k += 1;
    }
    let line = picks.iter().enumerate().map(|(n, &e)| format!("{} {}", n + 1, EFFECTS[e].name)).collect::<Vec<_>>().join("  |  ");
    let mut s = st.borrow_mut();
    s.options = picks;
    s.votes.clear();
    drop(s);
    status(st, format!("Vote open: {line}"));
}

fn tally(st: &Shared) -> [usize; OPTIONS] {
    let mut count = [0usize; OPTIONS];
    for (_, v) in &st.borrow().votes {
        if *v < OPTIONS {
            count[*v] += 1;
        }
    }
    count
}

fn close_vote(g: &Game<'_>, st: &Shared) {
    let options = st.borrow().options.clone();
    if options.is_empty() {
        return;
    }
    let count = tally(st);
    let total: usize = count.iter().sum();
    let best = *count.iter().take(options.len()).max().unwrap_or(&0);
    let tied: Vec<usize> = (0..options.len()).filter(|&k| count[k] == best).collect();
    let mut pick = tied[rand(g, tied.len())];
    let wanted = EFFECTS[options[pick]].name;
    // The winner first, then the other shown options by votes: chat only gets an effect it didn't see
    // when none of the three can run.
    let mut order: Vec<usize> = (0..options.len()).filter(|&k| k != pick).collect();
    order.sort_by(|a, b| count[*b].cmp(&count[*a]));
    order.insert(0, pick);
    let mut ran = None;
    for &k in &order {
        let e = &EFFECTS[options[k]];
        if !(e.ready)(g, st) {
            viper::log!("chaos: {} can't run right now", e.name);
            continue;
        }
        match (e.run)(g, st) {
            Ok(()) => {
                viper::log!("chaos: ran {}", e.name);
                ran = Some(e.name);
                pick = k;
                break;
            }
            Err(err) => viper::log!("chaos: {} failed: {err}", e.name),
        }
    }
    if ran.is_none() {
        ran = run(g, st, options[pick]);
    }
    let text = match ran {
        Some(name) if name == wanted => format!("{name} ({} of {total} votes)", count[pick]),
        Some(name) => format!("{wanted} couldn't run, so: {name}"),
        None => String::from("nothing could run"),
    };
    // The result panel: every option with its final share, the winner marked.
    let names: Vec<&str> = options.iter().map(|&e| EFFECTS[e].name).collect();
    let panel = crate::logic::vote_panel_spec(&format!("Chat picked: {}", ran.unwrap_or("nothing")), &names, &count[..options.len()], Some(pick));
    {
        let mut s = st.borrow_mut();
        s.options.clear();
        s.result = panel;
        s.result_until = g.now_ms() + RESULT_MS;
        if let Some(name) = ran {
            s.last = String::from(name);
        }
    }
    status(st, format!("Chat picked: {text}"));
}

fn count(st: &Shared, msgs: Vec<(String, String)>) {
    let mut s = st.borrow_mut();
    if s.options.is_empty() {
        return;
    }
    for (user, text) in msgs {
        if let Some(v) = vote_of(&text, OPTIONS) {
            s.votes.retain(|e| e.0 != user);
            s.votes.push((user, v));
        }
    }
}

/// What the vote panel shows now.
fn panel(g: &Game<'_>, st: &Shared) -> String {
    let s = st.borrow();
    let now = g.now_ms();
    if !s.on {
        return String::new();
    }
    if now < s.result_until {
        return s.result.clone();
    }
    let secs = s.next_at.saturating_sub(now).div_ceil(1000);
    if s.twitch {
        if s.options.is_empty() {
            return String::new();
        }
        drop(s);
        let count = tally(st);
        let s = st.borrow();
        let total: usize = count.iter().sum();
        let names: Vec<&str> = s.options.iter().map(|&e| EFFECTS[e].name).collect();
        return crate::logic::vote_panel_spec(&format!("Votes: {total}   {secs}s"), &names, &count[..names.len()], None);
    }
    let round = INTERVALS[s.interval] * 1000;
    let left = s.next_at.saturating_sub(now);
    let frac = 1.0 - (left as f32 / round as f32).clamp(0.0, 1.0);
    let last = if s.last.is_empty() { String::from("Chaos is on") } else { format!("Last: {}", s.last) };
    format!("Next chaos in {secs}s\n{last}\t{frac:.3}")
}

fn tick(g: &Game<'_>, st: &Shared) {
    // Chat first: collect votes, notice a dropped connection.
    let polled = st.borrow_mut().chat.as_mut().map(|c| c.poll());
    match polled {
        Some(Ok(msgs)) => count(st, msgs.into_iter().map(|(u, t)| (format!("twitch:{u}"), t)).collect()),
        Some(Err(e)) => {
            st.borrow_mut().chat = None;
            status(st, format!("Twitch: {e}; Kick and Rumble votes still count"));
        }
        None => {}
    }
    if st.borrow().twitch {
        let bridged = bridge_messages();
        if !bridged.is_empty() {
            count(st, bridged);
        }
    }
    let now = g.now_ms();
    let (secs, voting, delay) = {
        let s = st.borrow();
        (INTERVALS[s.interval], s.twitch, s.vote_delay)
    };
    if now >= st.borrow().next_at {
        if voting {
            let open = !st.borrow().options.is_empty();
            if open {
                // Round over: run the winner, show it, open the next round after RESULT_MS.
                close_vote(g, st);
                st.borrow_mut().next_at = now + RESULT_MS;
            } else {
                open_vote(g, st);
                st.borrow_mut().next_at = now + crate::logic::chaos_round_ms(secs, true, delay);
            }
        } else {
            st.borrow_mut().options.clear();
            trigger(g, st);
            st.borrow_mut().next_at = now + crate::logic::chaos_round_ms(secs, false, delay);
        }
    }
    g.set_vote_panel(&panel(g, st));
}

/// Switches Chaos mode on or off.
pub fn set_on(g: &Game<'_>, st: &Shared, on: bool) {
    if let Some(t) = st.borrow_mut().task.take() {
        g.cancel(t);
    }
    st.borrow_mut().on = on;
    if !on {
        st.borrow_mut().options.clear();
        g.set_vote_panel("");
        return status(st, String::from("Chaos off"));
    }
    let secs = INTERVALS[st.borrow().interval];
    st.borrow_mut().next_at = g.now_ms() + if st.borrow().twitch { 0 } else { secs * 1000 };
    let st2 = st.clone();
    let task = g.every(100, move |g| {
        tick(g, &st2);
        Ok(Flow::Continue)
    });
    st.borrow_mut().task = Some(task);
    status(st, format!("Chaos on: an effect every {secs} s ({} effects)", EFFECTS.len()));
}

/// Switches chat voting on or off. Twitch is read here when `twitch_channel` is set; Kick and Rumble
/// votes come from the launcher. `Err` only says Twitch couldn't connect (voting stays on).
pub fn set_twitch(g: &Game<'_>, st: &Shared, on: bool) -> core::result::Result<(), String> {
    if !on {
        let mut s = st.borrow_mut();
        s.twitch = false;
        s.chat = None;
        s.options.clear();
        drop(s);
        status(st, String::from("Chat voting off"));
        return Ok(());
    }
    {
        let mut s = st.borrow_mut();
        s.twitch = true;
        s.next_at = g.now_ms();
    }
    // Stale chat from before voting was on doesn't count.
    let _ = bridge_messages();
    let Some(channel) = st.borrow().channel.clone() else {
        status(st, String::from("Chat voting on: Kick and Rumble through the launcher (no twitch_channel set)"));
        return Ok(());
    };
    match Chat::connect(&channel) {
        Ok(chat) => {
            st.borrow_mut().chat = Some(chat);
            status(st, format!("Chat voting on: Twitch #{channel}, plus Kick and Rumble through the launcher"));
            Ok(())
        }
        Err(e) => {
            status(st, format!("Chat voting on, but Twitch: {e}"));
            Err(format!("Twitch: {e}; Kick and Rumble still count"))
        }
    }
}
