//! Vehicle paint as the game fits it: paint items from the mod item catalogue, not a colour field.
//!
//! GTA VI has no colour setter. A paint is a customisation item in a paint slot; the game's mod shop
//! takes the item in the slot off and fits the new one. The catalogue holds thousands of paints, each
//! with an RGB colour (the game's own native) and a slot. This module reads the catalogue once and
//! picks the nearest paint to a requested colour.

use alloc::vec::Vec;

use viper_rt::command::Args;
use viper_rt::layout::game as g;

use crate::Game;

pub use viper_rt::layout::game::{PAINT_SLOT_PRIMARY, PAINT_SLOT_SECONDARY, PAINT_SLOT_SECONDARY_ALT, PAINT_SLOT_THIRD, PAINT_SLOTS};

/// One purchasable paint: its item hash, its paint slot name hash, and the colour the game shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaintItem {
    pub item: u32,
    pub slot: u32,
    pub rgb: [u8; 3],
}

impl Game<'_> {
    /// Every paint in the game's catalogue, read once (about a second the first time) and cached for
    /// the session. Empty when the catalogue or the paint natives are not available.
    pub fn paint_items(&self) -> Vec<PaintItem> {
        if let Some(items) = self.state().borrow().paint_items.as_ref() {
            return items.clone();
        }
        let items = self.read_paint_items();
        // Don't cache an empty read: the catalogue may not have been ready yet, and the next use retries.
        if !items.is_empty() {
            self.state().borrow_mut().paint_items = Some(items.clone());
        }
        items
    }

    /// The paint in `slot` closest to `rgb` (sRGB), or `None` when the catalogue is empty.
    pub fn nearest_paint(&self, slot: u32, rgb: [u8; 3]) -> Option<PaintItem> {
        let items = self.paint_items();
        items
            .into_iter()
            .filter(|p| p.slot == slot)
            .min_by_key(|p| {
                let d = |a: u8, b: u8| {
                    let x = i32::from(a) - i32::from(b);
                    x * x
                };
                d(p.rgb[0], rgb[0]) + d(p.rgb[1], rgb[1]) + d(p.rgb[2], rgb[2])
            })
    }

    /// The colour of one paint item, through the game's own native.
    pub fn paint_colour(&self, item: u32) -> Option<[u8; 3]> {
        // Each output sits at the start of its own 16-byte cell: the game's own callers hand the
        // native `alignas(16) int32_t r, g, b`, in case the handler stores with aligned vector moves.
        let (r, green, b) = (I32Cell(0), I32Cell(0), I32Cell(0));
        let mut a = Args::new();
        a.u32(item).ptr(&r.0).ptr(&green.0).ptr(&b.0);
        // SAFETY: (u32, i32*, i32*, i32*) -> bool, the shape of the paint colour native.
        let out = unsafe { self.call_by_hash(g::GET_PURCHASABLE_PAINT_RGB, &a, 1) }?;
        (out.u32() & 0xFF != 0).then(|| [clamp(r.0), clamp(green.0), clamp(b.0)])
    }

    /// The paint slot name hash of a paint item, through the game's own native.
    pub fn mod_item_slot(&self, item: u32) -> Option<u32> {
        let mut a = Args::new();
        a.u32(item);
        // SAFETY: (u32) -> u32, the shape of the item-to-slot native.
        let out = unsafe { self.call_by_hash(g::GET_MOD_ITEM_SLOT, &a, 1) }?;
        Some(out.u32())
    }

    fn read_paint_items(&self) -> Vec<PaintItem> {
        // SAFETY: inside the hook, in a patched, verified game.
        let candidates = unsafe { viper_rt::engine::paint_item_candidates() };
        let total = candidates.len();
        let rgb_handler = self.command_handler(g::GET_PURCHASABLE_PAINT_RGB);
        let slot_handler = self.command_handler(g::GET_MOD_ITEM_SLOT);
        crate::log!(
            "paint: catalogue: {total} candidate items; colour native handler {rgb_handler:?}, slot native handler {slot_handler:?}"
        );
        if rgb_handler.is_none() || slot_handler.is_none() {
            crate::log!("paint: catalogue: the game has no handler for a paint native: no paints");
            return Vec::new();
        }
        let mut out = Vec::new();
        let (mut uncoloured, mut other_slot) = (0usize, 0usize);
        for (i, &(item, meta_slot)) in candidates.iter().enumerate() {
            // A progress line every so often, not one per item: a synchronous log write per call
            // cost ~2.5 ms each, which over the whole catalogue held the game's tick for 22 s.
            if i % 500 == 0 {
                crate::log!("paint: catalogue: {i} of {total} read");
            }
            let Some(rgb) = self.paint_colour(item) else {
                uncoloured += 1;
                continue;
            };
            // The item's own definition gave the slot for paints in a paint slot; only the rest
            // need the game's slot native (which scans the catalogue each call).
            let slot = if meta_slot != 0 {
                meta_slot
            } else {
                match self.mod_item_slot(item) {
                    Some(s) => s,
                    None => {
                        uncoloured += 1;
                        continue;
                    }
                }
            };
            if !g::PAINT_SLOTS.contains(&slot) {
                other_slot += 1;
                continue;
            }
            out.push(PaintItem { item, slot, rgb });
        }
        crate::log!(
            "paint: catalogue: {total} candidates, {} paints with a colour ({uncoloured} without, {other_slot} in another slot)",
            out.len()
        );
        out
    }
}

/// One `i32` in a 16-byte, 16-aligned cell (see [`Game::paint_colour`]).
#[repr(C, align(16))]
struct I32Cell(i32);

fn clamp(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}
