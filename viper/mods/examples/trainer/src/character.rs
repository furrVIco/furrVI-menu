//! Set model. A ped this mod creates from a bare model comes out invisible (nothing dresses it), so
//! switching into one left the player controlling an invisible body. Instead the player switches
//! into a real, dressed character: one already in the world (a character this menu parked, the
//! game's own off-world second protagonist, a Mandy brought earlier), else one SHVI brings next to
//! the player (`player.bringsecond` for the second protagonist, `spawn.mandy` for Mandy).
//!
//! The ped the player leaves is parked out of the world, the way the game keeps its second story
//! character: high above where it stood, put back there every quarter second with its tasks cleared,
//! so it doesn't stand around or drive off. Switching to any character first looks for a ped of that
//! model anywhere in the world, so Jason, Lucia, Mandy and the original work in any order. (Asking
//! SHVI for the second protagonist after a switch could bring the wrong one, which the parking task
//! then sent straight back up: seen in game 2026-11-29 08:25, Mandy → Lucia failed until Restore.)

use alloc::boxed::Box;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;

use viper::appearance::{Item as Wear, Outfit};
use viper::{Flow, Game, Model, Ped, TaskId, Vec3};

/// The characters on offer: name, model key, and the SHVI command that brings one near the player.
pub const CHARACTERS: [(&str, u64, &[u8]); 3] = [
    ("Jason", 0xFBF1_DAE4_1545_B75D, b"player.bringsecond\r\n"),
    ("Lucia", 0x6B13_B6B4_3F95_9856, b"player.bringsecond\r\n"),
    ("Mandy", 0x9546_0BFD_B390_7738, b"settings.experimental on\r\nspawn.mandy\r\n"),
];
const MANDY: u64 = 0x9546_0BFD_B390_7738;
/// How long to wait for the character to appear.
const WAIT_MS: u64 = 8_000;
/// How far from the player to look for a character SHVI brought.
const NEAR_M: f32 = 25.0;
/// How high above its spot a parked ped is kept.
const PARK_UP_M: f32 = 2_000.0;
/// How often parked peds are put back.
const PARK_MS: u64 = 250;
/// At most this many characters from the full list are kept (parked) at once.
const MAX_EXTRAS: usize = 3;
/// How long a new character may take to load its model and wardrobe.
const CAST_WAIT_MS: u64 = 25_000;
/// A character dressed with fewer items than this is taken as not dressed (it would be invisible).
const MIN_DRESSED: usize = 4;

#[derive(Default)]
pub struct CharState {
    /// The player's own ped (address), while playing as someone else.
    original: Option<usize>,
    /// Parked peds: address and the spot they were taken from.
    parked: Vec<(usize, Vec3)>,
    /// What each parked ped wore when it was left (style variants included): the game can redress a
    /// parked story character (Lucia's white set came back black, seen in game), so it is put back.
    outfits: Vec<(usize, Outfit)>,
    /// Peds being dressed in their saved outfit right now. Parking one of these keeps the saved outfit:
    /// a capture taken mid-change holds only part of it (seen in game 10:28: switching back within two
    /// seconds saved 26 of Mandy's 39 items, and the next switch put back a naked, headless Mandy).
    dressing: Vec<usize>,
    /// Characters from [`crate::cast_data::CAST`] this menu created, oldest first. Deleted on Restore,
    /// They are parked when not in use, never deleted (see [`take_over`]).
    spawned: Vec<usize>,
    /// `(joaat of the model name, model key)` of every ped model the game has, sorted; read once.
    keys: Option<Vec<(u32, u64)>>,
    /// The `CAST` entry being loaded now (repeated presses are ignored until it is ready).
    loading: Option<usize>,
    task: Option<TaskId>,
    keeper: Option<TaskId>,
    /// Remove clothing stand-ins: `(dressed ped, its stripped copy)`. The dressed ped is never touched;
    /// Remove/Restore just switch between the two, so no outfit is ever put back on a ped (every restore
    /// by outfit lost items a second later on spawned characters: Vicki 17:14, Mandy's face 17:25).
    standins: Vec<(usize, usize)>,
    /// The ped the next switch must not redress (a stand-in switch).
    no_redress: Option<usize>,
    /// Peds this menu made that must not be used again (a broken copy, one that never got dressed). They
    /// stay parked: they aren't deleted (see [`take_over`]).
    retired: Vec<usize>,
    pub status: String,
    pub version: u32,
}

pub type Shared = Rc<RefCell<CharState>>;

fn status(st: &Shared, text: String) {
    viper::log!("character: {text}");
    let mut s = st.borrow_mut();
    s.status = text;
    s.version = s.version.wrapping_add(1);
}

fn name_of(model: Model) -> &'static str {
    CHARACTERS.iter().find(|c| Model::from_hash(c.1) == model).map_or("another ped", |c| c.0)
}

/// Parks the ped at `address` out of the world, and keeps it there. `home` is the spot it was taken
/// from (its position now when `None`).
fn park(g: &Game<'_>, st: &Shared, address: usize, home: Option<Vec3>) {
    let Some(p) = g.ped_at(address) else { return };
    let Some(at) = home.or_else(|| p.position().ok()) else { return };
    let mid_change = st.borrow().dressing.contains(&address) && st.borrow().outfits.iter().any(|e| e.0 == address);
    if mid_change {
        viper::log!("character: ped {address:#x} is still being dressed; keeping its saved outfit");
    } else if let Ok(o) = Outfit::of(g, &p) {
        let n = o.items(g).len();
        let mut s = st.borrow_mut();
        if let Some(i) = s.outfits.iter().position(|e| e.0 == address) {
            s.outfits.remove(i).1.release(g);
        }
        s.outfits.push((address, o));
        viper::log!("character: saved the outfit of ped {address:#x} ({n} items)");
    }
    let _ = p.clear_tasks();
    let _ = p.teleport(at + Vec3::new(0.0, 0.0, PARK_UP_M));
    {
        let mut s = st.borrow_mut();
        s.parked.retain(|e| e.0 != address);
        s.parked.push((address, at));
    }
    viper::log!("character: parked ped {address:#x} (was at {:.0}, {:.0}, {:.0})", at.x, at.y, at.z);
    keep_parked(g, st);
}

/// Starts the task that keeps parked peds out of the world, if it isn't running.
fn keep_parked(g: &Game<'_>, st: &Shared) {
    if st.borrow().keeper.is_some() {
        return;
    }
    let st2 = st.clone();
    let task = g.every(PARK_MS, move |g| {
        let me = g.player().map(|p| p.address()).unwrap_or(0);
        let parked = st2.borrow().parked.clone();
        let mut gone = Vec::new();
        for (addr, home) in parked {
            match g.ped_at(addr).filter(|p| p.address() != me) {
                Some(p) => {
                    let _ = p.clear_tasks();
                    let _ = p.teleport(home + Vec3::new(0.0, 0.0, PARK_UP_M));
                }
                None => gone.push(addr),
            }
        }
        let mut s = st2.borrow_mut();
        s.parked.retain(|e| !gone.contains(&e.0));
        if s.parked.is_empty() {
            s.keeper = None;
            return Ok(Flow::Stop);
        }
        Ok(Flow::Continue)
    });
    st.borrow_mut().keeper = Some(task);
}

fn unpark(st: &Shared, address: usize) {
    st.borrow_mut().parked.retain(|e| e.0 != address);
}

/// Mandy's look: her leopard bikini (wardrobe outfit `0x181B1544`, "bra bikini + undies gstring", pink
/// trim; the user's reference) plus the sets SixNG's `ped-variations` lists with every one of her
/// outfits: brows, lashes and skin (`0xDE172CC1`), head, eyes, eye caps and teeth (`0x918BB8A2`), hands
/// and feet (`0xAFEC3F81`) and her body-shape kit (`0xD915AECE`). SHVI's `spawn.mandy` asks for the
/// bikini, but it doesn't stick: seen in game she came out in other pieces, once without head, eyes and
/// hair (10:37), which a strip then showed as a headless body.
const MANDY_LOOK: [u32; 5] = [0x181B_1544, 0xDE17_2CC1, 0x918B_B8A2, 0xAFEC_3F81, 0xD915_AECE];
/// Mandy's head item: a saved Mandy outfit without it is broken and is replaced by [`MANDY_LOOK`].
const MANDY_HEAD: u32 = 0xDA41_B1AE;

/// Dresses `ped` in [`MANDY_LOOK`] when it is a Mandy with no saved outfit (just spawned) or a saved
/// outfit without her head. `false` if this isn't such a Mandy, or the look can't be built.
fn mandy_look(g: &Game<'_>, st: &Shared, ped: &Ped<'_>) -> bool {
    if !ped.model().is_ok_and(|m| m == Model::from_hash(MANDY)) {
        return false;
    }
    let address = ped.address();
    let saved = st.borrow().outfits.iter().find(|e| e.0 == address).map(|e| e.1);
    if saved.is_some_and(|o| o.items(g).iter().any(|i| i.hash == MANDY_HEAD)) {
        return false;
    }
    let Ok(o) = Outfit::new(g) else { return false };
    for hash in MANDY_LOOK {
        // An outfit's hash adds all its items. Try the plain variant, then her items' default state.
        let ok = [0u32, 0x44E2_1C90].iter().any(|&variant| o.add(g, Wear { hash, variant }).is_ok());
        if !ok {
            viper::log!("character: Mandy's look: set {hash:#010x} not added");
        }
    }
    let items = o.items(g);
    let n = items.len();
    if !items.iter().any(|i| i.hash == MANDY_HEAD) {
        viper::log!("character: Mandy's look has no head ({n} items); keeping what she wears");
        o.release(g);
        return false;
    }
    viper::log!(
        "character: dressing Mandy (ped {address:#x}) in her bikini look, {n} items{}",
        if saved.is_some() { " (her saved outfit had no head)" } else { "" }
    );
    {
        let mut s = st.borrow_mut();
        if let Some(i) = s.outfits.iter().position(|e| e.0 == address) {
            s.outfits.remove(i).1.release(g);
        }
        s.outfits.push((address, o));
        if !s.dressing.contains(&address) {
            s.dressing.push(address);
        }
    }
    let st2 = st.clone();
    if let Err(e) = o.apply(g, ped, move |_, r| {
        viper::log!("character: Mandy's bikini look ({n} items): {r:?}");
        st2.borrow_mut().dressing.retain(|&a| a != address);
        Ok(())
    }) {
        viper::log!("character: Mandy's bikini look not applied: {e}");
        st.borrow_mut().dressing.retain(|&a| a != address);
    }
    true
}

/// Dresses `ped` (now the player again) in what it wore when it was parked. The saved outfit stays
/// saved (the game dresses from a copy) until the ped is parked again once dressed.
fn redress(g: &Game<'_>, st: &Shared, ped: &Ped<'_>) {
    let address = ped.address();
    let saved = st.borrow().outfits.iter().find(|e| e.0 == address).map(|e| e.1);
    let Some(o) = saved else { return };
    let n = o.items(g).len();
    {
        let mut s = st.borrow_mut();
        if !s.dressing.contains(&address) {
            s.dressing.push(address);
        }
    }
    let st2 = st.clone();
    if let Err(e) = o.apply(g, ped, move |_, r| {
        viper::log!("character: outfit put back ({n} items): {r:?}");
        st2.borrow_mut().dressing.retain(|&a| a != address);
        Ok(())
    }) {
        viper::log!("character: outfit not put back: {e}");
        st.borrow_mut().dressing.retain(|&a| a != address);
    }
}

/// A ped of `target` already in the world (not the player): the original first, then ones this menu
/// parked, then any other (the game's own off-world second protagonist, an earlier Mandy).
/// Peds another feature drives (the personal menu's multiplayer stand-ins, 2026-12-02): never taken over. Taking
/// Bot Mandy's stand-in as the player left the multiplayer plugin moving the player ("tripping").
pub static AVOID: [core::sync::atomic::AtomicUsize; 16] = [const { core::sync::atomic::AtomicUsize::new(0) }; 16];

fn avoided(ptr: usize) -> bool {
    ptr != 0 && AVOID.iter().any(|a| a.load(core::sync::atomic::Ordering::Relaxed) == ptr)
}

fn find_existing<'g>(g: &'g Game<'_>, st: &Shared, target: Model, me: usize) -> Option<Ped<'g>> {
    let (original, parked, skip): (Option<usize>, Vec<usize>, Vec<usize>) = {
        let s = st.borrow();
        // Not a stripped stand-in, nor a retired ped.
        let skip = s.standins.iter().map(|p| p.1).chain(s.retired.iter().copied()).collect();
        (s.original, s.parked.iter().map(|e| e.0).collect(), skip)
    };
    let is_target = |p: &Ped<'_>| {
        p.address() != me && !skip.contains(&p.address()) && !avoided(p.address()) && p.model().is_ok_and(|m| m == target)
    };
    if let Some(p) = original.and_then(|a| g.ped_at(a)).filter(|p| is_target(p)) {
        return Some(p);
    }
    if let Some(p) = parked.iter().filter_map(|&a| g.ped_at(a)).find(|p| is_target(p)) {
        return Some(p);
    }
    g.peds().into_iter().find(|p| is_target(p))
}

/// Brings `ped` in front of the player and switches into it. The ped left is parked; a Mandy left
/// on Restore is deleted (parked if the game keeps her).
fn take_over(g: &Game<'_>, st: &Shared, ped: &Ped<'_>, name: &str) {
    let Ok(me) = g.player() else { return };
    if me.vehicle().ok().flatten().is_some() {
        // The vehicle stays where it is.
        let _ = me.warp_out();
    }
    let left = me.address();
    unpark(st, ped.address());
    // The new character takes the player's exact spot and facing. The ped left is lifted out of the way
    // first: two peds in one spot push each other apart, which moved the player at every switch.
    let spot = me.position().ok();
    if let (Some(at), Ok(h)) = (spot, me.heading()) {
        let _ = me.teleport(at + Vec3::new(0.0, 0.0, PARK_UP_M));
        let _ = ped.teleport(at);
        let _ = ped.set_heading(h);
        viper::log!("character: {name} placed at the player's spot ({:.2}, {:.2}, {:.2})", at.x, at.y, at.z);
    }
    if st.borrow().original.is_none() {
        st.borrow_mut().original = Some(left);
    }
    match g.switch_player_to(ped) {
        Ok(()) => {
            let back_home = st.borrow().original == Some(ped.address());
            if back_home {
                st.borrow_mut().original = None;
            }
            let skip = st.borrow_mut().no_redress.take() == Some(ped.address());
            if !skip && !mandy_look(g, st, ped) {
                redress(g, st, ped);
            }
            // Peds this menu had SHVI make are never deleted, only parked out of sight and used again:
            // SHVI makes them on a game script's thread (instance 9), and deleting one from here left
            // that script with a dead entity (18:05 crash in its tick, 56 s after the switch from Ali to
            // Bianca deleted Ali). The trim of "extras" also deleted the ped just left.
            park(g, st, left, spot);
            let n = st.borrow().spawned.len();
            if n > MAX_EXTRAS {
                viper::log!("character: {n} characters made by this menu are parked (kept, not deleted)");
            }
            status(st, if back_home { String::from("Original character restored") } else { format!("Now playing as {name}") });
        }
        Err(e) => {
            // The player stays the old ped: put it back where it stood.
            if let Some(at) = spot {
                let _ = me.teleport(at);
            }
            // Still the old ped: it is no one's to restore to.
            if st.borrow().original == Some(left) && g.player().is_ok_and(|p| p.address() == left) {
                st.borrow_mut().original = None;
            }
            status(st, format!("Can't switch to {name}: {e}"));
        }
    }
}

fn cancel_pending(g: &Game<'_>, st: &Shared) {
    if let Some(t) = st.borrow_mut().task.take() {
        g.cancel(t);
    }
    st.borrow_mut().loading = None;
}

/// Switches the player into the character, bringing it first if it isn't in the world.
pub fn switch_to(g: &Game<'_>, st: &Shared, index: usize) {
    let Some(&(name, key, request)) = CHARACTERS.get(index) else { return };
    let target = Model::from_hash(key);
    let me = match g.player() {
        Ok(p) => p,
        Err(e) => return status(st, format!("{name}: {e}")),
    };
    let now = me.model();
    viper::log!(
        "character: {name} asked while playing as {} (ped {:#x}); original {:?}, parked {}",
        now.as_ref().map_or("?", |m| name_of(*m)),
        me.address(),
        st.borrow().original,
        st.borrow().parked.len()
    );
    if now.is_ok_and(|m| m == target) {
        return status(st, format!("Already playing as {name}"));
    }
    cancel_pending(g, st);
    if let Some(ped) = find_existing(g, st, target, me.address()) {
        viper::log!("character: {name} found in the world (ped {:#x}), bringing it", ped.address());
        return take_over(g, st, &ped, name);
    }
    if !crate::request_shvi_cmd(request) {
        return status(st, String::from("Couldn't reach SHVI (busy, or not loaded); try again"));
    }
    status(st, format!("Bringing {name}..."));
    let st2 = st.clone();
    let until = g.now_ms() + WAIT_MS;
    let task = g.every(200, move |g| {
        let Ok(me) = g.player() else { return Ok(Flow::Continue) };
        let Ok(at) = me.position() else { return Ok(Flow::Continue) };
        let near = g
            .peds_near(at, NEAR_M)
            .into_iter()
            .find(|p| p.model().is_ok_and(|m| m == target) && p.address() != me.address() && !avoided(p.address()));
        // SHVI may have brought it somewhere else (or the game just made it): anywhere will do.
        let found = near.or_else(|| find_existing(g, &st2, target, me.address()));
        let Some(ped) = found else {
            if g.now_ms() >= until {
                status(&st2, format!("{name} didn't appear (the game may not have {name} loaded right now)"));
                st2.borrow_mut().task = None;
                return Ok(Flow::Stop);
            }
            return Ok(Flow::Continue);
        };
        st2.borrow_mut().task = None;
        take_over(g, &st2, &ped, name);
        Ok(Flow::Stop)
    });
    st.borrow_mut().task = Some(task);
}

/// Switches back to the player's own character, next to where the player is now.
pub fn restore(g: &Game<'_>, st: &Shared) {
    cancel_pending(g, st);
    let Some(orig) = st.borrow().original else { return status(st, String::from("Already the original character")) };
    let Some(ped) = g.ped_at(orig) else {
        st.borrow_mut().original = None;
        unpark(st, orig);
        return status(st, String::from("The original character is gone (the game removed it)"));
    };
    if g.player().is_ok_and(|p| p.address() == orig) {
        st.borrow_mut().original = None;
        return status(st, String::from("Already the original character"));
    }
    let name = ped.model().map_or("the original character", name_of);
    take_over(g, st, &ped, name);
}

// ---------------------------------------------------------------------------------------------------
// More characters: every cs_/u_/g_/sc_ character with a wardrobe outfit ([`crate::cast_data::CAST`]).
//
// The game's model keys can't be made from names, so the menu reads every ped model the game has
// once (`Game::ped_models`) and matches the joaat of each one's internal name against the list. A new
// character is created from its model 2,000 m up (out of sight), dressed in its first outfit with
// that outfit's head, body and shape sets (a ped made from a bare model is invisible until dressed),
// and only then switched into on the player's spot. Made ones are kept parked and used again.

use crate::cast_data::CAST;

/// The model key of `CAST` entry `index`, if the game has that model.
pub fn cast_key(g: &Game<'_>, st: &Shared, index: usize) -> Option<u64> {
    let (h, ..) = *CAST.get(index)?;
    if st.borrow().keys.is_none() {
        let mut keys: Vec<(u32, u64)> =
            g.ped_models().into_iter().filter_map(|m| g.model_name_hash(m).map(|n| (n, m.hash()))).collect();
        keys.sort_unstable();
        let found = CAST.iter().filter(|c| keys.binary_search_by_key(&c.0, |k| k.0).is_ok()).count();
        viper::log!("character: {} ped models read; {found} of {} listed characters found", keys.len(), CAST.len());
        st.borrow_mut().keys = Some(keys);
    }
    let s = st.borrow();
    let keys = s.keys.as_ref()?;
    keys.binary_search_by_key(&h, |k| k.0).ok().map(|i| keys[i].1)
}

/// The `CAST` entries the game has, as indexes, whose names contain `filter` (any case).
pub fn cast_list(g: &Game<'_>, st: &Shared, filter: &str) -> Vec<usize> {
    let f = filter.to_lowercase();
    (0..CAST.len())
        .filter(|&i| f.is_empty() || CAST[i].1.to_lowercase().contains(&f) || CAST[i].2.contains(&f))
        .filter(|&i| cast_key(g, st, i).is_some())
        .collect()
}

/// How many items `ped` wears (0 if unreadable): a ped wearing fewer than [`MIN_DRESSED`] is invisible.
fn worn(g: &Game<'_>, ped: &Ped<'_>) -> usize {
    Outfit::of(g, ped).map_or(0, |o| {
        let n = o.items(g).len();
        o.release(g);
        n
    })
}

/// Switches the player into `CAST` entry `index`: one already in the world (and dressed), else a new
/// one. A new one is made by SHVI (`spawn.ped_key`) through the game's own script ped creation, which
/// gives it its default look; the menu waits until it wears an outfit, then switches on the player's
/// spot. (Made directly from the bare model, 11:40 test, characters stayed undressed: invisible.)
pub fn switch_to_cast(g: &Game<'_>, st: &Shared, index: usize) {
    cast_switch(g, st, index, false);
}

/// Whether a character is being loaded right now.
pub fn is_loading(st: &Shared) -> bool {
    st.borrow().loading.is_some()
}

/// The `CAST` entry of `model`, if it is a character from the full list.
pub fn cast_index_of(g: &Game<'_>, st: &Shared, model: Model) -> Option<usize> {
    if st.borrow().keys.is_none() {
        let _ = cast_key(g, st, 0);
    }
    let joaat = {
        let s = st.borrow();
        s.keys.as_ref()?.iter().find(|k| k.1 == model.hash())?.0
    };
    CAST.iter().position(|c| c.0 == joaat)
}

/// Swaps the player for a fresh, fully dressed copy of the character it plays (one from the full
/// list), on the same spot, and deletes the one it was: its clothes couldn't be put back.
pub fn respawn_player(g: &Game<'_>, st: &Shared) -> bool {
    let Ok(me) = g.player() else { return false };
    let Some(index) = me.model().ok().and_then(|m| cast_index_of(g, st, m)) else { return false };
    viper::log!("character: replacing ped {:#x} with a fresh {}", me.address(), CAST[index].1);
    cast_switch(g, st, index, true);
    true
}

/// [`switch_to_cast`]; `replace`: make a new copy even when already playing it, and delete the old one.
fn cast_switch(g: &Game<'_>, st: &Shared, index: usize, replace: bool) {
    let Some(&(_, name, model_name, _)) = CAST.get(index) else { return };
    if st.borrow().loading == Some(index) {
        return status(st, format!("Still loading {name}..."));
    }
    let Some(key) = cast_key(g, st, index) else {
        return status(st, format!("{name}: the game has no {model_name} model"));
    };
    let target = Model::from_hash(key);
    let me = match g.player() {
        Ok(p) => p,
        Err(e) => return status(st, format!("{name}: {e}")),
    };
    viper::log!("character: {name} ({model_name}, model {key:#x}) asked while playing ped {:#x}", me.address());
    if !replace && me.model().is_ok_and(|m| m == target) {
        return status(st, format!("Already playing as {name}"));
    }
    cancel_pending(g, st);
    let old = me.address();
    if replace {
        // Not an existing copy: those may have dropped items the same way.
    } else if let Some(ped) = find_existing(g, st, target, me.address()).filter(|p| worn(g, p) >= MIN_DRESSED) {
        viper::log!("character: {name} found in the world (ped {:#x}), bringing it", ped.address());
        return take_over(g, st, &ped, name);
    }
    let st2 = st.clone();
    spawn_then(g, st, key, name, index, MIN_DRESSED, None, Box::new(move |g, ped| {
        let a = ped.address();
        take_over(g, &st2, ped, name);
        if replace && g.player().is_ok_and(|p| p.address() == a) && st2.borrow().original != Some(old) {
            st2.borrow_mut().retired.push(old);
            park(g, &st2, old, None);
            viper::log!("character: the old {name} (ped {old:#x}) is parked and won't be used again");
        }
    }));
}

/// VicePeds setups use one skinned drawable, so unlike the stock cast one
/// confirmed item is enough. Never change the ped before that item exists.
pub fn switch_to_custom_body(g: &Game<'_>, st: &Shared, key: u64) -> bool {
    if is_loading(st) { return false; }
    let Ok(me) = g.player() else { return false; };
    let target = Model::from_hash(key);
    if me.model().is_ok_and(|m| m == target) && worn(g, &me) > 0 { return true; }
    cancel_pending(g, st);
    if let Some(ped) = find_existing(g, st, target, me.address()).filter(|p| worn(g, p) > 0) {
        take_over(g, st, &ped, "Custom Body");
        return true;
    }
    let state = st.clone();
    spawn_then(g, st, key, "Custom Body", usize::MAX - 1, 1, None, Box::new(move |g, ped| {
        take_over(g, &state, ped, "Custom Body");
    }));
    true
}

/// Makes a new ped of model `key` (SHVI `spawn.ped_key`, the game's own script ped creation, which gives
/// it its default look), waits until it is dressed (and wears `needs`, if given), then calls `then`.
/// `tag` marks what is loading (repeat presses are refused meanwhile).
fn spawn_then(
    g: &Game<'_>,
    st: &Shared,
    key: u64,
    name: &'static str,
    tag: usize,
    minimum_items: usize,
    needs: Option<u32>,
    then: Box<dyn FnOnce(&Game<'_>, &Ped<'_>)>,
) {
    let target = Model::from_hash(key);
    let before: Vec<usize> = g.peds().iter().filter(|p| p.model().is_ok_and(|m| m == target)).map(|p| p.address()).collect();
    st.borrow_mut().loading = Some(tag);
    status(st, format!("Loading {name}..."));
    let st2 = st.clone();
    let until = g.now_ms() + CAST_WAIT_MS;
    let mut asked = false;
    let mut made: Option<usize> = None;
    let mut then = Some(then);
    let task = g.every(250, move |g| {
        let finish = |st: &Shared| {
            let mut s = st.borrow_mut();
            s.loading = None;
            s.task = None;
        };
        if g.now_ms() >= until {
            let why = match (asked, made) {
                (false, _) => format!("{name}'s model didn't load in time"),
                (true, None) => format!("SHVI didn't create {name} (see shvi.log)"),
                (true, Some(_)) => format!("{name} appeared but never got dressed"),
            };
            if let Some(a) = made {
                st2.borrow_mut().retired.push(a);
                park(g, &st2, a, None);
            }
            finish(&st2);
            status(&st2, why);
            return Ok(Flow::Stop);
        }
        // 1. Stream the model in, then ask SHVI to create the ped.
        if !asked {
            match g.request_model(target) {
                Ok(true) => {}
                Ok(false) => return Ok(Flow::Continue),
                Err(e) => {
                    finish(&st2);
                    status(&st2, format!("Couldn't load {name}: {e}"));
                    return Ok(Flow::Stop);
                }
            }
            let cmd = format!("settings.experimental on\r\nspawn.ped_key {key:#x}\r\n");
            if !crate::request_shvi_cmd(cmd.as_bytes()) {
                return Ok(Flow::Continue); // SHVI busy with an earlier command: try again next time
            }
            viper::log!("character: {name} model loaded; asked SHVI to create it");
            asked = true;
            return Ok(Flow::Continue);
        }
        // 2. Find the new ped (one that wasn't there before).
        if made.is_none() {
            made = g
                .peds()
                .into_iter()
                .find(|p| p.model().is_ok_and(|m| m == target) && !before.contains(&p.address()) && !avoided(p.address()))
                .map(|p| p.address());
            if let Some(a) = made {
                viper::log!("character: {name} created (ped {a:#x}); waiting for its outfit");
                st2.borrow_mut().spawned.push(a);
            }
            return Ok(Flow::Continue);
        }
        // 3. Use it once it wears an outfit.
        let Some(a) = made else { return Ok(Flow::Continue) };
        let Some(ped) = g.ped_at(a) else {
            finish(&st2);
            status(&st2, format!("{name} was removed by the game before it was ready"));
            return Ok(Flow::Stop);
        };
        let n = worn(g, &ped);
        if n < minimum_items || needs.is_some_and(|h| !ped.is_wearing(h).unwrap_or(false)) {
            return Ok(Flow::Continue);
        }
        viper::log!("character: {name} is dressed ({n} items)");
        finish(&st2);
        if let Some(f) = then.take() {
            f(g, &ped);
        }
        Ok(Flow::Stop)
    });
    st.borrow_mut().task = Some(task);
}

// ---------------------------------------------------------------------------------------------------
// Remove clothing stand-ins.

/// Loading tag of a stand-in.
const STANDIN_TAG: usize = usize::MAX;

/// Forgets stand-in pairs whose peds are gone.
fn prune_standins(g: &Game<'_>, st: &Shared) {
    st.borrow_mut().standins.retain(|&(p, q)| g.ped_at(p).is_some() && g.ped_at(q).is_some());
}

/// The model key and name a stand-in of `model` is made from: Mandy and the characters from the full
/// list. Not Jason or Lucia (the story characters keep the outfit-based strip).
fn standin_of(g: &Game<'_>, st: &Shared, model: Model) -> Option<(u64, &'static str)> {
    if CHARACTERS[..2].iter().any(|c| Model::from_hash(c.1) == model) {
        return None;
    }
    if model == Model::from_hash(MANDY) {
        return Some((MANDY, "Mandy"));
    }
    let i = cast_index_of(g, st, model)?;
    Some((model.hash(), CAST[i].1))
}

/// Switches the player to `to` (a stand-in pair member) without redressing it.
fn switch_quiet(g: &Game<'_>, st: &Shared, to: &Ped<'_>, name: &str) {
    st.borrow_mut().no_redress = Some(to.address());
    take_over(g, st, to, name);
    st.borrow_mut().no_redress = None;
}

/// Remove clothing for Mandy and full-list characters: the player switches to a stripped copy of its
/// character (made the first time, then stripped with `strip`), and the dressed one waits parked,
/// untouched. `false` when this character has no stand-in (strip the player itself).
pub fn strip_with_standin(g: &Game<'_>, st: &Shared, strip: Rc<dyn Fn(&Game<'_>)>) -> bool {
    prune_standins(g, st);
    let Ok(me) = g.player() else { return false };
    let Ok(model) = me.model() else { return false };
    let Some((key, name)) = standin_of(g, st, model) else { return false };
    let addr = me.address();
    let pair = st.borrow().standins.iter().copied().find(|&(p, q)| p == addr || q == addr);
    match pair {
        Some((_, q)) if q == addr => {
            strip(g);
            true
        }
        Some((_, q)) => {
            let Some(qp) = g.ped_at(q) else { return false };
            viper::log!("character: Remove clothing: switching to the stripped {name} (ped {q:#x})");
            switch_quiet(g, st, &qp, name);
            strip(g);
            true
        }
        None => {
            if st.borrow().loading.is_some() {
                return true;
            }
            cancel_pending(g, st);
            viper::log!("character: Remove clothing: making a stand-in {name} for ped {addr:#x}");
            let st2 = st.clone();
            let needs = (key == MANDY).then_some(MANDY_HEAD);
            spawn_then(g, st, key, name, STANDIN_TAG, MIN_DRESSED, needs, Box::new(move |g, q| {
                if !g.player().is_ok_and(|p| p.address() == addr) {
                    viper::log!("character: the player changed while the stand-in loaded; not switching");
                    return;
                }
                switch_quiet(g, &st2, q, name);
                if g.player().is_ok_and(|p| p.address() == q.address()) {
                    st2.borrow_mut().standins.push((addr, q.address()));
                    strip(g);
                }
            }));
            true
        }
    }
}

/// Remove clothing off for a stand-in: back to the dressed ped. `false` when the player isn't one.
pub fn restore_standin(g: &Game<'_>, st: &Shared) -> bool {
    prune_standins(g, st);
    let Ok(me) = g.player() else { return false };
    let addr = me.address();
    let pair = st.borrow().standins.iter().copied().find(|&(_, q)| q == addr);
    let Some((p, _)) = pair else { return false };
    let Some(pp) = g.ped_at(p) else { return false };
    let name = me.model().ok().and_then(|m| standin_of(g, st, m)).map_or("the character", |x| x.1);
    viper::log!("character: Remove clothing off: switching back to the dressed {name} (ped {p:#x})");
    switch_quiet(g, st, &pp, name);
    true
}


/// The list name of `model`, if it is a character from [`CAST`] (once the model list has been read).
pub fn cast_name(st: &Shared, model: Model) -> Option<&'static str> {
    let s = st.borrow();
    let keys = s.keys.as_ref()?;
    let joaat = keys.iter().find(|k| k.1 == model.hash())?.0;
    CAST.iter().find(|c| c.0 == joaat).map(|c| c.1)
}
