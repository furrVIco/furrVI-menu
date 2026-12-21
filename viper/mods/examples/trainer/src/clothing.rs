//! Remove clothing, per character.
//!
//! On: the outfit the player's ped wears is saved, and the ped is dressed, through the game's own
//! outfit path, in that same outfit without its garments. Head, eyes, teeth, skin, brows, lashes,
//! hair, nails and the rest of the body stay exactly as they were. Off: that same ped gets exactly
//! the saved outfit back.
//!
//! SHVI's `player.remove_clothing` (an empty wardrobe bound over the ped) is no longer used. It took
//! the head and the body-upper skin away, and a head put back on top through an outfit was lost again
//! as soon as the game rebuilt the ped (after moving: head gone, teeth and brows floating, no nipples;
//! seen in game 2026-11-29 09:00 on Mandy).
//!
//! What counts as a garment comes from SixNG's wardrobe data for Lucia, Jason and Mandy
//! ([`crate::clothing_data`]). An item in neither table (a store item) is judged by the game's item
//! kind next to the known garments and body items of the same outfit; every decision is logged.
//!
//! The saved outfit belongs to one ped (address and model) and is never put on another character:
//! dressing Lucia in Mandy's saved outfit took Lucia's head off (VI-Patch issue #3 shows the same).

use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use viper::appearance::{Item as Wear, Outfit};
use viper::{Error, Flow, Game, Model, Result, TaskId};

use crate::clothing_data::{BODY, GARMENTS, NIPPLE_OWN, NIPPLE_SKINS, NIPPLE_STRIPPERS, PLAIN_UPPER_F};

// Mandy experiments removed 2026-11-29 10:40 (handoff sections 9 to 12; the code is in
// candidate-backups/before-mandy-look-*): Lucia's or Vicki's upper-body skin for nipples looked fake
// (and Vicki's item isn't loaded), and taking off Mandy's chest-shape kits changed nothing.

/// Swap a woman's plain upper-body skin for a nipple skin when stripping. Off: it broke Vicki (13:11).
const NIPPLE_SWAP: bool = false;
/// How long a restore waits for a strip still being applied.
const LANDED_WAIT_MS: u64 = 12_000;
/// How often a stripped player is checked for clothes the game put back.
const WATCH_MS: u64 = 1_500;
/// The least time between two re-strips of the same ped.
const REFIX_MS: u64 = 4_000;
/// How long after a restore reports done the ped is checked again for every saved item (17:02: Lucia
/// lost 6 items, head and body parts included, half a second after a restore that had finished).
const SETTLE_MS: u64 = 2_500;
/// A strip or restore in flight blocks the next press for at most this long.
const BUSY_MAX_MS: u64 = 30_000;

struct Stripped {
    address: usize,
    model: Model,
    saved: Outfit,
    /// A second capture of the same outfit: the game streams an outfit once, so a restore that doesn't
    /// take can try again as captured (13:11: Vicki's restore fell back to a rebuilt copy, which failed).
    spare: Outfit,
    /// The garments taken off (a re-strip happens when the game puts one back).
    off: Vec<u32>,
    /// The plain upper-body skin replaced by a nipple skin while stripped, if any.
    swap: Option<(u32, Wear)>,
    /// When the last strip was applied.
    at: u64,
    /// Set once the last strip has been applied (or failed).
    landed: Rc<Cell<bool>>,
}

#[derive(Default)]
pub struct ClothingState {
    stripped: Vec<Stripped>,
    watch: Option<TaskId>,
    /// Until when a strip or restore is still being applied (0: none). A press meanwhile is refused:
    /// stripping during a restore saved a half-dressed outfit as the original (17:02, Lucia), and
    /// stacked applies left a ped with no meshes at all.
    busy_until: Rc<Cell<u64>>,
    /// The outfit each ped was last dressed from, kept until the next one.
    worn: Vec<(usize, Outfit)>,
    /// A ped whose restore dropped items and that can't be dressed again: the menu swaps in a fresh copy
    /// of the character ([`take_broken`]).
    broken: Option<usize>,
}

/// The ped whose restore failed, once (see [`ClothingState::broken`]).
pub fn take_broken(st: &Shared) -> Option<usize> {
    st.borrow_mut().broken.take()
}

/// Whether a strip or restore is still in flight.
fn busy(g: &Game<'_>, st: &Shared) -> bool {
    g.now_ms() < st.borrow().busy_until.get()
}

/// Keeps `o` as the outfit the ped at `address` is dressed from, releasing the one it replaces.
fn keep_worn(g: &Game<'_>, st: &Shared, address: usize, o: Outfit) {
    let mut s = st.borrow_mut();
    if let Some(i) = s.worn.iter().position(|w| w.0 == address) {
        let (_, old) = s.worn.remove(i);
        if old.handle() != o.handle() {
            old.release(g);
        }
    }
    s.worn.push((address, o));
}

pub type Shared = Rc<RefCell<ClothingState>>;

/// The player's ped, as (address, model).
fn me(g: &Game<'_>) -> Result<(usize, Model)> {
    let p = g.player()?;
    Ok((p.address(), p.model()?))
}

/// Forgets saved outfits whose ped is gone or is now another model (a deleted Mandy's slot reused).
fn prune(g: &Game<'_>, st: &Shared) {
    let mut s = st.borrow_mut();
    let mut i = 0;
    while i < s.stripped.len() {
        let e = &s.stripped[i];
        let alive = g.ped_at(e.address).is_some_and(|p| p.model().is_ok_and(|m| m == e.model));
        if alive {
            i += 1;
        } else {
            let gone = s.stripped.remove(i);
            viper::log!("Remove clothing: forgot the outfit saved for ped {:#x} (gone or another model)", gone.address);
            gone.saved.release(g);
            gone.spare.release(g);
        }
    }
    let mut i = 0;
    while i < s.worn.len() {
        let a = s.worn[i].0;
        if g.ped_at(a).is_some() {
            i += 1;
        } else {
            let (_, o) = s.worn.remove(i);
            o.release(g);
        }
    }
}

/// Whether the player's current ped is stripped by this menu.
pub fn is_stripped(g: &Game<'_>, st: &Shared) -> bool {
    let Ok((a, m)) = me(g) else { return false };
    st.borrow().stripped.iter().any(|e| e.address == a && e.model == m)
}

/// Another page is about to dress the player: the outfit saved for this ped is let go, and its garments are no longer
/// taken off again. False while a change of this page is still being applied.
pub fn leave(g: &Game<'_>, st: &Shared) -> bool {
    if busy(g, st) {
        return false;
    }
    let Ok((a, m)) = me(g) else { return false };
    let mut s = st.borrow_mut();
    while let Some(i) = s.stripped.iter().position(|e| e.address == a && e.model == m) {
        let e = s.stripped.remove(i);
        e.saved.release(g);
        e.spare.release(g);
    }
    true
}

/// Splits an outfit into what stays on (body) and the garments that come off.
fn classify(g: &Game<'_>, items: &[Wear]) -> (Vec<Wear>, Vec<Wear>) {
    let kind_of = |h: u32| g.item_info(viper::Item::from_hash(h)).map(|i| i.kind);
    let garment_kinds: Vec<u32> = items.iter().filter(|i| GARMENTS.binary_search(&i.hash).is_ok()).filter_map(|i| kind_of(i.hash)).collect();
    let body_kinds: Vec<u32> = items.iter().filter(|i| BODY.binary_search(&i.hash).is_ok()).filter_map(|i| kind_of(i.hash)).collect();
    let (mut keep, mut off) = (Vec::new(), Vec::new());
    for it in items {
        let info = g.item_info(viper::Item::from_hash(it.hash));
        let name = info.as_ref().and_then(|i| i.name.clone()).unwrap_or_default();
        let kind = info.as_ref().map(|i| i.kind);
        let (garment, why) = if GARMENTS.binary_search(&it.hash).is_ok() {
            (true, "garment (SixNG)")
        } else if BODY.binary_search(&it.hash).is_ok() {
            (false, "body (SixNG)")
        } else {
            match kind {
                None => (false, "body (no item definition)"),
                Some(k) if garment_kinds.contains(&k) && !body_kinds.contains(&k) => (true, "garment (same kind as the garments)"),
                Some(k) if body_kinds.contains(&k) && !garment_kinds.contains(&k) => (false, "body (same kind as the body items)"),
                Some(_) if !name.is_empty() => (true, "garment (store item with a name)"),
                Some(_) => (false, "body (unnamed, unknown kind)"),
            }
        };
        viper::log!(
            "Remove clothing: item {:#010x} variant {:#x} kind {} \"{name}\": {why}",
            it.hash,
            it.variant,
            kind.map_or(alloc::string::String::from("-"), |k| alloc::format!("{k:#010x}"))
        );
        if garment { off.push(*it) } else { keep.push(*it) }
    }
    (keep, off)
}

/// How long the one-by-one strip may take before falling back to applying the stripped outfit.
const TAKE_OFF_WAIT_MS: u64 = 3_000;

/// Takes the garments `off` off the ped at `address` one at a time (`Ped::take_off`), leaving the rest
/// of what it wears untouched. Applying a whole stripped outfit (still the fallback, below) never
/// finished on Vicki and twice took her head, hair and body skin with it (13:11, 13:23). `done(ok)`
/// once the garments are off or the fallback finished.
fn strip_now(
    g: &Game<'_>,
    st: &Shared,
    address: usize,
    off: &[u32],
    swap: Option<(u32, Wear)>,
    what: &'static str,
    done: impl FnOnce(bool) + 'static,
) -> Result<()> {
    let p = g.ped_at(address).ok_or(Error::EntityGone)?;
    if swap.is_none() {
        for &h in off {
            let _ = p.take_off(h);
        }
        let off: Vec<u32> = off.to_vec();
        let off2 = off.clone();
        let still = move |g: &Game<'_>| -> Vec<u32> {
            let Some(p) = g.ped_at(address) else { return Vec::new() };
            off2.iter().copied().filter(|&h| p.is_wearing(h).unwrap_or(false)).collect()
        };
        let still2 = still.clone();
        let st2 = st.clone();
        g.when(TAKE_OFF_WAIT_MS, move |g| still(g).is_empty(), move |g, ok| {
            if ok {
                viper::log!("Remove clothing: {what}: {} garments taken off one by one", off.len());
                done(true);
                return Ok(());
            }
            let left = still2(g);
            viper::log!("Remove clothing: {what}: {} of {} garments still on after one-by-one ({left:#010x?}); applying the stripped outfit", left.len(), off.len());
            if strip_whole(g, &st2, address, &left, None, what, done).is_err() {
                viper::log!("Remove clothing: {what}: the stripped outfit couldn't be applied either");
            }
            Ok(())
        });
        return Ok(());
    }
    strip_whole(g, st, address, off, swap, what, done)
}

/// The fallback strip: captures what the ped wears, removes `off` (and swaps the skin), and applies that
/// outfit as it is (`Outfit::apply_as_is`).
fn strip_whole(
    g: &Game<'_>,
    st: &Shared,
    address: usize,
    off: &[u32],
    swap: Option<(u32, Wear)>,
    what: &'static str,
    done: impl FnOnce(bool) + 'static,
) -> Result<()> {
    let p = g.ped_at(address).ok_or(Error::EntityGone)?;
    let o = Outfit::of(g, &p)?;
    for &h in off {
        let _ = o.remove(g, h);
    }
    if let Some((plain, nipple)) = swap {
        let _ = o.remove(g, plain);
        if let Err(e) = o.add(g, nipple) {
            viper::log!("Remove clothing: nipple skin {:#010x} not added ({e}); keeping {plain:#010x}", nipple.hash);
            let _ = o.add(g, Wear { hash: plain, variant: nipple.variant });
        }
    }
    let n = o.items(g).len();
    let st2 = st.clone();
    let r = o.apply_as_is(g, &p, move |g, r| {
        viper::log!("Remove clothing: {what} (whole outfit, {n} items): {r:?}");
        if r.is_ok() { keep_worn(g, &st2, address, o) } else { o.release(g) }
        done(r.is_ok());
        Ok(())
    });
    if r.is_err() {
        o.release(g);
    }
    r
}

/// Whether the game knows `item` (an outfit accepts it): another character's items only while that
/// character's wardrobe is loaded.
fn item_exists(g: &Game<'_>, item: Wear) -> bool {
    let Ok(o) = Outfit::new(g) else { return false };
    let ok = o.add(g, item).is_ok();
    o.release(g);
    ok
}

/// For a woman stripped in the plain upper-body skin (no nipples; most outfits wear it, Vicki's at
/// 12:51 included, though her wardrobe has the nipple version): her own nipple skin, else a stripper's
/// that the game has loaded. `None` for men (they never wear `PLAIN_UPPER_F`), for anyone already
/// wearing a nipple skin, and when none is available.
fn nipple_swap(g: &Game<'_>, model: Model, keep: &[Wear]) -> Option<(u32, Wear)> {
    let plain = keep.iter().find(|i| PLAIN_UPPER_F.binary_search(&i.hash).is_ok())?;
    if keep.iter().any(|i| NIPPLE_SKINS.binary_search(&i.hash).is_ok()) {
        viper::log!("Remove clothing: already wears a nipple skin; no swap");
        return None;
    }
    let own = g.model_name_hash(model).and_then(|j| NIPPLE_OWN.binary_search_by_key(&j, |e| e.0).ok().map(|i| NIPPLE_OWN[i].1));
    for (hash, whose) in own.map(|h| (h, "her own")).into_iter().chain(NIPPLE_STRIPPERS.iter().map(|&h| (h, "a stripper's"))) {
        let w = Wear { hash, variant: plain.variant };
        if item_exists(g, w) {
            viper::log!("Remove clothing: upper-body skin {:#010x} swapped for {whose} nipple skin {hash:#010x}", plain.hash);
            return Some((plain.hash, w));
        }
        viper::log!("Remove clothing: {whose} nipple skin {hash:#010x} isn't loaded");
    }
    viper::log!("Remove clothing: no nipple skin available; keeping {:#010x}", plain.hash);
    None
}

/// Saves what the player wears and dresses it in the same outfit without its garments.
pub fn strip(g: &Game<'_>, st: &Shared) -> Result<()> {
    if busy(g, st) {
        viper::log!("Remove clothing: pressed while the last change is still being applied; ignored");
        return Err(Error::Refused("still changing clothes, try again in a moment"));
    }
    prune(g, st);
    let busy_until = st.borrow().busy_until.clone();
    busy_until.set(g.now_ms() + BUSY_MAX_MS);
    let r = strip_inner(g, st, busy_until.clone());
    if r.is_err() {
        busy_until.set(0);
    }
    r
}

fn strip_inner(g: &Game<'_>, st: &Shared, busy_until: Rc<Cell<u64>>) -> Result<()> {
    let player = g.player()?;
    let (address, model) = (player.address(), player.model()?);
    // Stripped already (the game may have redressed it): strip again from the first save.
    let again = st.borrow().stripped.iter().find(|e| e.address == address && e.model == model).map(|e| (e.off.clone(), e.swap, e.landed.clone()));
    if let Some((off, swap, landed)) = again {
        landed.set(false);
        let l2 = landed.clone();
        let b2 = busy_until.clone();
        if let Err(e) = strip_now(g, st, address, &off, swap, "stripped again", move |_| {
            l2.set(true);
            b2.set(0);
        }) {
            landed.set(true);
            return Err(e);
        }
        return Ok(());
    }
    let saved = Outfit::of(g, &player)?;
    let items = saved.items(g);
    // Mandy's added nipple skin (`mandy_skin`) is off at the user's request (10:40): it looked fake.
    let (keep, off) = classify(g, &items);
    viper::log!(
        "Remove clothing: ped {address:#x} model {:#x}: {} items, {} stay on, {} garments come off",
        model.hash(),
        items.len(),
        keep.len(),
        off.len()
    );
    if off.is_empty() || keep.is_empty() {
        saved.release(g);
        return Err(Error::Refused(if off.is_empty() { "no garments found to take off" } else { "nothing would stay on" }));
    }
    let off: Vec<u32> = off.iter().map(|i| i.hash).collect();
    // Off (13:11): swapping Vicki's plain upper-body skin for her own nipple skin left her without every
    // mesh item (head, hair, skins; teeth floating), and the restore failed. The game can't change a
    // spawned character's base skin this way.
    let swap = if NIPPLE_SWAP { nipple_swap(g, model, &keep) } else { None };
    let spare = match Outfit::of(g, &player) {
        Ok(o) => o,
        Err(e) => {
            saved.release(g);
            return Err(e);
        }
    };
    let landed = Rc::new(Cell::new(false));
    let l2 = landed.clone();
    if let Err(e) = strip_now(g, st, address, &off, swap, "stripped", move |_| {
        l2.set(true);
        busy_until.set(0);
    }) {
        saved.release(g);
        spare.release(g);
        return Err(e);
    }
    st.borrow_mut().stripped.push(Stripped {
        address,
        model,
        saved,
        spare,
        off,
        swap,
        at: g.now_ms(),
        landed,
    });
    watch(g, st);
    Ok(())
}

/// While the player is stripped: if the game puts a garment back (it rebuilds a ped's look now and
/// then), strip it again.
fn watch(g: &Game<'_>, st: &Shared) {
    if st.borrow().watch.is_some() {
        return;
    }
    let st2 = st.clone();
    let task = g.every(WATCH_MS, move |g| {
        if st2.borrow().stripped.is_empty() {
            st2.borrow_mut().watch = None;
            return Ok(Flow::Stop);
        }
        let Ok((address, model)) = me(g) else { return Ok(Flow::Continue) };
        let found = st2
            .borrow()
            .stripped
            .iter()
            .find(|e| e.address == address && e.model == model && e.landed.get() && g.now_ms() >= e.at + REFIX_MS)
            .map(|e| (e.off.clone(), e.swap, e.landed.clone()));
        let Some((off, swap, landed)) = found else { return Ok(Flow::Continue) };
        let Some(p) = g.ped_at(address) else { return Ok(Flow::Continue) };
        let Ok(now) = Outfit::of(g, &p) else { return Ok(Flow::Continue) };
        let back: Vec<u32> = now.items(g).iter().map(|i| i.hash).filter(|h| off.contains(h)).collect();
        now.release(g);
        if back.is_empty() {
            return Ok(Flow::Continue);
        }
        viper::log!("Remove clothing: the game put {} garments back on ped {address:#x} ({back:#010x?}); stripping again", back.len());
        if let Some(e) = st2.borrow_mut().stripped.iter_mut().find(|e| e.address == address) {
            e.at = g.now_ms();
        }
        landed.set(false);
        let l2 = landed.clone();
        if strip_now(g, &st2, address, &off, swap, "stripped again", move |_| l2.set(true)).is_err() {
            landed.set(true);
        }
        Ok(Flow::Continue)
    });
    st.borrow_mut().watch = Some(task);
}

/// Puts the saved outfit back on the player's ped. `Ok(false)` if nothing was saved for this ped.
/// `respawnable`: the character can be swapped for a fresh copy if its items drop (a character from the
/// full list); otherwise the other ways of dressing it are tried.
pub fn restore(g: &Game<'_>, st: &Shared, respawnable: bool) -> Result<bool> {
    if busy(g, st) {
        viper::log!("Remove clothing: restore pressed while the last change is still being applied; ignored");
        return Err(Error::Refused("still changing clothes, try again in a moment"));
    }
    prune(g, st);
    let (address, model) = me(g)?;
    let entry = {
        let mut s = st.borrow_mut();
        let i = s.stripped.iter().position(|e| e.address == address && e.model == model);
        i.map(|i| s.stripped.remove(i))
    };
    let Some(e) = entry else { return Ok(false) };
    let (saved, spare) = (e.saved, e.spare);
    let landed = e.landed;
    let busy_until = st.borrow().busy_until.clone();
    busy_until.set(g.now_ms() + BUSY_MAX_MS);
    let want: Vec<u32> = saved.items(g).iter().map(|i| i.hash).collect();
    let st2 = st.clone();
    viper::log!(
        "Remove clothing: ped {address:#x}: putting back {} saved items{}",
        saved.items(g).len(),
        if landed.get() { "" } else { " once the strip is applied" }
    );
    g.when(LANDED_WAIT_MS, move |_| landed.get(), move |g, _| {
        dress(g, &st2, address, model, respawnable, want, alloc::vec![(saved, true), (spare, true), (spare, false)], alloc::vec![saved, spare]);
        Ok(())
    });
    Ok(true)
}

/// Dresses the ped at `address` (if it is still `model`) in its saved outfit: each attempt in turn
/// (`(outfit, as captured)`; a rebuilt copy when not as captured) until one takes and the ped still
/// wears every saved item `want` [`SETTLE_MS`] later. The outfit it was dressed from is kept
/// ([`keep_worn`]); the others in `all` are released. Clears the busy mark when it ends.
fn dress(
    g: &Game<'_>,
    st: &Shared,
    address: usize,
    model: Model,
    respawnable: bool,
    want: Vec<u32>,
    mut attempts: Vec<(Outfit, bool)>,
    all: Vec<Outfit>,
) {
    let st_end = st.clone();
    let finish = move |g: &Game<'_>, all: &[Outfit], kept: Option<Outfit>| {
        for o in all {
            if kept.map_or(true, |k| k.handle() != o.handle()) {
                o.release(g);
            }
        }
        if let Some(k) = kept {
            keep_worn(g, &st_end, address, k);
        }
        st_end.borrow().busy_until.set(0);
    };
    let Some(p) = g.ped_at(address).filter(|p| p.model().is_ok_and(|m| m == model)) else {
        viper::log!("Remove clothing: restore skipped, ped {address:#x} is gone");
        return finish(g, &all, None);
    };
    if attempts.is_empty() {
        viper::log!("Remove clothing: restore failed: every attempt was refused");
        return finish(g, &all, None);
    }
    let (outfit, as_is) = attempts.remove(0);
    let n = outfit.items(g).len();
    let how = if as_is { "as captured" } else { "rebuilt" };
    let all2 = all.clone();
    let rest = attempts.clone();
    let st2 = st.clone();
    let want2 = want.clone();
    let done = move |g: &Game<'_>, r: Result<()>| {
        match r {
            Ok(()) => {
                viper::log!("Remove clothing: outfit restored ({n} items, {how}); checking again in {SETTLE_MS} ms");
                let mut once = Some((want2, rest, all2, finish));
                g.after(SETTLE_MS, move |g| {
                    let Some((want2, rest, all2, finish)) = once.take() else { return Ok(()) };
                    let missing: Vec<u32> = match g.ped_at(address) {
                        Some(p) => want2.iter().copied().filter(|&h| !p.is_wearing(h).unwrap_or(false)).collect(),
                        None => Vec::new(),
                    };
                    let kept = if as_is { Some(outfit) } else { None };
                    if missing.is_empty() {
                        viper::log!("Remove clothing: outfit restored exactly and still on ({n} items, {how})");
                        finish(g, &all2, kept);
                    } else if respawnable {
                        // The other captures fail the same way (17:14: spare timed out, rebuilt refused).
                        viper::log!("Remove clothing: {} items dropped after the restore ({missing:#010x?}); swapping in a fresh copy of the character", missing.len());
                        st2.borrow_mut().broken = Some(address);
                        finish(g, &all2, kept);
                    } else if !rest.is_empty() {
                        viper::log!("Remove clothing: {} items dropped after the restore ({missing:#010x?}); trying the next way", missing.len());
                        dress(g, &st2, address, model, respawnable, want2, rest, all2);
                    } else {
                        viper::log!("Remove clothing: {} items dropped after the restore ({missing:#010x?}); no way left", missing.len());
                        finish(g, &all2, kept);
                    }
                    Ok(())
                });
            }
            Err(e) => {
                viper::log!("Remove clothing: restore {how} didn't take ({e}); trying the next way");
                dress(g, &st2, address, model, respawnable, want2, rest, all2);
            }
        }
        Ok(())
    };
    let r = if as_is { outfit.apply_as_is(g, &p, done) } else { outfit.apply(g, &p, done) };
    if let Err(e) = r {
        viper::log!("Remove clothing: restore {how} not started ({e}); trying the next way");
        dress(g, st, address, model, respawnable, want, attempts, all);
    }
}
