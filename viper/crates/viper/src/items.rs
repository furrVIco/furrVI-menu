//! Inventory items: any item the game defines (consumables like coffee or body armour, ammo,
//! collectables, ...), counted, given and taken by the definition's hash.
//!
//! ```ignore
//! let me = g.player()?;
//! me.give_item(Item::BODY_ARMOR, 1)?;           // in the inventory a moment later
//! let n = me.item_count(Item::BODY_ARMOR)?;
//! for (item, count) in me.items()? { viper::log!("{:?} x{count}", g.item_info(item)); }
//! ```
//!
//! Giving and taking go through the inventory's own transactions, the way pickups add items, so
//! they land on a later frame: read the count back from a timer, not in the same call. Weapons are
//! items too, but give them with [`Player::give_weapon`](crate::Player::give_weapon) (which also
//! sets their ammo); [`Ped::remove_item`] takes a weapon away like any item.
//!
//! The game uses an item (eating, putting on armour) only when the player does so from the
//! inventory; no way to use one on the player's behalf is known yet.

use alloc::string::String;
use alloc::vec::Vec;

use viper_rt::engine;
use viper_rt::layout::game as g;

use crate::{Error, Game, Ped, Result};

/// An item definition, by the hash the game names it with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Item(u32);

impl Item {
    /// "Body Armor", a consumable the player puts on from the inventory.
    pub const BODY_ARMOR: Item = Item(g::ITEM_BODY_ARMOR);

    pub const fn from_hash(hash: u32) -> Self {
        Self(hash)
    }
    pub const fn hash(self) -> u32 {
        self.0
    }
}

/// What the game says about an item definition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemInfo {
    pub item: Item,
    /// The item's kind (a hash; consumables like coffee and body armour share one).
    pub kind: u32,
    /// Whether it is a weapon.
    pub is_weapon: bool,
    /// The name the game shows, if it has one.
    pub name: Option<String>,
}

/// The most of one item given or taken in one call.
pub const MAX_COUNT: u32 = 10_000;

impl Game<'_> {
    /// The definition of `item`, `None` if the game has no such item.
    pub fn item_info(&self, item: Item) -> Option<ItemInfo> {
        let (kind, label) = engine::item_def(item.0)?;
        Some(ItemInfo {
            item,
            kind,
            is_weapon: kind == g::ITEM_TYPE_WEAPON,
            name: self.text(label),
        })
    }
}

impl Ped<'_> {
    fn inventory(&self) -> Result<usize> {
        let ped = self.live()?;
        // SAFETY: `live` checked the ped.
        match unsafe { engine::inventory(ped) } {
            0 => Err(Error::NoInventory),
            inv => Ok(inv),
        }
    }

    /// How many of `item` the ped carries.
    pub fn item_count(&self, item: Item) -> Result<u32> {
        let inv = self.inventory()?;
        // SAFETY: a live ped's inventory.
        Ok(unsafe { engine::item_count(inv, item.0) })
    }

    /// Every item the ped carries, with how many.
    pub fn items(&self) -> Result<Vec<(Item, u32)>> {
        let inv = self.inventory()?;
        // SAFETY: a live ped's inventory.
        unsafe { Ok(engine::item_hashes(inv).into_iter().map(|h| (Item(h), engine::item_count(inv, h))).collect()) }
    }

    /// Adds `count` of `item` to the ped's inventory (a moment later). The inventory refuses an
    /// item none of its containers takes: consumables such as body armour need the bag the player
    /// gets during the story. Not for weapons: use `give_weapon`.
    pub fn give_item(&self, item: Item, count: u32) -> Result<()> {
        if count == 0 || count > MAX_COUNT {
            return Err(Error::InvalidArgument("a count from 1 to 10000"));
        }
        let (kind, _) = engine::item_def(item.0).ok_or(Error::NotFound)?;
        if kind == g::ITEM_TYPE_WEAPON {
            return Err(Error::InvalidArgument("a weapon: use give_weapon"));
        }
        let inv = self.inventory()?;
        // SAFETY: a live ped's inventory and an item the game defines.
        if unsafe { engine::give_items(inv, item.0, count) } {
            Ok(())
        } else {
            Err(Error::Refused("the inventory has no place for the item (e.g. no bag that takes consumables yet)"))
        }
    }

    /// Takes up to `count` of `item` from the ped (a moment later). Returns how many it had.
    pub fn remove_item(&self, item: Item, count: u32) -> Result<u32> {
        if count == 0 || count > MAX_COUNT {
            return Err(Error::InvalidArgument("a count from 1 to 10000"));
        }
        let inv = self.inventory()?;
        // SAFETY: a live ped's inventory.
        let have = unsafe { engine::item_count(inv, item.0) };
        if have == 0 {
            return Ok(0);
        }
        // SAFETY: as above.
        if unsafe { engine::take_items(inv, item.0, count.min(have)) } {
            Ok(have)
        } else {
            Err(Error::Refused("the inventory refused to give the item up"))
        }
    }

    /// Gives or takes `item` so the ped ends up with `count` (a moment later).
    pub fn set_item_count(&self, item: Item, count: u32) -> Result<()> {
        let have = self.item_count(item)?;
        match count.cmp(&have) {
            core::cmp::Ordering::Greater => self.give_item(item, count - have),
            core::cmp::Ordering::Less => self.remove_item(item, have - count).map(|_| ()),
            core::cmp::Ordering::Equal => Ok(()),
        }
    }

    /// Puts `count` body armour items in the ped's inventory: the player puts one on from the
    /// inventory (VIper can't use an item on their behalf yet). Refused while the player has no
    /// container for consumables (early in the story).
    pub fn give_armour(&self, count: u32) -> Result<()> {
        self.give_item(Item::BODY_ARMOR, count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items_by_hash() {
        assert_eq!(Item::BODY_ARMOR.hash(), 0xA4D3_299C);
        assert_eq!(Item::from_hash(5), Item(5));
    }
}
