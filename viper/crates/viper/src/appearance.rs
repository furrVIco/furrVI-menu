//! What peds wear: outfits and clothing items, through the game's own outfit commands.
//!
//! The game dresses a ped from **items** (each piece of clothing, hair and the like is one, named
//! by a hash, with a variant: a colour or style) and **outfits**, lists of items. A mod edits an
//! [`Outfit`] (start from what a ped wears, add, remove or restyle items), then
//! [`Outfit::apply`]s it: the game streams the items in and dresses the ped a moment later.
//!
//! ```ignore
//! let me = g.player()?;
//! let o = viper::appearance::Outfit::of(g, &me)?;     // what the player wears now
//! let items = o.items(g);
//! o.remove(g, items[0].hash)?;                         // take one piece off
//! o.apply(g, &me, |_, r| { viper::log!("dressed: {r:?}"); Ok(()) });
//! ```

use alloc::vec::Vec;

use viper_rt::command::{self as raw, Args};
use viper_rt::layout::game as cmd;

use crate::{Error, Game, Ped, Result, ScriptHandle};

/// How long [`Outfit::apply`] waits for the game to stream the items in.
pub const APPLY_TIMEOUT_MS: u64 = 10_000;

/// A clothing item (or a whole outfit, where an item is accepted): its hash and variant.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Item {
    pub hash: u32,
    pub variant: u32,
}

impl Item {
    fn slot(self) -> u64 {
        self.hash as u64 | (self.variant as u64) << 32
    }
}

/// An outfit the game holds for this mod: a list of items. Copyable; [`Outfit::release`] it when
/// done (the game has a few hundred for everyone). Dropping it does nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Outfit {
    handle: u32,
}

fn ped_handle(p: &Ped<'_>) -> Result<ScriptHandle> {
    p.entity().handle()
}

impl Outfit {
    /// A new, empty outfit.
    pub fn new(_: &Game<'_>) -> Result<Outfit> {
        // SAFETY: () -> u32.
        let h = unsafe { raw::call(&cmd::OUTFIT_CREATE, &Args::new(), 1) }.u32();
        if h & 0xFFFF == 0xFFFF {
            return Err(Error::Refused("no free outfit"));
        }
        Ok(Outfit { handle: h })
    }

    /// A new outfit holding everything `ped` wears now.
    pub fn of(g: &Game<'_>, ped: &Ped<'_>) -> Result<Outfit> {
        let o = Outfit::new(g)?;
        let mut a = Args::new();
        a.handle(ped_handle(ped).inspect_err(|_| o.release(g))?).u32(o.handle);
        // SAFETY: (Handle ped, u32 outfit) -> bool.
        if unsafe { raw::call(&cmd::OUTFIT_CAPTURE_PED, &a, 1) }.bool() {
            Ok(o)
        } else {
            o.release(g);
            Err(Error::Refused("the ped's clothes can't be read"))
        }
    }

    /// The game's handle for it.
    pub fn handle(self) -> u32 {
        self.handle
    }

    /// Its items (empty once released).
    pub fn items(self, _: &Game<'_>) -> Vec<Item> {
        // SAFETY: inside the hook; a stale handle reads as `None`.
        unsafe { viper_rt::engine::outfit_items(self.handle) }
            .unwrap_or_default()
            .into_iter()
            .map(|[hash, variant]| Item { hash, variant })
            .collect()
    }

    fn edit(self, c: &viper_rt::layout::Command, value: u64, what: &'static str) -> Result<()> {
        let mut a = Args::new();
        a.u32(self.handle).u64(value);
        // SAFETY: (u32 outfit, u64 or u32 value) -> bool.
        if unsafe { raw::call(c, &a, 1) }.bool() {
            Ok(())
        } else {
            Err(Error::Refused(what))
        }
    }

    /// Adds an item (or all the items of an outfit, by the outfit's hash).
    pub fn add(self, _: &Game<'_>, item: Item) -> Result<()> {
        self.edit(&cmd::OUTFIT_ADD_ITEM, item.slot(), "the game has no such item, or it doesn't fit")
    }

    /// Removes the item with this hash.
    pub fn remove(self, _: &Game<'_>, hash: u32) -> Result<()> {
        self.edit(&cmd::OUTFIT_REMOVE_ITEM, hash as u64, "the outfit has no such item")
    }

    /// Changes the variant of an item the outfit already holds.
    pub fn set_variant(self, _: &Game<'_>, item: Item) -> Result<()> {
        self.edit(&cmd::OUTFIT_SET_ITEM_VARIANT, item.slot(), "the outfit has no such item or variant")
    }

    fn request_id(self) -> [u64; 2] {
        let mut a = Args::new();
        a.u32(self.handle);
        // SAFETY: (u32 outfit) -> 12-byte request id in two slots.
        let r = unsafe { raw::call(&cmd::OUTFIT_REQUEST_ID, &a, 2) };
        [r.0[0], r.0[1] & 0xFFFF_FFFF]
    }

    fn is_loaded(self) -> bool {
        let id = self.request_id();
        let mut a = Args::new();
        a.u64(id[0]).u64(id[1]);
        // SAFETY: (12-byte request id in two slots) -> bool.
        unsafe { raw::call(&cmd::OUTFIT_REQUEST_IS_LOADED, &a, 1) }.bool()
    }

    /// Dresses `ped` in the outfit: the game streams its items in and changes the ped over the
    /// next frames; `done(g, result)` runs once the ped wears exactly the outfit (each stage
    /// within [`APPLY_TIMEOUT_MS`]). The game dresses the ped from a copy, so the outfit stays this
    /// mod's to edit, apply again or release.
    pub fn apply(
        self,
        g: &Game<'_>,
        ped: &Ped<'_>,
        done: impl FnOnce(&Game<'_>, Result<()>) -> Result<()> + 'static,
    ) -> Result<()> {
        let target = ped_handle(ped)?;
        // The game streams an outfit in once: dress the ped from a copy, so this one can be
        // edited and applied again.
        let items = self.items(g);
        if items.is_empty() {
            return Err(Error::InvalidArgument("the outfit is empty"));
        }
        let copy = Outfit::new(g)?;
        for &i in &items {
            if let Err(e) = copy.add(g, i) {
                copy.release(g);
                return Err(e);
            }
        }
        // SAFETY: inside the hook.
        if !unsafe { viper_rt::engine::outfit_request(copy.handle) } {
            copy.release(g);
            return Err(Error::Refused("the game won't stream the outfit"));
        }
        let finish = move |g: &Game<'_>, r: Result<()>| {
            copy.release(g);
            done(g, r)
        };
        g.when(APPLY_TIMEOUT_MS, move |_| copy.is_loaded(), move |g, loaded| {
            if !loaded {
                return finish(g, Err(Error::Refused("the outfit didn't stream in in time")));
            }
            let id = copy.request_id();
            let mut a = Args::new();
            a.handle(target).u64(id[0]).u64(id[1]).bool(false);
            // SAFETY: (Handle ped, 12-byte request id in two slots, bool) -> bool.
            if !unsafe { raw::call(&cmd::PED_APPLY_OUTFIT_REQUEST, &a, 1) }.bool() {
                return finish(g, Err(Error::EntityGone));
            }
            // The ped changes over the next frames: finish once it wears exactly the outfit.
            let mut want = items;
            want.sort_unstable_by_key(|i| i.hash);
            g.when(APPLY_TIMEOUT_MS, move |g| wears_exactly(g, target, &want), move |g, dressed| {
                finish(g, if dressed { Ok(()) } else { Err(Error::Refused("the ped didn't change in time")) })
            });
            Ok(())
        });
        Ok(())
    }

    /// Dresses `ped` in this outfit as it is, without rebuilding it item by item the way
    /// [`Outfit::apply`] does. Use it for an outfit captured with [`Outfit::of`]: some characters wear
    /// items that can't be added to an outfit by hash, so a rebuilt copy loses them (or fails with
    /// "no such item"). The game streams an outfit in once: apply each such outfit once, and release
    /// it (in `done` or later). `done(g, result)` runs once the ped wears exactly the outfit.
    pub fn apply_as_is(
        self,
        g: &Game<'_>,
        ped: &Ped<'_>,
        done: impl FnOnce(&Game<'_>, Result<()>) -> Result<()> + 'static,
    ) -> Result<()> {
        let target = ped_handle(ped)?;
        let mut want = self.items(g);
        if want.is_empty() {
            return Err(Error::InvalidArgument("the outfit is empty"));
        }
        // SAFETY: inside the hook.
        if !unsafe { viper_rt::engine::outfit_request(self.handle) } {
            return Err(Error::Refused("the game won't stream the outfit"));
        }
        want.sort_unstable_by_key(|i| i.hash);
        g.when(APPLY_TIMEOUT_MS, move |_| self.is_loaded(), move |g, loaded| {
            if !loaded {
                return done(g, Err(Error::Refused("the outfit didn't stream in in time")));
            }
            let id = self.request_id();
            let mut a = Args::new();
            a.handle(target).u64(id[0]).u64(id[1]).bool(false);
            // SAFETY: (Handle ped, 12-byte request id in two slots, bool) -> bool.
            if !unsafe { raw::call(&cmd::PED_APPLY_OUTFIT_REQUEST, &a, 1) }.bool() {
                return done(g, Err(Error::EntityGone));
            }
            g.when(APPLY_TIMEOUT_MS, move |g| wears_exactly(g, target, &want), move |g, dressed| {
                done(g, if dressed { Ok(()) } else { Err(Error::Refused("the ped didn't change in time")) })
            });
            Ok(())
        });
        Ok(())
    }

    /// Asks the game to stream this outfit's items in, without dressing anyone in it. While the outfit
    /// is held (not released), its items stay loaded: a ped dressed over again doesn't lose the items
    /// only its creation had loaded (seen in game: a story character's head, hair and skins dropped
    /// a second after an outfit was applied to it).
    pub fn stream(self, _: &Game<'_>) -> Result<()> {
        // SAFETY: inside the hook.
        if unsafe { viper_rt::engine::outfit_request(self.handle) } {
            Ok(())
        } else {
            Err(Error::Refused("the game won't stream the outfit"))
        }
    }

    /// Whether the outfit's items are loaded (after [`Outfit::stream`]).
    pub fn loaded(self, _: &Game<'_>) -> bool {
        self.is_loaded()
    }

    /// Gives the outfit back to the game.
    pub fn release(self, _: &Game<'_>) {
        let mut a = Args::new();
        a.u32(self.handle);
        // SAFETY: (u32 outfit).
        unsafe { raw::call(&cmd::OUTFIT_RELEASE, &a, 0) };
    }
}

/// Whether the ped behind `h` wears exactly `want` (sorted by hash).
fn wears_exactly(g: &Game<'_>, h: ScriptHandle, want: &[Item]) -> bool {
    let Some(p) = g.ped_from_handle(h) else { return false };
    let Ok(now) = Outfit::of(g, &p) else { return false };
    let mut have = now.items(g);
    now.release(g);
    have.sort_unstable_by_key(|i| i.hash);
    have == want
}

impl Ped<'_> {
    /// Whether the ped wears this item (or every item of this outfit).
    pub fn is_wearing(&self, hash: u32) -> Result<bool> {
        let mut a = Args::new();
        a.handle(ped_handle(self)?).u32(hash);
        // SAFETY: (Handle ped, u32 hash) -> bool.
        Ok(unsafe { raw::call(&cmd::PED_IS_WEARING, &a, 1) }.bool())
    }

    /// Takes an item (or an outfit's items) off the ped right away.
    pub fn take_off(&self, hash: u32) -> Result<()> {
        let mut a = Args::new();
        a.handle(ped_handle(self)?).u32(hash);
        // SAFETY: (Handle ped, u32 hash).
        unsafe { raw::call(&cmd::PED_STRIP_ITEM, &a, 0) };
        Ok(())
    }
}
