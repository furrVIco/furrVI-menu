//! The game, as actions see it.
//!
//! [`Game`] is a token: actions receive `&Game`, and only the runtime can make one, inside the hook
//! on the game's cheat-input handler, on VIper's home thread (see `runtime`). Every handle ([`Player`], [`Ped`], [`Vehicle`]) borrows from it, so a handle can't
//! be kept past the action that obtained it, and each handle re-checks that its entity still exists
//! before every use.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::marker::PhantomData;
use core::ops::Deref;

use viper_rt::engine::{self, Pool, VehicleParams};
use viper_rt::layout::game::{archetype, damage, vehicle_params, SEAT_DRIVER, WANTED_MAX_LEVEL as MAX_WANTED_LEVEL};
use viper_rt::math::{self, Vec3};

use crate::entity::{Entity, EntityKind};
use crate::{Error, Model, Result, Weapon};

/// How long a newly spawned vehicle waits for its physics instance before giving up.
const VEHICLE_PHYSICS_WAIT_MS: u64 = 5000;
/// How long a given weapon may take to appear in the inventory before the draw is abandoned.
const ARM_TIMEOUT_MS: u64 = 6000;
/// The time between the steps of unloading a movie (the game may still draw it for a frame or two).
const MOVIE_RELEASE_STEP_MS: u64 = 1000;
/// How often invincibility is checked and re-applied if the game changed it.
const INVINCIBLE_CHECK_MS: u64 = 1000;
const NO_DAMAGE: [f32; damage::TYPES] = [0.0; damage::TYPES];
/// How long we wait for vehicle physics / drawable / cheat spawn, then place-on-ground + seat.
const VEHICLE_SETTLE_MS: u64 = 6000;
/// How long a car must stay on the ground before seating or releasing it.
const VEHICLE_HOLD_MS: u64 = 750;
/// How far ahead of the ped a settling car is kept (metres).
const VEHICLE_SETTLE_AHEAD_M: f32 = 3.0;
/// How far we look for the game's cheat-spawned car.
const CHEAT_VEHICLE_RADIUS_M: f32 = 30.0;

/// Work that outlives one action: params the world still points at, weapons waiting to be drawn.
#[derive(Default)]
pub(crate) struct State {
    vehicle_params: Vec<(Box<VehicleParams>, u64)>,
    pending_vehicle_physics: Vec<PendingVehiclePhysics>,
    arming: Vec<Arming>,
    invincible: Option<Invincible>,
    abilities: Abilities,
    world: World,
    teleport: Option<Teleport>,
    /// Car waiting for physics so place-on-ground and seat can succeed.
    vehicle_settle: Option<VehicleSettle>,
    /// The cars of a model alive just before [`Game::spawn_vehicle_cheat`] fired, `(model, [(car, slot)])`:
    /// taken before the cheat so its new car can never be among them.
    cheat_known: Option<(u64, Vec<(usize, u32)>)>,
    last_cheat_vehicle: Option<(usize, u32)>,
    pub(crate) scheduler: crate::schedule::Scheduler,
    /// The command handlers found in the running game, `(hash, rva)` by hash; built on first use.
    pub(crate) command_index: Option<Vec<(u64, u32)>>,
    /// The paint catalogue, read once on first use (see [`crate::paint`]).
    pub(crate) paint_items: Option<Vec<crate::paint::PaintItem>>,
    /// This mod's metadata.
    pub(crate) info: crate::registry::ModInfo,
    pub(crate) models: crate::streaming::Models,
    following: Vec<Follow>,
    /// Movies being unloaded, a step about every second (see `viper_rt::ui::Release`).
    pub(crate) releasing: Vec<(viper_rt::ui::Release, u64)>,
    /// Labels whose text a mod replaced, with the room the original text had.
    text_room: Vec<(u32, usize)>,
    /// Player model changes: the player's own ped, and the ped VIper made the player.
    pub(crate) player_swap: crate::player_ped::Swap,
    pub(crate) storage: crate::storage::Storage,
    pub(crate) profiler: crate::profile::Profiler,
    pub(crate) events: crate::events::EventState,
    /// Runtime texture requests and the image files the game may still read for them.
    pub(crate) textures: Vec<(i32, Vec<u8>)>,
    /// Images on screen: `(id, img:// path, where)`.
    pub(crate) images: Vec<(u32, alloc::string::String, crate::textures::ImageRect)>,
    /// The vote panel's content ([`Game::set_vote_panel`]); empty when hidden.
    pub(crate) vote_panel: alloc::string::String,
    /// A mod's own overlay movie and what it shows ([`Game::set_overlay`]); `None` until a mod sets one.
    pub(crate) overlay: Option<(&'static [u8], alloc::string::String)>,
    /// A text prompt asked for ([`Game::ask_text`]), and whether one is on screen.
    pub(crate) prompt_request: Option<crate::prompt::Request>,
    pub(crate) prompt_open: bool,
    pub(crate) prompt_cancel: bool,
    /// The mod asked for its menu to open ([`Game::open_menu`]).
    pub(crate) menu_open_request: bool,
}

/// A point blip kept on an entity: moved to it on every hook call.
pub(crate) struct Follow {
    pub(crate) blip: u32,
    pub(crate) ent: usize,
    pub(crate) slot: u32,
    pub(crate) pool: Pool,
}

/// World settings a mod holds: missions and other game systems reset them, so they are re-applied.
#[derive(Default)]
struct World {
    clock_frozen: bool,
    weather: Option<u32>,
    time_scale: Option<f32>,
    checked: u64,
}

/// A teleport waiting for the ground under its destination to load.
struct Teleport {
    ped: usize,
    slot: u32,
    x: f32,
    y: f32,
    /// The height the player waits at.
    high: f32,
    since: u64,
    /// The vehicle (pointer, pool slot) moved with the player, when they teleported in one.
    veh: Option<(usize, u32)>,
}

/// Waiting to place + seat after spawn.
enum VehicleSettle {
    /// Our `CREATE_VEHICLE` handle — wait for physics + drawable.
    Created {
        veh: usize,
        veh_slot: u32,
        ped: usize,
        ped_slot: u32,
        since: u64,
        held: Option<(u64, Vec3)>,
    },
    /// Game's vehicle cheat was fired — wait for its car to appear (visible), then seat.
    AwaitCheat {
        model: u64,
        ped: usize,
        ped_slot: u32,
        since: u64,
        veh: Option<(usize, u32)>,
        /// The cars of `model` alive when the cheat was fired, with their pool slot (index and
        /// generation): the cheat's car is one that wasn't there yet (an older car of the same model
        /// must not be claimed instead; a new car in a freed slot has another generation).
        known: Vec<(usize, u32)>,
        /// When and where placement succeeded; checked on later frames before seating.
        held: Option<(u64, Vec3)>,
        /// Seat the player once it's ready; `false` leaves it on the ground beside them.
        seat: bool,
    },
}

/// How long a teleport waits for the ground to load before leaving the player where they are.
const TELEPORT_WAIT_MS: u64 = 5000;

/// Player abilities set by a mod, kept on the player's current ped: the game resets some of them
/// (a new ped after a death, ped events), so they are re-applied.
#[derive(Default)]
struct Abilities {
    infinite_ammo: bool,
    infinite_stamina: bool,
    /// Sprint multiplier, when set.
    run: Option<f32>,
    /// The ped they were last applied to, and when.
    ped: usize,
    slot: u32,
    checked: u64,
}

impl Abilities {
    fn any(&self) -> bool {
        self.infinite_ammo || self.infinite_stamina || self.run.is_some()
    }

    /// Applies what is on to `ped` (live).
    unsafe fn apply(&self, ped: usize) {
        if self.infinite_ammo {
            engine::set_infinite_ammo(ped, true);
        }
        if self.infinite_stamina && !engine::infinite_stamina(ped) {
            engine::set_infinite_stamina(ped, true);
        }
        if let Some(m) = self.run {
            engine::set_run_multiplier(ped, m);
        }
    }
}

/// Invincibility as set by a mod: kept on the player's current ped.
struct Invincible {
    ped: usize,
    slot: u32,
    /// The ped's multipliers before, restored when it is switched off.
    saved: [f32; damage::TYPES],
    checked: u64,
}

impl Invincible {
    /// Starts it on `ped` (live), saving the ped's own multipliers.
    unsafe fn apply(ped: usize, slot: u32, now: u64) -> Self {
        let saved = engine::damage_multipliers(ped).unwrap_or([1.0; damage::TYPES]);
        // Already all zero (e.g. switched on twice): restoring that would keep it on.
        let saved = if saved == NO_DAMAGE { [1.0; damage::TYPES] } else { saved };
        engine::set_damage_multipliers(ped, &NO_DAMAGE);
        Self {
            ped,
            slot,
            saved,
            checked: now,
        }
    }
}

struct Arming {
    ped: usize,
    slot: u32,
    weapon: Weapon,
    since: u64,
}

/// A spawned vehicle waiting for the world entity manager to attach its physics instance so VIper
/// can insert it into the world scene and wake its physics body.
struct PendingVehiclePhysics {
    veh: usize,
    slot: u32,
    since: u64,
}

impl State {
    pub(crate) fn with_model_wait(ms: u64) -> Self {
        let mut s = Self::default();
        s.scheduler.model_wait_ms = ms;
        s
    }

    /// Advances pending work. Called by the runtime on every hook call.
    pub(crate) fn service(&mut self, now: u64) {
        self.keep_invincible(now);
        self.keep_abilities(now);
        self.keep_world(now);
        self.finish_teleport(now);
        self.finish_vehicle_settle(now);
        self.models.service(now);
        self.move_following();
        self.releasing.retain_mut(|(r, next)| {
            if now < *next {
                return true;
            }
            *next = now + MOVIE_RELEASE_STEP_MS;
            !r.step()
        });
        self.storage.service(now);
        while let Some(i) = self
            .vehicle_params
            .iter()
            .position(|(_, t)| now.saturating_sub(*t) >= vehicle_params::KEEP_MS)
        {
            let (p, _) = self.vehicle_params.swap_remove(i);
            p.cleanup();
        }
        self.pending_vehicle_physics.retain(|p| {
            if Pool::Vehicles.slot_of(p.veh) != Some(p.slot) {
                return false;
            }
            // SAFETY: the slot check above proves the vehicle is still the same live vehicle.
            unsafe {
                if engine::add_entity_to_world_and_wake(p.veh) {
                    crate::log!("spawn: vehicle {:#x} added to the world ({} ms after creation)", p.veh, now.saturating_sub(p.since));
                    return false;
                }
            }
            if now.saturating_sub(p.since) >= VEHICLE_PHYSICS_WAIT_MS {
                crate::log!("spawn: vehicle {:#x} never got a physics instance; not added to the world", p.veh);
                return false;
            }
            true
        });
        self.arming.retain(|a| {
            if Pool::Peds.slot_of(a.ped) != Some(a.slot) {
                return false;
            }
            // SAFETY: the slot check above proves the ped is still the same live ped.
            unsafe {
                let inv = engine::inventory(a.ped);
                if inv == 0 {
                    return false;
                }
                let item = engine::find_item(inv, a.weapon.hash());
                if item == 0 {
                    if now.saturating_sub(a.since) > ARM_TIMEOUT_MS {
                        crate::log!("{} never appeared in the inventory; not drawing it", a.weapon);
                        return false;
                    }
                    return true;
                }
                if engine::weapons_enabled(a.ped) == Some(false) {
                    engine::enable_weapons(a.ped);
                }
                let direct = engine::draw_item(a.ped, item);
                crate::log!("drawing {} ({} request)", a.weapon, if direct { "equip" } else { "script" });
            }
            false
        });
    }
}

impl State {
    /// Re-applies the held world settings about once a second.
    fn keep_world(&mut self, now: u64) {
        let w = &mut self.world;
        if (!w.clock_frozen && w.weather.is_none() && w.time_scale.is_none()) || now.saturating_sub(w.checked) < INVINCIBLE_CHECK_MS {
            return;
        }
        w.checked = now;
        if w.clock_frozen && !engine::clock_frozen() {
            engine::set_clock_frozen(true);
        }
        if let Some(h) = w.weather {
            // Compare indexes: the game may hold a type that stands in for the one asked for.
            if engine::weather_index(h).is_some_and(|i| engine::persisting_weather_index() != Some(i)) {
                engine::set_weather(h);
            }
        }
        if let Some(s) = w.time_scale {
            engine::set_time_scale(s);
        }
    }

    /// Moves the blips kept on entities to them; drops those whose blip or entity is gone (a
    /// gone entity's blip stays where it was last seen).
    fn move_following(&mut self) {
        self.following.retain(|f| {
            if f.pool.slot_of(f.ent) != Some(f.slot) {
                return false;
            }
            // SAFETY: the slot check above proves the entity is still the same live entity.
            let at = unsafe { engine::position(f.ent) };
            engine::gameui::move_point_blip(f.blip, at)
        });
    }

    /// Puts a teleported player on the ground once its collision has loaded.
    fn finish_teleport(&mut self, now: u64) {
        let Some(t) = &self.teleport else { return };
        if Pool::Peds.slot_of(t.ped) != Some(t.slot) {
            self.teleport = None;
            return;
        }
        let veh = t.veh.filter(|&(v, slot)| Pool::Vehicles.slot_of(v) == Some(slot)).map(|(v, _)| v);
        let probe = Vec3::new(t.x, t.y, t.high + 50.0);
        // Ask for the collision under the destination while waiting for it.
        engine::request_collision_at(Vec3::new(t.x, t.y, t.high));
        if let Some(veh) = veh {
            // Hold the car still up there while the ground loads, so it doesn't fall through.
            // SAFETY: the pool slot check above proved the vehicle is live.
            unsafe {
                engine::set_entity_position(veh, Vec3::new(t.x, t.y, t.high), true);
                let _ = engine::set_velocity(veh, Vec3::ZERO);
            }
        }
        if let Some(z) = engine::ground_z(probe) {
            if let Some(veh) = veh {
                // SAFETY: as above.
                unsafe {
                    engine::set_entity_position(veh, Vec3::new(t.x, t.y, z + 0.65), true);
                    let _ = engine::set_velocity(veh, Vec3::ZERO);
                    let _ = engine::flip_upright(veh);
                }
                crate::log!("teleport: vehicle on the ground at ({:.1}, {:.1}, {:.1})", t.x, t.y, z + 0.65);
            } else {
                // SAFETY: the slot check above proved the ped is live.
                unsafe { engine::set_ped_position(t.ped, Vec3::new(t.x, t.y, z + 1.0), true) };
                crate::log!("teleport: on the ground at ({:.1}, {:.1}, {:.1})", t.x, t.y, z + 1.0);
            }
            self.teleport = None;
        } else if now.saturating_sub(t.since) > TELEPORT_WAIT_MS {
            crate::log!("teleport: the ground didn't load in time; staying at height {:.1}", t.high);
            self.teleport = None;
        }
    }

    /// Snaps a new car to the ped, waits for physics + drawable, places on ground, then seats.
    fn finish_vehicle_settle(&mut self, now: u64) {
        let Some(settle) = &self.vehicle_settle else { return };
        let (ped, ped_slot, since) = match settle {
            VehicleSettle::Created { ped, ped_slot, since, .. }
            | VehicleSettle::AwaitCheat { ped, ped_slot, since, .. } => (*ped, *ped_slot, *since),
        };
        if Pool::Peds.slot_of(ped) != Some(ped_slot) {
            crate::log!("spawn settle: ped gone");
            self.vehicle_settle = None;
            return;
        }
        let veh = match self.resolve_settle_vehicle(now, ped) {
            Some(v) => v,
            None => return,
        };
        let (held, seat, cheat) = match self.vehicle_settle.as_ref().unwrap() {
            VehicleSettle::Created { held, .. } => (*held, true, false),
            VehicleSettle::AwaitCheat { held, seat, .. } => (*held, *seat, true),
        };
        if now.saturating_sub(since) > VEHICLE_SETTLE_MS {
            crate::log!("spawn settle: timed out before stable placement; left car unseated");
            self.vehicle_settle = None;
            return;
        }
        // SAFETY: both pool slots were checked above.
        unsafe {
            let phys = engine::vehicle_has_physics(veh);
            let draw = engine::vehicle_has_drawable(veh);
            if !phys || !draw { return; }
            let p = engine::position(veh);
            if let Some((t, anchor)) = held {
                let surface = engine::ground_z(Vec3::new(anchor.x, anchor.y, anchor.z + 2.0))
                    .or_else(|| engine::terrain_height(anchor.x, anchor.y));
                let stable = surface.is_some_and(|z| p.z >= z - 0.2 && p.z <= z + 2.0)
                    && (p - anchor).length() <= 2.0;
                if stable {
                    if now.saturating_sub(t) < VEHICLE_HOLD_MS { return; }
                    if !seat || engine::seat_ped_placed(ped, veh, SEAT_DRIVER) {
                        if cheat { self.last_cheat_vehicle = Pool::Vehicles.slot_of(veh).map(|slot| (veh, slot)); }
                        crate::log!("spawn settle: stable for {} ms, seated={seat} at ({:.1}, {:.1}, {:.1})", now.saturating_sub(t), p.x, p.y, p.z);
                        self.vehicle_settle = None;
                    }
                    return;
                }
                crate::log!("spawn settle: car drifted from ground to ({:.1}, {:.1}, {:.1}); retrying", p.x, p.y, p.z);
                match self.vehicle_settle.as_mut().unwrap() {
                    VehicleSettle::Created { held, .. } | VehicleSettle::AwaitCheat { held, .. } => *held = None,
                }
            }
            let feet = engine::position(ped);
            let at = feet + math::forward(engine::heading(ped)) * VEHICLE_SETTLE_AHEAD_M;
            let ground = engine::ground_z(Vec3::new(at.x, at.y, feet.z + 2.0))
                .or_else(|| engine::terrain_height(at.x, at.y));
            let Some(z) = ground else { return };
            let target = Vec3::new(at.x, at.y, z + 0.65);
            if !engine::set_entity_position(veh, target, true) { return; }
            let _ = engine::set_velocity(veh, Vec3::ZERO);
            let _ = engine::flip_upright(veh);
            let p = engine::position(veh);
            if p.z >= z - 0.2 && p.z <= z + 2.0 && (p - target).length() <= 2.0 {
                match self.vehicle_settle.as_mut().unwrap() {
                    VehicleSettle::Created { held, .. } | VehicleSettle::AwaitCheat { held, .. } => *held = Some((now, p)),
                }
                crate::log!("spawn settle: verifying ground at ({:.1}, {:.1}, {:.1}), surface {z:.2}", p.x, p.y, p.z);
            }
        }
    }

    /// Vehicle pointer for the active settle, or `None` if still waiting / aborted.
    fn resolve_settle_vehicle(&mut self, now: u64, ped: usize) -> Option<usize> {
        match &mut self.vehicle_settle {
            Some(VehicleSettle::Created { veh, veh_slot, .. }) => {
                if Pool::Vehicles.slot_of(*veh) != Some(*veh_slot) {
                    crate::log!("spawn settle: vehicle gone");
                    self.vehicle_settle = None;
                    return None;
                }
                Some(*veh)
            }
            Some(VehicleSettle::AwaitCheat { model, veh, since, known, held, .. }) => {
                if let Some((v, slot)) = *veh {
                    if Pool::Vehicles.slot_of(v) == Some(slot) {
                        return Some(v);
                    }
                    // The claimed car is gone (the game deleted it): never claim that object again.
                    known.push((v, slot));
                    *veh = None;
                    *held = None;
                }
                // SAFETY: caller verified the ped is live.
                let found = unsafe { find_cheat_vehicle(ped, *model, known) };
                match found {
                    Some(v) => {
                        let slot = Pool::Vehicles.slot_of(v)?;
                        crate::log!(
                            "spawn settle: claimed cheat car model={model:#x} drawable={}",
                            unsafe { engine::vehicle_has_drawable(v) }
                        );
                        *veh = Some((v, slot));
                        Some(v)
                    }
                    None => {
                        if now.saturating_sub(*since) > VEHICLE_SETTLE_MS {
                            crate::log!("spawn settle: cheat car never appeared");
                            self.vehicle_settle = None;
                        }
                        None
                    }
                }
            }
            None => None,
        }
    }

    /// Re-applies the player abilities about once a second, and at once on a new player ped.
    fn keep_abilities(&mut self, now: u64) {
        let a = &mut self.abilities;
        if !a.any() {
            return;
        }
        let ped = engine::local_ped();
        let Some(slot) = Pool::Peds.slot_of(ped) else { return };
        if (ped, slot) != (a.ped, a.slot) || now.saturating_sub(a.checked) >= INVINCIBLE_CHECK_MS {
            // SAFETY: `slot_of` proved `ped` is a live ped.
            unsafe { a.apply(ped) };
            (a.ped, a.slot, a.checked) = (ped, slot, now);
        }
    }

    /// Keeps invincibility on the player: on a new player ped (after a death or a character change)
    /// at once, and about once a second if something reset the multipliers.
    fn keep_invincible(&mut self, now: u64) {
        let Some(inv) = &mut self.invincible else { return };
        let ped = engine::local_ped();
        let Some(slot) = Pool::Peds.slot_of(ped) else { return };
        // SAFETY: `slot_of` proved `ped` is a live ped.
        unsafe {
            if (ped, slot) != (inv.ped, inv.slot) {
                *inv = Invincible::apply(ped, slot, now);
                crate::log!("invincibility applied to the new player ped");
            } else if now.saturating_sub(inv.checked) >= INVINCIBLE_CHECK_MS {
                inv.checked = now;
                if engine::damage_multipliers(ped) != Some(NO_DAMAGE) {
                    engine::set_damage_multipliers(ped, &NO_DAMAGE);
                    crate::log!("invincibility re-applied (the game had changed it)");
                }
            }
        }
    }
}

/// Proof that code runs inside an action, inside the hook, on VIper's home thread. Not `Send`, not `Sync`, and
/// only the runtime creates one.
pub struct Game<'r> {
    pub(crate) state: &'r RefCell<State>,
    pub(crate) now: u64,
    _main_thread: PhantomData<*const ()>,
}

impl<'r> Game<'r> {
    /// Keeps a point blip on an entity until either is gone.
    pub(crate) fn follow(&self, f: Follow) {
        let mut s = self.state.borrow_mut();
        s.following.retain(|x| x.blip != f.blip);
        s.following.push(f);
    }

    /// The room a replaced label's text had (0 if it wasn't replaced).
    pub(crate) fn text_room(&self, label: u32) -> usize {
        self.state.borrow().text_room.iter().find(|x| x.0 == label).map_or(0, |x| x.1)
    }

    pub(crate) fn set_text_room(&self, label: u32, room: usize) {
        let mut s = self.state.borrow_mut();
        match s.text_room.iter_mut().find(|x| x.0 == label) {
            Some(x) => x.1 = x.1.max(room),
            None => s.text_room.push((label, room)),
        }
    }

    /// Finishes unloading a movie over the next hook calls.
    pub(crate) fn defer_release(&self, r: viper_rt::ui::Release) {
        self.state.borrow_mut().releasing.push((r, self.now + MOVIE_RELEASE_STEP_MS));
    }

    /// Stops moving a blip.
    pub(crate) fn unfollow(&self, blip: u32) {
        self.state.borrow_mut().following.retain(|x| x.blip != blip);
    }

    pub(crate) fn new(state: &'r RefCell<State>, now: u64) -> Self {
        Self {
            state,
            now,
            _main_thread: PhantomData,
        }
    }

    /// The time this call started, in milliseconds (a monotonic clock; the scheduler's clock).
    pub fn now_ms(&self) -> u64 {
        self.now
    }

    /// This mod's metadata ([`Mod::author`](crate::Mod::author) and the rest).
    pub fn mod_info(&self) -> crate::ModInfo {
        self.state.borrow().info.clone()
    }

    pub(crate) fn state(&self) -> &'r RefCell<State> {
        self.state
    }

    /// Shows a short message on screen, the way the game shows its own hints; it stays up for a
    /// time that follows its length.
    pub fn notify(&self, text: &str) -> Result<()> {
        if engine::show_text(text) {
            Ok(())
        } else {
            Err(Error::NotInGame)
        }
    }

    /// The game clock: (hour, minute).
    pub fn clock(&self) -> (u32, u32) {
        engine::clock()
    }

    /// Sets the time of day.
    pub fn set_clock(&self, hour: u32, minute: u32) -> Result<()> {
        if hour >= 24 || minute >= 60 {
            return Err(Error::InvalidArgument("the time is 0:00 to 23:59"));
        }
        engine::set_clock(hour, minute);
        Ok(())
    }

    /// The game clock as seconds of the day (0..86400).
    pub fn clock_seconds(&self) -> u32 {
        engine::clock_seconds()
    }

    /// Sets the game clock to `seconds` of the day (wrapped to 0..86400).
    pub fn set_clock_seconds(&self, seconds: u32) {
        engine::set_clock_seconds(seconds);
    }

    /// The PC's local time of day as `(hour, minute, second)`.
    pub fn local_time(&self) -> Option<(u32, u32, u32)> {
        viper_rt::sys::local_time()
    }

    /// Stops the clock (`true`) or lets it run again. Held until switched off.
    pub fn freeze_clock(&self, frozen: bool) {
        engine::set_clock_frozen(frozen);
        let mut s = self.state.borrow_mut();
        s.world.clock_frozen = frozen;
        s.world.checked = self.now;
    }

    /// Whether the clock is stopped.
    pub fn is_clock_frozen(&self) -> bool {
        engine::clock_frozen()
    }

    /// The weather types the game has: (name hash, name). The name is empty for types VIper doesn't
    /// know a name for.
    pub fn weather_types(&self) -> Vec<(u32, &'static str)> {
        use viper_rt::layout::game::WEATHER_NAMES;
        engine::weather_types()
            .into_iter()
            .map(|h| (h, WEATHER_NAMES.iter().find(|&&(n, _)| n == h).map_or("", |&(_, name)| name)))
            .collect()
    }

    /// Changes the weather now (`hash` from [`Game::weather_types`]) and holds it until
    /// [`Game::clear_weather`].
    pub fn set_weather(&self, hash: u32) -> Result<()> {
        if !engine::set_weather(hash) {
            return Err(Error::InvalidArgument("the game has no such weather"));
        }
        let mut s = self.state.borrow_mut();
        s.world.weather = Some(hash);
        s.world.checked = self.now;
        Ok(())
    }

    /// The weather held with [`Game::set_weather`], if any.
    pub fn held_weather(&self) -> Option<u32> {
        self.state.borrow().world.weather
    }

    /// Lets the weather change by itself again.
    pub fn clear_weather(&self) {
        engine::clear_weather();
        self.state.borrow_mut().world.weather = None;
    }

    /// Slow motion: `Some(scale)` slows the game down (0.05 to 1.0; 0.3 is a common choice), `None`
    /// restores normal speed. Held until switched off.
    pub fn set_slow_motion(&self, scale: Option<f32>) -> Result<()> {
        if let Some(s) = scale {
            if !(0.05..=1.0).contains(&s) {
                return Err(Error::InvalidArgument("the slow-motion scale is 0.05 to 1.0"));
            }
        }
        if !engine::set_time_scale(scale.unwrap_or(1.0)) {
            return Err(Error::Refused("the game is controlling time right now"));
        }
        self.state.borrow_mut().world.time_scale = scale;
        Ok(())
    }

    /// The slow-motion scale set with [`Game::set_slow_motion`], if any.
    pub fn slow_motion(&self) -> Option<f32> {
        self.state.borrow().world.time_scale
    }

    /// The player's map waypoint (x, y), if one is set.
    pub fn waypoint(&self) -> Option<(f32, f32)> {
        engine::waypoint()
    }

    /// Removes the ambient vehicles and people within `radius` metres of the player (not the
    /// player's vehicle, nothing a mission owns). Returns how many (vehicles, people) were removed;
    /// people are removed a few at a time, so repeat for a crowded area.
    pub fn clear_area(&self, radius: f32) -> Result<(u32, u32)> {
        if !(0.0..=500.0).contains(&radius) {
            return Err(Error::InvalidArgument("the radius is 0 to 500 m"));
        }
        let me = self.player()?;
        let ped = me.live()?;
        let keep = me.vehicle()?.map_or(0, |v| v.ptr);
        // SAFETY: `live` checked the ped; `keep` is the player's live vehicle or 0.
        Ok(unsafe { engine::clear_area(engine::position(ped), radius, ped, keep) })
    }

    /// The local player. [`Error::NotInGame`] while there is none.
    pub fn player(&self) -> Result<Player<'_>> {
        let ped = Ped::from_ptr(engine::local_ped()).ok_or(Error::NotInGame)?;
        Ok(Player {
            ped,
            state: self.state,
            now: self.now,
        })
    }

    /// Spawns a vehicle of a loaded vehicle model at `at`, facing `heading` (radians), and returns it.
    ///
    /// If the model isn't in memory VIper requests it and returns [`Error::ModelStreaming`];
    /// returned from an action, that makes VIper retry the action until the model is in or
    /// `viper.model_wait_ms` has passed.
    pub fn spawn_vehicle(&self, model: Model, at: Vec3, heading: f32) -> Result<Vehicle<'_>> {
        self.spawn_vehicle_with(model, at, heading, true, false)
    }

    /// Spawns a vehicle of a loaded vehicle model at `at`, facing `heading` (radians), and leaves it
    /// there: it isn't moved beside the player and the player isn't seated (e.g. another player's car
    /// in multiplayer). Errors as [`Game::spawn_vehicle`].
    pub fn spawn_vehicle_at(&self, model: Model, at: Vec3, heading: f32) -> Result<Vehicle<'_>> {
        self.spawn_vehicle_with(model, at, heading, false, false)
    }

    /// Like [`Game::spawn_vehicle_at`], but exactly at `at`: its height is kept, not put on the
    /// ground under it. For aircraft made in the air (freeze it until its pilot is in).
    pub fn spawn_vehicle_in_air(&self, model: Model, at: Vec3, heading: f32) -> Result<Vehicle<'_>> {
        self.spawn_vehicle_with(model, at, heading, false, true)
    }

    fn spawn_vehicle_with(&self, model: Model, at: Vec3, heading: f32, beside_player: bool, keep_height: bool) -> Result<Vehicle<'_>> {
        if !at.is_finite() || !heading.is_finite() {
            return Err(Error::InvalidArgument("position and heading must be finite"));
        }
        let info = engine::lookup_model(model.hash()).ok_or(Error::UnknownModel)?;
        if info.kind != archetype::TYPE_VEHICLE {
            return Err(Error::WrongModelKind);
        }
        if !engine::model_loaded(info.id) {
            return Err(Error::ModelStreaming);
        }
        // Ped `ahead` keeps the ped's height, so cars float (and mid-air seats freeze the ped).
        // Prefer collision under the spawn XY; else under the player; else the height map; else
        // the player's Z (never the raw ahead Z alone).
        let mut at = at;
        let ped = engine::local_ped();
        let player_pos = (ped != 0 && Pool::Peds.slot_of(ped).is_some()).then(|| unsafe { engine::position(ped) });
        let z = engine::ground_z(Vec3::new(at.x, at.y, at.z.max(player_pos.map(|p| p.z).unwrap_or(at.z)) + 50.0))
            .or_else(|| player_pos.and_then(|p| engine::ground_z(Vec3::new(p.x, p.y, p.z + 50.0))))
            .or_else(|| engine::terrain_height(at.x, at.y))
            .or_else(|| player_pos.map(|p| p.z));
        if let (Some(z), false) = (z, keep_height) {
            at.z = z + 0.5;
        }
        let (ptr, params) = engine::create_vehicle(info.id, at, heading).ok_or(Error::Refused("vehicle creation"))?;
        if let Some(p) = params {
            self.state.borrow_mut().vehicle_params.push((p, self.now));
        }
        let v = Vehicle::from_ptr(ptr).ok_or(Error::Refused("vehicle creation"))?;
        // Into the world scene (and its physics woken) once the world entity manager has attached the
        // physics instance: registration alone left directly created cars out of the scene, invisible
        // while reporting a drawable and physics (FurrVI MP spawn test, 2026-12-02). World_Add is a
        // no-op for an entity already in the world.
        self.state.borrow_mut().pending_vehicle_physics.push(PendingVehiclePhysics { veh: ptr, slot: v.slot, since: self.now });
        // Physics often isn't ready on the create frame — place-on-ground is a no-op then and the
        // car hangs. Snap beside the ped now; `finish_vehicle_settle` waits for physics, places,
        // and seats.
        let ped = engine::local_ped();
        if !beside_player {
            // Left where asked: on the ground there once physics is ready is the caller's business.
            let _ = unsafe { engine::flip_upright(ptr) };
        } else if let Some(ped_slot) = Pool::Peds.slot_of(ped) {
            self.state.borrow_mut().vehicle_settle = Some(VehicleSettle::Created {
                veh: ptr,
                veh_slot: v.slot,
                ped,
                ped_slot,
                since: self.now,
                held: None,
            });
        }
        let actual = unsafe { engine::position(ptr) };
        crate::log!(
            "spawned {model} want ({:.1}, {:.1}, {:.1}) actual ({:.1}, {:.1}, {:.1}) physics={}",
            at.x,
            at.y,
            at.z,
            actual.x,
            actual.y,
            actual.z,
            unsafe { engine::vehicle_has_physics(ptr) }
        );
        Ok(v)
    }

    /// The closest vehicle to the player within `max_distance` metres, other than the one the player
    /// is in.
    pub fn nearest_vehicle(&self, max_distance: f32) -> Result<Vehicle<'_>> {
        if max_distance.is_nan() || max_distance < 0.0 {
            return Err(Error::InvalidArgument("max_distance must be >= 0"));
        }
        let me = self.player()?;
        let here = me.position()?;
        let mine = me.vehicle()?.map(|v| v.ptr);
        let mut best: Option<(f32, usize)> = None;
        for v in Pool::Vehicles.live() {
            if Some(v) == mine {
                continue;
            }
            // SAFETY: `live` only lists live pool slots.
            let d = unsafe { engine::position(v) }.distance(here);
            if d <= max_distance && best.is_none_or(|(b, _)| d < b) {
                best = Some((d, v));
            }
        }
        best.and_then(|(_, v)| Vehicle::from_ptr(v)).ok_or(Error::NotFound)
    }

    /// Whether a previously requested vehicle is still claiming or settling on the ground.
    pub fn vehicle_spawn_pending(&self) -> bool {
        self.state.borrow().vehicle_settle.is_some()
    }

    /// Last successfully settled cheat vehicle, with pool-generation validation.
    pub fn last_cheat_vehicle(&self) -> Option<Vehicle<'_>> {
        let (ptr, slot) = self.state.borrow().last_cheat_vehicle?;
        Vehicle::from_ptr(ptr).filter(|v| v.slot == slot)
    }

    /// Keeps the last vehicle spawned with [`Game::spawn_vehicle_cheat`]: the next cheat spawn leaves it
    /// in the world instead of deleting it.
    pub fn keep_cheat_vehicle(&self) {
        engine::cheat_forget_vehicle();
    }

    /// Spawns a vehicle through the game's own vehicle cheat: the game loads the model (even one
    /// that isn't streamed in) and places the vehicle next to the player shortly after this returns.
    ///
    /// Differences from [`Game::spawn_vehicle`]: no handle is returned (the vehicle appears a moment
    /// later), the player is not seated, the previous cheat vehicle is removed, and, like the game's
    /// built-in cheats, it **increments the game's "cheats used" stat**, which may affect
    /// achievements.
    pub fn spawn_vehicle_cheat(&self, model: Model) -> Result<()> {
        let info = engine::lookup_model(model.hash()).ok_or(Error::UnknownModel)?;
        if info.kind != archetype::TYPE_VEHICLE {
            return Err(Error::WrongModelKind);
        }
        self.player()?;
        if self.vehicle_spawn_pending() { return Err(Error::Refused("a vehicle is still spawning")); }
        let known = known_vehicles(model.hash());
        let mut state = self.state.borrow_mut();
        state.cheat_known = Some((model.hash(), known));
        state.last_cheat_vehicle = None;
        drop(state);
        engine::cheat_spawn_vehicle(model.hash());
        crate::log!("asked the game's vehicle cheat for {model}");
        Ok(())
    }

    /// After [`Game::spawn_vehicle_cheat`], waits for the game's car to appear (with a drawable),
    /// places it, and seats the player. Prefer this over [`Game::spawn_vehicle`] right after a
    /// cheat: `CREATE_VEHICLE_FROM_PARAMS` often yields an invisible car under Victory.
    pub fn await_cheat_vehicle(&self, model: Model) -> Result<()> {
        self.await_cheat_vehicle_seat(model, true)
    }

    /// As [`Game::await_cheat_vehicle`], seating the player only when `seat` (otherwise the car is
    /// placed on the ground beside them and left there).
    pub fn await_cheat_vehicle_seat(&self, model: Model, seat: bool) -> Result<()> {
        let _ = engine::lookup_model(model.hash()).ok_or(Error::UnknownModel)?;
        let ped = engine::local_ped();
        let ped_slot = Pool::Peds.slot_of(ped).ok_or(Error::Refused("no player ped"))?;
        // The cars of the model from just before the cheat fired (spawn_vehicle_cheat took them); without
        // that list, the ones here now (the cheat queues its car, it is not in the pool yet).
        let mut st = self.state.borrow_mut();
        let known = match st.cheat_known.take() {
            Some((m, k)) if m == model.hash() => k,
            _ => known_vehicles(model.hash()),
        };
        st.vehicle_settle = Some(VehicleSettle::AwaitCheat {
            model: model.hash(),
            ped,
            ped_slot,
            since: self.now,
            veh: None,
            known,
            held: None,
            seat,
        });
        Ok(())
    }

    /// If a live ped of `model` is within `max_distance` m, warps them to `at`. Used as a stand-in
    /// for ped create (not yet wired like vehicles). Returns whether one was moved.
    ///
    /// Does **not** require [`engine::lookup_model`] — cutscene ped hashes like `cs_mandy`
    /// (`0xD7C0CDFF`) often fail that lookup until/unless streamed, but may still exist in the ped
    /// pool as a live actor.
    pub fn bring_nearby_ped(&self, model: Model, at: Vec3, max_distance: f32) -> Result<bool> {
        if !at.is_finite() || !(max_distance.is_finite() && max_distance >= 0.0) {
            return Err(Error::InvalidArgument("position/distance must be finite"));
        }
        if let Some(info) = engine::lookup_model(model.hash()) {
            if info.kind != archetype::TYPE_PED {
                return Err(Error::WrongModelKind);
            }
        }
        let want = model.hash();
        let want32 = want as u32;
        let me = self.player()?.position()?;
        let mut best: Option<(f32, usize)> = None;
        for p in Pool::Peds.live() {
            // SAFETY: live pool slot.
            let h = unsafe { engine::model_of(p) };
            if h != want && (h as u32) != want32 {
                continue;
            }
            let d = unsafe { engine::position(p) }.distance(me);
            if d <= max_distance && best.is_none_or(|(b, _)| d < b) {
                best = Some((d, p));
            }
        }
        if let Some((_, p)) = best {
            unsafe { engine::set_ped_position(p, at, true) };
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// The highest wanted level the game currently allows (6 by default).
    pub fn max_wanted_level(&self) -> u32 {
        engine::max_wanted_level()
    }

    /// Sets the highest wanted level (0..=6). 0 means nobody can become wanted. Missions may set
    /// their own maximum, which replaces this.
    pub fn set_max_wanted_level(&self, max: u32) -> Result<()> {
        if max > MAX_WANTED_LEVEL {
            return Err(Error::InvalidArgument("the highest wanted level is 6"));
        }
        engine::set_max_wanted_level(max);
        Ok(())
    }
}

/// A ped (person) in the world. Derefs to [`Entity`] for what every entity has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ped<'g> {
    pub(crate) ptr: usize,
    pub(crate) slot: u32,
    ent: Entity<'g>,
}

impl<'g> Deref for Ped<'g> {
    type Target = Entity<'g>;
    fn deref(&self) -> &Entity<'g> {
        &self.ent
    }
}

impl<'g> Ped<'g> {
    pub(crate) fn from_ptr(ptr: usize) -> Option<Self> {
        if ptr == 0 {
            return None;
        }
        Pool::Peds
            .slot_of(ptr)
            .map(|slot| Self::from_entity(Entity::known(ptr, slot, EntityKind::Ped)))
    }

    /// A ped from an entity known to be one.
    pub(crate) fn from_entity(ent: Entity<'g>) -> Self {
        Self {
            ptr: ent.address(),
            slot: ent.slot(),
            ent,
        }
    }

    /// The ped as a plain entity.
    pub fn entity(&self) -> Entity<'g> {
        self.ent
    }

    /// Whether the ped still exists.
    pub fn is_alive(&self) -> bool {
        Pool::Peds.slot_of(self.ptr) == Some(self.slot)
    }

    pub(crate) fn live(&self) -> Result<usize> {
        if self.is_alive() {
            Ok(self.ptr)
        } else {
            Err(Error::EntityGone)
        }
    }

    pub fn position(&self) -> Result<Vec3> {
        // SAFETY: `live` checked the ped.
        Ok(unsafe { engine::position(self.live()?) })
    }

    /// Heading in radians (0 = north, counter-clockwise).
    pub fn heading(&self) -> Result<f32> {
        Ok(unsafe { engine::heading(self.live()?) })
    }

    /// The point `distance` metres in front of the ped, at its height.
    pub fn ahead(&self, distance: f32) -> Result<Vec3> {
        Ok(self.position()? + math::forward(self.heading()?) * distance)
    }

    /// Moves the ped (instantly).
    pub fn teleport(&self, to: Vec3) -> Result<()> {
        if !to.is_finite() {
            return Err(Error::InvalidArgument("position must be finite"));
        }
        unsafe { engine::set_ped_position(self.live()?, to, true) };
        Ok(())
    }

    /// Turns the ped to face `heading` (radians).
    pub fn set_heading(&self, heading: f32) -> Result<()> {
        if !heading.is_finite() {
            return Err(Error::InvalidArgument("heading must be finite"));
        }
        unsafe { engine::set_ped_heading(self.live()?, math::wrap_angle(heading)) };
        Ok(())
    }

    pub fn model(&self) -> Result<Model> {
        Ok(Model::from_hash(unsafe { engine::model_of(self.live()?) }))
    }

    /// The vehicle the ped is in, if any.
    pub fn vehicle(&self) -> Result<Option<Vehicle<'_>>> {
        Ok(unsafe { engine::ped_vehicle(self.live()?) }.and_then(Vehicle::from_ptr))
    }
}

/// The local player: a [`Ped`] plus what only the player has.
#[derive(Clone, Copy)]
pub struct Player<'g> {
    ped: Ped<'g>,
    state: &'g RefCell<State>,
    now: u64,
}

impl<'g> Deref for Player<'g> {
    type Target = Ped<'g>;
    fn deref(&self) -> &Ped<'g> {
        &self.ped
    }
}

impl core::fmt::Debug for Player<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_tuple("Player").field(&self.ped).finish()
    }
}

impl Game<'_> {
    /// Gives any ped (a companion, a spawned guard) a weapon with `ammo` rounds and has it draw
    /// it, as [`Player::give_weapon`] does for the player.
    pub fn give_weapon(&self, ped: &Ped<'_>, weapon: Weapon, ammo: u32) -> Result<()> {
        if !engine::weapon_exists(weapon.hash()) {
            return Err(Error::UnknownWeapon);
        }
        let p = ped.live()?;
        // SAFETY: `live` checked the ped.
        unsafe {
            let inv = engine::inventory(p);
            if inv == 0 {
                return Err(Error::NoInventory);
            }
            let had = engine::find_item(inv, weapon.hash()) != 0;
            if !engine::add_weapon_item(inv, weapon.hash(), ammo) && !had {
                return Err(Error::Refused("the inventory did not take the weapon"));
            }
        }
        self.state.borrow_mut().arming.push(Arming { ped: p, slot: ped.slot, weapon, since: self.now });
        Ok(())
    }
}

impl Player<'_> {
    /// Gives the player a weapon with `ammo` rounds and draws it.
    ///
    /// The weapon goes into the inventory the way a pickup does; the draw follows once the item
    /// appears (usually within a moment). Giving a weapon the player has adds the ammo.
    pub fn give_weapon(&self, weapon: Weapon, ammo: u32) -> Result<()> {
        if !engine::weapon_exists(weapon.hash()) {
            return Err(Error::UnknownWeapon);
        }
        let ped = self.live()?;
        // SAFETY: `live` checked the ped.
        unsafe {
            let inv = engine::inventory(ped);
            if inv == 0 {
                return Err(Error::NoInventory);
            }
            let had = engine::find_item(inv, weapon.hash()) != 0;
            if !engine::add_weapon_item(inv, weapon.hash(), ammo) && !had {
                return Err(Error::Refused("the inventory did not take the weapon"));
            }
        }
        self.state.borrow_mut().arming.push(Arming {
            ped,
            slot: self.slot,
            weapon,
            since: self.now,
        });
        crate::log!("gave {weapon} with {ammo} rounds");
        Ok(())
    }

    /// Warps out of the current vehicle (if any) and deletes it. No-op when on foot.
    pub fn abandon_vehicle(&self) -> Result<()> {
        let ped = self.live()?;
        // SAFETY: live ped.
        unsafe {
            if let Some(veh) = engine::warp_out_of_vehicle(ped) {
                if Pool::Vehicles.slot_of(veh).is_some() {
                    engine::delete_vehicle_after_warp(veh);
                    crate::log!("abandoned and deleted previous vehicle");
                }
            }
        }
        Ok(())
    }

    /// Warps out of the current vehicle (if any) and leaves the vehicle where it is. No-op when on
    /// foot.
    ///
    /// Through the game's own leave-vehicle task (its warp exit), so the vehicle lets go of the seat too.
    /// Clearing only the ped's in-vehicle state (as [`Player::abandon_vehicle`] still does, the vehicle being
    /// deleted after) left the player out of the seat but still held by the vehicle, unable to get out
    /// (chaos "Kicked Out Of The Car", 2026-12-01).
    pub fn warp_out(&self) -> Result<()> {
        let Some(v) = self.vehicle()? else { return Ok(()) };
        self.leave_vehicle_flags(&v, crate::tasks::LEAVE_WARP)?;
        Ok(())
    }

    /// Puts the player in the driver's seat of `vehicle`, at once.
    pub fn enter(&self, vehicle: &Vehicle<'_>) -> Result<()> {
        let (ped, veh) = (self.live()?, vehicle.live()?);
        if unsafe { engine::seat_ped(ped, veh, SEAT_DRIVER) } {
            Ok(())
        } else {
            Err(Error::Refused("the player can't be seated"))
        }
    }

    /// Makes the player take no damage at all (`true`) or normal damage again (`false`).
    ///
    /// Every hit the game routes through its damage events (gunfire, melee, explosions, fire,
    /// impacts, falls) is dropped: no health lost, no hit reaction, no death. It stays on across
    /// deaths, character changes and missions that reset it (VIper re-applies it within a second)
    /// until switched off, which restores the player's own damage settings. A few scripted kills
    /// set the player dead directly and still work.
    pub fn set_invincible(&self, on: bool) -> Result<()> {
        let ped = self.live()?;
        let mut state = self.state.borrow_mut();
        // SAFETY: `live` checked the ped.
        unsafe {
            match (on, state.invincible.take()) {
                (true, Some(inv)) if (inv.ped, inv.slot) == (ped, self.slot) => state.invincible = Some(inv),
                (true, _) => state.invincible = Some(Invincible::apply(ped, self.slot, self.now)),
                (false, Some(inv)) if (inv.ped, inv.slot) == (ped, self.slot) => engine::set_damage_multipliers(ped, &inv.saved),
                (false, _) => {
                    if engine::damage_multipliers(ped) == Some(NO_DAMAGE) {
                        engine::set_damage_multipliers(ped, &[1.0; damage::TYPES]);
                    }
                }
            }
        }
        Ok(())
    }

    /// Whether the player can take `weapon` now: it can be carried, fits the player's slots, and
    /// the player doesn't have it already.
    pub fn can_take_weapon(&self, weapon: Weapon) -> Result<bool> {
        let ped = self.live()?;
        // SAFETY: `live` checked the ped.
        Ok(unsafe { engine::can_take_weapon(ped, weapon.hash()) })
    }

    /// Teleports the player to the map waypoint: high above it at once, then onto the ground as
    /// soon as the game has loaded it (within a few seconds). In a vehicle, the vehicle goes too,
    /// with everyone in it. [`Error::NotFound`] without a waypoint.
    pub fn teleport_to_waypoint(&self) -> Result<()> {
        let ped = self.live()?;
        let (x, y) = engine::waypoint().ok_or(Error::NotFound)?;
        let high = engine::terrain_height(x, y).map_or(1000.0, |h| h + 10.0);
        // SAFETY: `live` checked the ped.
        let veh = unsafe { engine::ped_vehicle(ped) }.and_then(|v| Pool::Vehicles.slot_of(v).map(|slot| (v, slot)));
        let moved_car = match veh {
            // SAFETY: the pool slot proves the vehicle is live; occupants move with it.
            Some((v, _)) => unsafe {
                let ok = engine::set_entity_position(v, Vec3::new(x, y, high), true);
                if ok { let _ = engine::set_velocity(v, Vec3::ZERO); }
                ok
            },
            None => false,
        };
        if veh.is_some() && !moved_car {
            return Err(Error::Unsupported("moving this kind of vehicle"));
        }
        if !moved_car {
            // SAFETY: `live` checked the ped.
            unsafe { engine::set_ped_position(ped, Vec3::new(x, y, high), true) };
        }
        self.state.borrow_mut().teleport = Some(Teleport {
            ped,
            slot: self.slot,
            x,
            y,
            high,
            since: self.now,
            veh: veh.filter(|_| moved_car),
        });
        crate::log!("teleport: to the waypoint at ({x:.1}, {y:.1}){}, waiting at height {high:.1}", if moved_car { " in a vehicle" } else { "" });
        Ok(())
    }

    /// Teleports the player to (x, y) on the ground, as [`Player::teleport_to_waypoint`] does for the map
    /// waypoint: it waits above the spot until the collision there has loaded, then puts the player down on it.
    /// Out of a vehicle only ([`Error::Refused`] otherwise).
    pub fn teleport_to_ground(&self, x: f32, y: f32) -> Result<()> {
        let ped = self.live()?;
        if self.vehicle()?.is_some() {
            return Err(Error::Refused("get out of the vehicle first"));
        }
        let high = engine::terrain_height(x, y).map_or(1000.0, |h| h + 10.0);
        // SAFETY: `live` checked the ped.
        unsafe { engine::set_ped_position(ped, Vec3::new(x, y, high), true) };
        self.state.borrow_mut().teleport = Some(Teleport {
            ped,
            slot: self.slot,
            x,
            y,
            high,
            since: self.now,
            veh: None,
        });
        crate::log!("teleport: to the ground at ({x:.1}, {y:.1}), waiting at height {high:.1}");
        Ok(())
    }

    /// Heals the player to full health, getting them up first if they are down.
    /// [`Error::Refused`] if they are already dying.
    pub fn heal(&self) -> Result<()> {
        let ped = self.live()?;
        // SAFETY: `live` checked the ped.
        if unsafe { engine::heal(ped) } {
            Ok(())
        } else {
            Err(Error::Refused("the player is dying"))
        }
    }

    /// Infinite ammo (`true`): shots use no ammo, so weapons never need reloading, and reserve
    /// ammo never runs out. Kept on across deaths and character changes until switched off.
    pub fn set_infinite_ammo(&self, on: bool) -> Result<()> {
        let ped = self.live()?;
        // SAFETY: `live` checked the ped.
        if !unsafe { engine::set_infinite_ammo(ped, on) } {
            return Err(Error::NoInventory);
        }
        self.keep(|a| a.infinite_ammo = on);
        Ok(())
    }

    /// Whether infinite ammo is on (as set with [`Player::set_infinite_ammo`]).
    pub fn has_infinite_ammo(&self) -> bool {
        self.state.borrow().abilities.infinite_ammo
    }

    /// Infinite stamina (`true`): sprinting, swimming and climbing never tire the player. Kept on
    /// until switched off.
    pub fn set_infinite_stamina(&self, on: bool) -> Result<()> {
        let ped = self.live()?;
        // SAFETY: `live` checked the ped.
        unsafe { engine::set_infinite_stamina(ped, on) };
        self.keep(|a| a.infinite_stamina = on);
        Ok(())
    }

    /// Whether the player's stamina never drains.
    pub fn has_infinite_stamina(&self) -> Result<bool> {
        let ped = self.live()?;
        // SAFETY: `live` checked the ped.
        Ok(unsafe { engine::infinite_stamina(ped) })
    }

    /// Sets how fast the player sprints: 1.0 is normal, up to 2.0. Kept until set back to 1.0.
    pub fn set_run_speed(&self, multiplier: f32) -> Result<()> {
        if !(1.0..=2.0).contains(&multiplier) {
            return Err(Error::InvalidArgument("the run speed is 1.0 to 2.0"));
        }
        let ped = self.live()?;
        // SAFETY: `live` checked the ped.
        if !unsafe { engine::set_run_multiplier(ped, multiplier) } {
            return Err(Error::Refused("the player has no player state"));
        }
        self.keep(|a| a.run = (multiplier != 1.0).then_some(multiplier));
        Ok(())
    }

    /// The run speed set with [`Player::set_run_speed`] (1.0 when not set).
    pub fn run_speed(&self) -> f32 {
        self.state.borrow().abilities.run.unwrap_or(1.0)
    }

    fn keep(&self, f: impl FnOnce(&mut Abilities)) {
        let mut state = self.state.borrow_mut();
        let a = &mut state.abilities;
        f(a);
        (a.ped, a.slot, a.checked) = (self.ptr, self.slot, self.now);
    }

    /// Whether the player takes no damage (set with [`Player::set_invincible`], or by the game).
    pub fn is_invincible(&self) -> Result<bool> {
        let ped = self.live()?;
        // SAFETY: `live` checked the ped.
        Ok(unsafe { engine::damage_multipliers(ped) } == Some(NO_DAMAGE))
    }

    /// The current wanted level (0 = none, up to 6).
    pub fn wanted_level(&self) -> Result<u32> {
        let ped = self.live()?;
        Ok(unsafe { engine::wanted_level(ped) })
    }

    /// Sets the wanted level (0..=6), at once. Raising it above the current maximum raises the
    /// maximum. 0 clears it thoroughly, including the police's tasks on the player. Raising has no
    /// effect while the player is ignored by the police.
    pub fn set_wanted_level(&self, level: u32) -> Result<()> {
        if level > MAX_WANTED_LEVEL {
            return Err(Error::InvalidArgument("the highest wanted level is 6"));
        }
        let ped = self.live()?;
        unsafe { engine::set_wanted_level(ped, level) };
        Ok(())
    }

    /// Clears the wanted level, the way the game's clear-wanted script command does.
    pub fn clear_wanted_level(&self) -> Result<()> {
        let ped = self.live()?;
        unsafe { engine::clear_wanted_level(ped) };
        Ok(())
    }

    /// Whether the police ignore the player's crimes.
    pub fn ignored_by_police(&self) -> Result<bool> {
        let ped = self.live()?;
        unsafe { engine::ignored_by_police(ped) }.ok_or(Error::Refused("the player has no wanted state"))
    }

    /// Makes the police ignore (or stop ignoring) the player's crimes: crimes add no wanted level.
    /// A wanted level the player already has stays.
    pub fn set_ignored_by_police(&self, ignored: bool) -> Result<()> {
        let ped = self.live()?;
        if unsafe { engine::set_ignored_by_police(ped, ignored) } {
            Ok(())
        } else {
            Err(Error::Refused("the player has no wanted state"))
        }
    }

    /// "Never wanted": on, it clears the wanted level, sets the highest wanted level to 0 and makes
    /// the police ignore the player's crimes; off, it restores the maximum (6) and the police's
    /// attention. A mission that sets its own wanted level or maximum overrides it; switch it on
    /// again afterwards.
    pub fn never_wanted(&self, on: bool) -> Result<()> {
        let ped = self.live()?;
        unsafe {
            if on {
                engine::clear_wanted_level(ped);
                // The engine's zero-level path also clears the player's group and
                // police tasks. Clearing the level alone can leave a pursuit active.
                engine::set_wanted_level(ped, 0);
            }
            engine::set_max_wanted_level(if on { 0 } else { MAX_WANTED_LEVEL });
        }
        self.set_ignored_by_police(on)
    }
}

/// A vehicle in the world. Derefs to [`Entity`] for what every entity has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Vehicle<'g> {
    ptr: usize,
    pub(crate) slot: u32,
    ent: Entity<'g>,
}

impl<'g> Deref for Vehicle<'g> {
    type Target = Entity<'g>;
    fn deref(&self) -> &Entity<'g> {
        &self.ent
    }
}

impl<'g> Vehicle<'g> {
    pub(crate) fn from_ptr(ptr: usize) -> Option<Self> {
        if ptr == 0 {
            return None;
        }
        Pool::Vehicles
            .slot_of(ptr)
            .map(|slot| Self::from_entity(Entity::known(ptr, slot, EntityKind::Vehicle)))
    }

    /// A vehicle from an entity known to be one.
    pub(crate) fn from_entity(ent: Entity<'g>) -> Self {
        Self {
            ptr: ent.address(),
            slot: ent.slot(),
            ent,
        }
    }

    /// The vehicle as a plain entity.
    pub fn entity(&self) -> Entity<'g> {
        self.ent
    }

    /// Whether the vehicle still exists.
    pub fn is_alive(&self) -> bool {
        Pool::Vehicles.slot_of(self.ptr) == Some(self.slot)
    }

    pub(crate) fn live(&self) -> Result<usize> {
        if self.is_alive() {
            Ok(self.ptr)
        } else {
            Err(Error::EntityGone)
        }
    }

    pub fn position(&self) -> Result<Vec3> {
        Ok(unsafe { engine::position(self.live()?) })
    }

    pub fn heading(&self) -> Result<f32> {
        Ok(unsafe { engine::heading(self.live()?) })
    }

    pub fn model(&self) -> Result<Model> {
        Ok(Model::from_hash(unsafe { engine::model_of(self.live()?) }))
    }

    /// Repairs the vehicle fully and cleans it, the way the game's own repair does. The repair
    /// shows on the next frame.
    pub fn repair(&self) -> Result<()> {
        // SAFETY: `live` checked the vehicle.
        unsafe { engine::repair_vehicle(self.live()?) };
        Ok(())
    }

    /// Puts the vehicle back on its wheels on the ground, keeping its heading.
    pub fn flip_upright(&self) -> Result<()> {
        // SAFETY: `live` checked the vehicle.
        if unsafe { engine::flip_upright(self.live()?) } {
            Ok(())
        } else {
            Err(Error::Refused("this kind of vehicle can't be flipped"))
        }
    }

    /// Sends the vehicle forward at `speed` metres per second (e.g. 40.0 for about 145 km/h).
    pub fn boost(&self, speed: f32) -> Result<()> {
        if !speed.is_finite() || !(0.0..=150.0).contains(&speed) {
            return Err(Error::InvalidArgument("the speed is 0 to 150 m/s"));
        }
        // SAFETY: `live` checked the vehicle.
        if unsafe { engine::set_forward_speed(self.live()?, speed) } {
            Ok(())
        } else {
            Err(Error::Refused("the vehicle has no physics"))
        }
    }

    /// Makes the vehicle take no damage (`true`) or normal damage again (`false`). The game keeps
    /// the setting for as long as the vehicle exists.
    pub fn set_invincible(&self, on: bool) -> Result<()> {
        let bits = if on { viper_rt::layout::game::VEH_DAMAGE_PROOF_ALL } else { 0 };
        // SAFETY: `live` checked the vehicle.
        if unsafe { engine::set_vehicle_damage_proof(self.live()?, bits) } {
            Ok(())
        } else {
            Err(Error::Refused("the vehicle has no damage state"))
        }
    }

    /// Whether the vehicle takes no damage.
    pub fn is_invincible(&self) -> Result<bool> {
        // SAFETY: `live` checked the vehicle.
        Ok(unsafe { engine::vehicle_damage_proof(self.live()?) } == Some(viper_rt::layout::game::VEH_DAMAGE_PROOF_ALL))
    }
}

/// The live cars of `model_hash` with their pool slot (index and generation).
fn known_vehicles(model_hash: u64) -> Vec<(usize, u32)> {
    Pool::Vehicles
        .live()
        .into_iter()
        // SAFETY: `live` only lists live pool slots.
        .filter(|&v| unsafe { engine::model_of(v) } == model_hash)
        .filter_map(|v| Pool::Vehicles.slot_of(v).map(|s| (v, s)))
        .collect()
}

/// Nearest live vehicle of `model_hash` within [`CHEAT_VEHICLE_RADIUS_M`] of `ped`, leaving out the
/// `known` ones (same object: same address and same slot generation).
///
/// # Safety
/// `ped` must be a live `CPed`.
unsafe fn find_cheat_vehicle(ped: usize, model_hash: u64, known: &[(usize, u32)]) -> Option<usize> {
    let here = engine::position(ped);
    let mut best: Option<(f32, usize)> = None;
    for v in Pool::Vehicles.live() {
        if engine::model_of(v) != model_hash {
            continue;
        }
        let slot = Pool::Vehicles.slot_of(v);
        if known.iter().any(|&(k, s)| k == v && Some(s) == slot) {
            continue;
        }
        // Distance on the ground plane: a car the cheat dropped high above the ped is still the one
        // to claim (by 3D distance it could fall outside the radius and never be found).
        let p = engine::position(v);
        let d = Vec3::new(p.x - here.x, p.y - here.y, 0.0).length();
        if d <= CHEAT_VEHICLE_RADIUS_M && best.is_none_or(|(b, _)| d < b) {
            best = Some((d, v));
        }
    }
    best.map(|(_, v)| v)
}
