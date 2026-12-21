//! Vehicle appearance, customisation items, part state flags, and tyres.
//!
//! **Status:**
//! - Tint colour and part state flags: values are written and read back in the game, though their
//!   exact visual effect (which painted surface the tint colours, what each part flag shows) is not
//!   confirmed yet. Names of part flags and customisation items are unknown (they are hashes).
//! - Customisation items: install, remove, query, and enumerate allowed items on the vehicle's
//!   appearance component. Installing and removing are queued; the game applies them on the
//!   component's next update, and the installed list counts queued changes as done.
//! - Tyres: burst, fix, burst state query, and bulletproof tyres (`tyres_can_burst`).

use alloc::vec::Vec;

use viper_rt::command::{self as raw, Args};
use viper_rt::engine;
use viper_rt::layout::game as g;

use crate::{Error, Result, Vehicle};

/// One of a vehicle's part state flags.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VehiclePart {
    /// The part's hash (its name is not known).
    pub hash: u32,
    /// Whether its state flag is set.
    pub on: bool,
}

/// One customisation item allowed on a vehicle (paint, mod, or variation item).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VehicleCustomItem {
    /// The item's hash (its name is not known).
    pub hash: u32,
    /// The item's slot/type id from its definition.
    pub slot: u32,
    /// Whether this item is currently installed on the vehicle.
    pub installed: bool,
}

/// One customisation item currently fitted to a vehicle, with its slot name hash (`0` when the
/// item definition has no slot definition). Unlike [`VehicleCustomItem`], this covers **all**
/// fitted items regardless of whether the allowed list marks them `usable == 1` — including
/// liveries, paint items, body kits, and spec/police parts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InstalledItem {
    /// The slot's name hash (the same hash passed to [`Vehicle::item_in_slot`]), or `0` if unnamed.
    pub slot: u32,
    /// The fitted item's hash.
    pub hash: u32,
}

/// A wheel / tyre position on a vehicle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Wheel {
    FrontLeft,
    FrontRight,
    MidLeft,
    MidRight,
    RearLeft,
    RearRight,
}

impl Wheel {
    /// All standard wheel positions.
    pub const ALL: [Wheel; 6] = [
        Wheel::FrontLeft,
        Wheel::FrontRight,
        Wheel::MidLeft,
        Wheel::MidRight,
        Wheel::RearLeft,
        Wheel::RearRight,
    ];

    /// The script wheel index (0..=5).
    pub fn index(self) -> u32 {
        match self {
            Wheel::FrontLeft => 0,
            Wheel::FrontRight => 1,
            Wheel::MidLeft => 2,
            Wheel::MidRight => 3,
            Wheel::RearLeft => 4,
            Wheel::RearRight => 5,
        }
    }

    /// The wheel for a script wheel index (0..=5).
    pub fn from_index(i: u32) -> Option<Wheel> {
        match i {
            0 => Some(Wheel::FrontLeft),
            1 => Some(Wheel::FrontRight),
            2 => Some(Wheel::MidLeft),
            3 => Some(Wheel::MidRight),
            4 => Some(Wheel::RearLeft),
            5 => Some(Wheel::RearRight),
            _ => None,
        }
    }
}

impl Vehicle<'_> {
    /// Sets the vehicle's tint colour (red, green, blue). Visual effect unconfirmed.
    pub fn set_tint(&self, r: u8, g_: u8, b: u8) -> Result<()> {
        let mut a = Args::new();
        a.handle(self.entity().handle()?).u32(r as u32).u32(g_ as u32).u32(b as u32);
        // SAFETY: (Handle, i32, i32, i32).
        unsafe { raw::call(&g::SET_VEHICLE_TINT_RGB, &a, 0) };
        Ok(())
    }

    /// The vehicle's tint colour, as stored (rounded to 0..255). [`Error::NotFound`] while the
    /// vehicle has no drawable (not streamed in).
    pub fn tint(&self) -> Result<(u8, u8, u8)> {
        let v = self.live()?;
        // SAFETY: `live` checked the vehicle.
        let c = unsafe { engine::vehicle_tint(v) }.ok_or(Error::NotFound)?;
        let q = |x: f32| (x.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        Ok((q(c[0]), q(c[1]), q(c[2])))
    }

    /// The vehicle's body paint (red, green, blue, sRGB) from its appearance component.
    /// [`Error::NotFound`] when it has none.
    pub fn paint(&self) -> Result<(u8, u8, u8)> {
        let v = self.live()?;
        // SAFETY: `live` checked the vehicle.
        let c = unsafe { engine::vehicle_paint(v) }.ok_or(Error::NotFound)?;
        Ok((c[0], c[1], c[2]))
    }

    /// Sets the vehicle's body paint (red, green, blue, sRGB) on its appearance component.
    /// [`Error::NotFound`] when it has none.
    pub fn set_paint(&self, r: u8, g_: u8, b: u8) -> Result<()> {
        let v = self.live()?;
        // SAFETY: `live` checked the vehicle.
        if unsafe { engine::set_vehicle_paint(v, [r, g_, b, 0xFF]) } {
            Ok(())
        } else {
            Err(Error::NotFound)
        }
    }

    /// The vehicle's paint variation `(index, count)`: the colour scheme the game picked from the
    /// model's set when the car was made. [`Error::NotFound`] without one.
    pub fn paint_variation(&self) -> Result<(u8, u16)> {
        let v = self.live()?;
        // SAFETY: `live` checked the vehicle.
        unsafe { engine::vehicle_paint_variation(v) }.ok_or(Error::NotFound)
    }

    /// Picks the model's paint variation `index` through the game's own setter.
    pub fn set_paint_variation(&self, index: u8) -> Result<()> {
        let v = self.live()?;
        // SAFETY: `live` checked the vehicle.
        if unsafe { engine::set_vehicle_paint_variation(v, index) } {
            Ok(())
        } else {
            Err(Error::Refused("no such paint variation on this vehicle"))
        }
    }

    /// The appearance component's update flags (0x20 while an update is queued), for logging.
    pub fn appearance_flags(&self) -> Result<u8> {
        let v = self.live()?;
        // SAFETY: `live` checked the vehicle.
        unsafe { engine::vehicle_appearance_flags(v) }.ok_or(Error::NotFound)
    }

    /// The vehicle's part state flags (empty for vehicles without them, e.g. ones VIper spawned).
    pub fn parts(&self) -> Result<Vec<VehiclePart>> {
        let v = self.live()?;
        // SAFETY: `live` checked the vehicle.
        let hashes = unsafe { engine::vehicle_parts(v) };
        hashes.into_iter().map(|hash| Ok(VehiclePart { hash, on: self.part_state(hash)? })).collect()
    }

    /// Whether one part state flag is set (`false` for a part the vehicle doesn't have).
    pub fn part_state(&self, hash: u32) -> Result<bool> {
        let mut a = Args::new();
        a.handle(self.entity().handle()?).u32(hash);
        // SAFETY: (Handle, u32) -> bool.
        Ok(unsafe { raw::call(&g::GET_VEHICLE_PART_STATE, &a, 1) }.bool())
    }

    /// Usable customisation items allowed on this vehicle, with whether each is installed
    /// (empty if the vehicle has no appearance component).
    pub fn custom_items(&self) -> Result<Vec<VehicleCustomItem>> {
        let v = self.live()?;
        // SAFETY: `live` checked the vehicle.
        let allowed = unsafe { engine::vehicle_custom_items(v) };
        let installed = unsafe { engine::vehicle_installed_custom_items(v) };
        Ok(allowed
            .into_iter()
            .map(|(hash, slot)| VehicleCustomItem {
                hash,
                slot,
                installed: installed.contains(&hash),
            })
            .collect())
    }

    /// Every customisation item currently fitted to this vehicle (applied + queued adds, minus
    /// queued removes), with its slot name hash (`0` when unnamed). Includes liveries, paint items,
    /// body kits, and spec/police parts even when excluded from [`Self::custom_items`].
    pub fn installed_items(&self) -> Result<Vec<InstalledItem>> {
        let v = self.live()?;
        // SAFETY: `live` checked the vehicle.
        Ok(unsafe { engine::vehicle_installed_items_with_slots(v) }
            .into_iter()
            .map(|(slot, hash)| InstalledItem { slot, hash })
            .collect())
    }

    /// Whether the vehicle currently has the customisation item `hash` installed.
    pub fn has_custom_item(&self, hash: u32) -> Result<bool> {
        let v = self.live()?;
        // SAFETY: `live` checked the vehicle.
        Ok(unsafe { engine::vehicle_installed_custom_items(v) }.contains(&hash))
    }

    /// Fits an allowed customisation item by hash, as the mod shop does. Returns [`Error::NotFound`]
    /// if the vehicle has no appearance component. Items not in [`Self::custom_items`] are ignored by
    /// the game. The game applies the fit on the component's next update.
    pub fn add_custom_item(&self, hash: u32) -> Result<()> {
        let v = self.live()?;
        // SAFETY: `live` checked the vehicle. The game handler dereferences the appearance
        // component without a null check, so guard it here.
        if !unsafe { engine::has_vehicle_appearance(v) } {
            return Err(Error::NotFound);
        }
        let mut a = Args::new();
        a.handle(self.entity().handle()?).u32(hash).bool(false);
        // SAFETY: (Handle, u32, bool), four slots.
        unsafe { raw::call(&g::ADD_VEHICLE_CUSTOM_ITEM, &a, 0) };
        Ok(())
    }

    /// Removes a customisation item by hash. Returns [`Error::NotFound`] if the vehicle has no
    /// appearance component.
    pub fn remove_custom_item(&self, hash: u32) -> Result<()> {
        let v = self.live()?;
        // SAFETY: `live` checked the vehicle.
        if !unsafe { engine::has_vehicle_appearance(v) } {
            return Err(Error::NotFound);
        }
        let mut a = Args::new();
        a.handle(self.entity().handle()?).u32(hash);
        // SAFETY: (Handle, u32).
        unsafe { raw::call(&g::REMOVE_VEHICLE_CUSTOM_ITEM, &a, 0) };
        Ok(())
    }

    /// Every item (allowed or fitted) in the slot named `slot_name_hash`.
    pub fn items_in_named_slot(&self, slot_name_hash: u32) -> Result<Vec<u32>> {
        let v = self.live()?;
        // SAFETY: `live` checked the vehicle.
        Ok(unsafe { engine::vehicle_items_in_named_slot(v, slot_name_hash) })
    }

    /// The item fitted in the slot named `slot_name_hash` (e.g. `joaat("tracker")`), if any. The game
    /// returns the slot hash itself when it cannot answer (Kerosene's VISE research): that is `None`.
    pub fn item_in_slot(&self, slot_name_hash: u32) -> Result<Option<u32>> {
        self.live()?;
        let mut a = Args::new();
        a.handle(self.entity().handle()?).u32(slot_name_hash);
        // SAFETY: (Handle, u32) -> int.
        let h = unsafe { raw::call(&g::GET_VEHICLE_ITEM_IN_SLOT, &a, 1) }.u32();
        Ok((h != 0 && h != slot_name_hash).then_some(h))
    }

    /// Whether the tyre at `wheel` is burst (`on_rim = true` checks if it is completely on the
    /// rim). Returns `false` if the vehicle has no such wheel (e.g. a boat).
    pub fn is_tyre_burst(&self, wheel: Wheel, on_rim: bool) -> Result<bool> {
        let mut a = Args::new();
        a.handle(self.entity().handle()?).u32(wheel.index()).bool(on_rim);
        // SAFETY: (Handle, u32, bool) -> bool.
        Ok(unsafe { raw::call(&g::IS_VEHICLE_TYRE_BURST, &a, 1) }.bool())
    }

    /// Bursts the tyre at `wheel`. `damage` is typically `1000.0` for a full burst; `on_rim = true`
    /// strips it down to the rim. The game applies the damage update on the next tick.
    pub fn burst_tyre(&self, wheel: Wheel, on_rim: bool, damage: f32) -> Result<()> {
        let mut a = Args::new();
        a.handle(self.entity().handle()?).u32(wheel.index()).bool(on_rim).f32(damage);
        // SAFETY: (Handle, u32, bool, f32).
        unsafe { raw::call(&g::SET_VEHICLE_TYRE_BURST, &a, 0) };
        Ok(())
    }

    /// Repairs a burst tyre at `wheel`. The game applies the repair on the next tick.
    pub fn fix_tyre(&self, wheel: Wheel) -> Result<()> {
        let mut a = Args::new();
        a.handle(self.entity().handle()?).u32(wheel.index());
        // SAFETY: (Handle, u32).
        unsafe { raw::call(&g::SET_VEHICLE_TYRE_FIXED, &a, 0) };
        Ok(())
    }

    /// Whether the vehicle's tyres can burst (`false` for bulletproof tyres or vehicles without
    /// wheels).
    pub fn tyres_can_burst(&self) -> Result<bool> {
        let mut a = Args::new();
        a.handle(self.entity().handle()?);
        // SAFETY: (Handle) -> bool.
        Ok(unsafe { raw::call(&g::GET_VEHICLE_TYRES_CAN_BURST, &a, 1) }.bool())
    }

    /// Sets whether the vehicle's tyres can burst (`false` enables bulletproof tyres).
    pub fn set_tyres_can_burst(&self, can_burst: bool) -> Result<()> {
        let mut a = Args::new();
        a.handle(self.entity().handle()?).bool(can_burst);
        // SAFETY: (Handle, bool).
        unsafe { raw::call(&g::SET_VEHICLE_TYRES_CAN_BURST, &a, 0) };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::Wheel;

    #[test]
    fn wheel_indices() {
        for (i, &w) in Wheel::ALL.iter().enumerate() {
            assert_eq!(w.index(), i as u32);
            assert_eq!(Wheel::from_index(i as u32), Some(w));
        }
        assert_eq!(Wheel::from_index(6), None);
    }
}
