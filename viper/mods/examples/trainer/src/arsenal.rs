//! The Weapons tab: give / remove / refill everything, infinite ammo, no reload, saved loadouts,
//! and per-weapon equip, remove, max ammo and parts.
//!
//! Parts (attachments and finishes) are `weaponmod_<gun>_<part>` items. No command fits one to a
//! gun in this build, so the menu adds the part item through the inventory, the way a pickup does,
//! and reads the count back; whether the game fits it to the gun is up to the inventory.

use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;

use viper::{Error, Flow, Game, Item, Result, TaskId, Weapon, WeaponModel};

use crate::logic::{decode_loadout, encode_loadout, weapon_category_of, WEAPON_CATEGORIES};

/// Rounds asked for when giving a weapon (the game caps it at the weapon's maximum).
pub const GIVE_AMMO: u32 = 9_999;
/// Saved loadout slots.
pub const LOADOUTS: usize = 3;

#[derive(Default)]
pub struct ArsenalState {
    pub status: String,
    pub version: u32,
    pub busy: bool,
    no_reload: Option<TaskId>,
}

pub type Shared = Rc<RefCell<ArsenalState>>;

pub fn status(st: &Shared, text: String) {
    viper::log!("weapons: {text}");
    let mut s = st.borrow_mut();
    s.status = text;
    s.version = s.version.wrapping_add(1);
}

/// Every weapon the player could carry, with its category (unarmed attacks left out), by category
/// then name.
pub fn load(g: &Game<'_>) -> Vec<(WeaponModel, usize)> {
    let mut list: Vec<(WeaponModel, usize)> = g
        .weapons()
        .into_iter()
        .filter(|w| !w.name.is_empty())
        .filter_map(|w| weapon_category_of(w.weapon.hash(), w.group_hash).map(|c| (w, c)))
        .collect();
    for (w, c) in &list {
        viper::log!("weapons:   {:#010x} group {:#010x} {} -> {}", w.weapon.hash(), w.group_hash, w.name, WEAPON_CATEGORIES[*c]);
    }
    list.sort_by(|a, b| (a.1, a.0.name.to_lowercase()).cmp(&(b.1, b.0.name.to_lowercase())));
    list
}

fn owned(g: &Game<'_>, all: &[(WeaponModel, usize)]) -> Vec<Weapon> {
    let Ok(me) = g.player() else { return Vec::new() };
    all.iter().map(|(w, _)| w.weapon).filter(|&w| me.has_weapon(w).unwrap_or(false)).collect()
}

/// Gives every weapon the player doesn't have, one per tick.
pub fn give_all(g: &Game<'_>, st: &Shared, all: &[(WeaponModel, usize)]) {
    if st.borrow().busy {
        status(st, String::from("Still giving weapons; wait a moment"));
        return;
    }
    let Ok(me) = g.player() else { return };
    let todo: Vec<Weapon> = all.iter().map(|(w, _)| w.weapon).filter(|&w| me.can_take_weapon(w).unwrap_or(false)).collect();
    if todo.is_empty() {
        status(st, String::from("You already carry every weapon you can"));
        return;
    }
    st.borrow_mut().busy = true;
    status(st, format!("Giving {} weapons...", todo.len()));
    let st = st.clone();
    let (mut i, mut refused) = (0usize, 0u32);
    g.every(120, move |g| {
        if let Some(&w) = todo.get(i) {
            if g.player().and_then(|me| me.give_weapon(w, GIVE_AMMO)).is_err() {
                refused += 1;
            }
            i += 1;
            return Ok(Flow::Continue);
        }
        st.borrow_mut().busy = false;
        let given = todo.len() as u32 - refused;
        status(&st, if refused == 0 { format!("Gave {given} weapons") } else { format!("Gave {given} weapons; {refused} refused") });
        Ok(Flow::Stop)
    });
}

/// Fills every carried weapon to its maximum ammo and a full clip.
pub fn refill_all(g: &Game<'_>, all: &[(WeaponModel, usize)]) -> Result<String> {
    let me = g.player()?;
    let mut n = 0;
    for w in owned(g, all) {
        let max = me.max_ammo(w).unwrap_or(0);
        if max > 0 && me.set_ammo(w, max).is_ok() {
            let _ = me.fill_clip(w);
            n += 1;
        }
    }
    Ok(if n == 0 { String::from("No weapons with ammo to refill") } else { format!("Refilled {n} weapons") })
}

/// No reload: keeps the clip of the weapon in hand full from the rounds carried.
pub fn set_no_reload(g: &Game<'_>, st: &Shared, on: bool) {
    if let Some(t) = st.borrow_mut().no_reload.take() {
        g.cancel(t);
    }
    if on {
        let task = g.every(100, |g| {
            if let Ok(me) = g.player() {
                if let Ok(Some(w)) = me.weapon_in_hand() {
                    let _ = me.fill_clip(w);
                }
            }
            Ok(Flow::Continue)
        });
        st.borrow_mut().no_reload = Some(task);
    }
    status(st, format!("No reload: {}", if on { "on" } else { "off" }));
}

pub fn no_reload_on(st: &Shared) -> bool {
    st.borrow().no_reload.is_some()
}

fn loadout_key(slot: usize) -> String {
    format!("loadout.{}", slot + 1)
}

/// The weapons saved in a slot, `(weapon, ammo)`.
pub fn loadout(g: &Game<'_>, slot: usize) -> Vec<(u32, u32)> {
    g.store().get(&loadout_key(slot)).map(|s| decode_loadout(&s)).unwrap_or_default()
}

/// Saves the weapons the player carries (with their ammo) to a slot.
pub fn save_loadout(g: &Game<'_>, slot: usize, all: &[(WeaponModel, usize)]) -> Result<String> {
    let me = g.player()?;
    let items: Vec<(u32, u32)> = owned(g, all).into_iter().map(|w| (w.hash(), me.ammo(w).unwrap_or(0))).collect();
    if items.is_empty() {
        return Ok(String::from("You carry no weapons to save"));
    }
    let store = g.store();
    store.set(&loadout_key(slot), encode_loadout(&items))?;
    store.save()?;
    Ok(format!("Saved {} weapons to loadout {}", items.len(), slot + 1))
}

pub fn clear_loadout(g: &Game<'_>, slot: usize) -> Result<String> {
    let store = g.store();
    store.remove(&loadout_key(slot));
    store.save()?;
    Ok(format!("Loadout {} cleared", slot + 1))
}

/// Swaps the player's weapons for a saved loadout: takes everything away, then gives the saved
/// weapons one per tick once the removals have gone through.
pub fn equip_loadout(g: &Game<'_>, st: &Shared, slot: usize) {
    let items = loadout(g, slot);
    if items.is_empty() {
        status(st, format!("Loadout {} is empty", slot + 1));
        return;
    }
    if st.borrow().busy {
        status(st, String::from("Still busy; wait a moment"));
        return;
    }
    if let Err(e) = g.player().and_then(|me| me.remove_all_weapons()) {
        status(st, format!("Can't swap weapons: {e}"));
        return;
    }
    st.borrow_mut().busy = true;
    status(st, format!("Equipping loadout {}...", slot + 1));
    let st = st.clone();
    let start = g.now_ms() + 600;
    let mut i = 0usize;
    g.every(150, move |g| {
        if g.now_ms() < start {
            return Ok(Flow::Continue);
        }
        if let Some(&(w, ammo)) = items.get(i) {
            let _ = g.player().and_then(|me| me.give_weapon(Weapon::from_hash(w), ammo.max(1)));
            i += 1;
            return Ok(Flow::Continue);
        }
        st.borrow_mut().busy = false;
        status(&st, format!("Loadout {} equipped ({} weapons)", slot + 1, items.len()));
        Ok(Flow::Stop)
    });
}

/// Equips a weapon: gives it if the player doesn't have it, fills its ammo and draws it.
pub fn equip(g: &Game<'_>, w: Weapon) -> Result<String> {
    let me = g.player()?;
    if me.has_weapon(w)? {
        let max = me.max_ammo(w).unwrap_or(0);
        if max > 0 {
            me.set_ammo(w, max)?;
        }
        me.select_weapon(w)?;
        Ok(String::from("Equipped, ammo full"))
    } else {
        me.give_weapon(w, GIVE_AMMO)?;
        Ok(String::from("Given with full ammo"))
    }
}

pub fn remove(g: &Game<'_>, w: Weapon) -> Result<String> {
    match g.player()?.remove_weapon(w) {
        Ok(()) => Ok(String::from("Removed")),
        Err(Error::NotFound) => Ok(String::from("You don't have it")),
        Err(e) => Err(e),
    }
}

pub fn max_ammo(g: &Game<'_>, w: Weapon) -> Result<String> {
    let me = g.player()?;
    if !me.has_weapon(w)? {
        return Ok(String::from("You don't have it; Equip / Give first"));
    }
    let max = me.max_ammo(w)?;
    if max == 0 {
        return Ok(String::from("This weapon uses no ammo"));
    }
    me.set_ammo(w, max)?;
    let _ = me.fill_clip(w);
    Ok(format!("Ammo set to {max}"))
}

/// The parts of a weapon the game's item registry has, with the game's own name where it has one.
pub fn parts(g: &Game<'_>, weapon: Weapon, finishes: bool) -> Vec<(u32, String)> {
    crate::logic::weapon_parts(weapon.hash())
        .into_iter()
        .filter(|&(_, label)| crate::logic::is_finish(label) == finishes)
        .filter_map(|(h, label)| {
            let info = g.item_info(Item::from_hash(h))?;
            Some((h, info.name.filter(|n| !n.is_empty()).unwrap_or_else(|| String::from(label))))
        })
        .collect()
}

/// Adds a part to the inventory, or takes it back out if the player has it; reads it back shortly.
pub fn toggle_part(g: &Game<'_>, st: &Shared, part: u32, name: String) {
    let item = Item::from_hash(part);
    let Ok(me) = g.player() else { return };
    let have = me.item_count(item).unwrap_or(0);
    let res = if have > 0 { me.remove_item(item, have).map(|_| ()) } else { me.give_item(item, 1) };
    if let Err(e) = res {
        status(st, format!("{name}: {e}"));
        return;
    }
    status(st, format!("{name}: {}...", if have > 0 { "removing" } else { "adding" }));
    let st = st.clone();
    g.after(800, move |g| {
        let now = g.player().and_then(|me| me.item_count(item)).unwrap_or(0);
        let text = match (have > 0, now > 0) {
            (false, true) => format!("{name}: in your inventory. Check the gun to see if the game fitted it"),
            (false, false) => format!("{name}: the game didn't take it"),
            (true, false) => format!("{name}: removed"),
            (true, true) => format!("{name}: the game kept it"),
        };
        status(&st, text);
        Ok(())
    });
}
