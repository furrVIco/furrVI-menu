//! Changing the player's ped: control another ped, or play as any ped model.
//!
//! The game moves the player (camera, controls, wanted level) from one ped to another with its own
//! player-switch command. [`Game::set_player_model`] uses it with a new ped of the chosen model;
//! the player's own ped is kept aside, and [`Game::restore_player_model`] switches back to it.
//!
//! ```ignore
//! g.set_player_model(Model::from_hash(0x9546_0BFD_B390_7738))?; // waits for the model to load
//! // ...
//! g.restore_player_model()?;
//! ```

use viper_rt::command::{self as raw, Args};
use viper_rt::engine::{self, Pool};
use viper_rt::layout::game as g;
use viper_rt::math;

use crate::{DeathState, Error, Game, Model, Ped, Result};

/// The local player's index for player commands.
const LOCAL_PLAYER: u8 = 0;
/// How far to the side the new ped appears before the two swap places.
const SIDE: f32 = 1.5;

/// Peds involved in a model change, as `(ptr, slot)`.
#[derive(Default)]
pub(crate) struct Swap {
    /// The player's own ped, kept while they play as another model.
    original: Option<(usize, u32)>,
    /// The ped VIper made for the current model.
    current: Option<(usize, u32)>,
}

fn live(p: Option<(usize, u32)>) -> Option<(usize, u32)> {
    p.filter(|&(ptr, slot)| Pool::Peds.slot_of(ptr) == Some(slot))
}

impl Game<'_> {
    /// The ped at a game address ([`Entity::address`](crate::Entity::address)), if it is still a
    /// live ped: a way to find a ped again later.
    pub fn ped_at(&self, address: usize) -> Option<Ped<'_>> {
        Ped::from_ptr(address)
    }

    /// The vehicle at a game address ([`Entity::address`](crate::Entity::address), or a script
    /// hook's entity pointer), if it is still a live vehicle.
    pub fn vehicle_at(&self, address: usize) -> Option<crate::Vehicle<'_>> {
        crate::Vehicle::from_ptr(address)
    }

    fn check_model_switch_safe(&self) -> Result<()> {
        let me = self.player()?;
        if me.vehicle()?.is_some() { return Err(Error::Refused("get out of the vehicle first")); }
        if me.death_state()? != DeathState::Alive || me.health()? <= 0 {
            return Err(Error::Refused("the player must be alive and standing"));
        }
        if self.cutscene_active() {
            return Err(Error::Refused("a cutscene is active"));
        }
        let a = Args::new();
        if unsafe { raw::call(&g::IS_PLAYER_SWITCH_IN_PROGRESS, &a, 1) }.bool() {
            return Err(Error::Refused("a player transition is already in progress"));
        }
        Ok(())
    }
    /// Makes `ped` the player's ped: the camera, controls and wanted level move to it, and the old
    /// player ped stays where it is as an ordinary ped. [`Error::Refused`] if the game declined.
    pub fn switch_player_to(&self, ped: &Ped<'_>) -> Result<()> {
        let h = ped.handle()?;
        let mut a = Args::new();
        a.u32(LOCAL_PLAYER as u32).handle(h).bool(false).bool(false).bool(false);
        // SAFETY: (u8 player, Handle ped, bool, bool, bool) -> bool.
        let ok = unsafe { raw::call(&g::CHANGE_PLAYER_PED, &a, 1) }.bool();
        if !ok || engine::local_ped() != ped.ptr {
            return Err(Error::Refused("the player switch"));
        }
        Ok(())
    }

    /// Plays as a ped of `model`: a new ped of it takes the player's place (position and heading),
    /// and the player's own ped is kept aside until [`Game::restore_player_model`]. Changing again
    /// replaces the previous model's ped. On foot only.
    ///
    /// If the model isn't in memory VIper requests it and returns [`Error::ModelStreaming`];
    /// returned from an action, that makes VIper retry the action until the model is in.
    pub fn set_player_model(&self, model: Model) -> Result<()> {
        self.check_model_switch_safe()?;
        let me = self.player()?;
        if me.vehicle()?.is_some() {
            return Err(Error::Refused("get out of the vehicle first"));
        }
        {
            let s = self.state().borrow();
            if s.player_swap.original.is_some() &&
                (live(s.player_swap.original).is_none() || live(s.player_swap.current) != Some((me.ptr, me.slot))) {
                return Err(Error::Refused("the original character or current model is no longer available"));
            }
        }
        let (pos, heading) = (me.position()?, me.heading()?);
        let side = pos + math::forward(heading + core::f32::consts::FRAC_PI_2) * SIDE;
        let new = self.spawn_ped(model, side, heading)?;
        let old = (me.ptr, me.slot);
        if engine::local_ped() != old.0 || self.check_model_switch_safe().is_err() {
            let _ = new.delete();
            return Err(Error::Refused("player changed while the model loaded"));
        }
        match new.model() {
            Ok(actual) if actual == model => {}
            _ => {
                let _ = new.delete();
                return Err(Error::Refused("created ped has the wrong model"));
            }
        }
        if let Err(e) = self.switch_player_to(&new) {
            if engine::local_ped() != new.ptr {
                let _ = new.delete();
            } else {
                // The return and pointer disagree. Keep the old ped restorable;
                // never delete a ped that may have become the active player.
                let mut s = self.state().borrow_mut();
                if s.player_swap.original.is_none() { s.player_swap.original = Some(old); }
                s.player_swap.current = Some((new.ptr, new.slot));
            }
            return Err(e);
        }
        // Swap places, so the player stays where they were.
        let placement = new.teleport(pos).and_then(|_| new.set_heading(heading));
        let mut s = self.state().borrow_mut();
        let sw = &mut s.player_swap;
        if live(sw.current) == Some(old) {
            // The previous model's ped: no longer needed.
            drop(s);
            if let Some(p) = Ped::from_ptr(old.0) {
                let _ = p.delete();
            }
            s = self.state().borrow_mut();
        } else {
            s.player_swap.original = Some(old);
            if let Some(p) = Ped::from_ptr(old.0) {
                // Kept aside out of sight, so the switch doesn't look like the player still stands
                // there; restore makes it visible again.
                let _ = p.teleport(side);
                let _ = p.set_alpha(0);
            }
        }
        s.player_swap.current = Some((new.ptr, new.slot));
        placement?;
        let at = new.position().unwrap_or(pos);
        crate::log!(
            "player model: now {model} at ({:.1}, {:.1}, {:.1}), player ped {:#x}, original kept hidden",
            at.x,
            at.y,
            at.z,
            engine::local_ped()
        );
        Ok(())
    }

    /// Switches back to the player's own ped after [`Game::set_player_model`], where the player is
    /// now, and removes the model's ped. [`Error::NotFound`] if there is nothing to restore (no
    /// model change, or the player's own ped is gone).
    pub fn restore_player_model(&self) -> Result<()> {
        self.check_model_switch_safe()?;
        let (original, current) = {
            let s = self.state().borrow();
            (live(s.player_swap.original), live(s.player_swap.current))
        };
        let orig = original.and_then(|o| Ped::from_ptr(o.0)).ok_or(Error::NotFound)?;
        let original_model = orig.model()?;
        let me = self.player()?;
        if current != Some((me.ptr, me.slot)) {
            return Err(Error::Refused("the current character changed outside the trainer"));
        }
        if me.vehicle()?.is_some() {
            return Err(Error::Refused("get out of the vehicle first"));
        }
        let (pos, heading) = (me.position()?, me.heading()?);
        let _ = orig.reset_alpha();
        self.switch_player_to(&orig)?;
        let placement = orig.teleport(pos).and_then(|_| orig.set_heading(heading));
        if let Some(p) = current.and_then(|c| Ped::from_ptr(c.0)) {
            let _ = p.delete();
        }
        self.state().borrow_mut().player_swap = Swap::default();
        placement?;
        if self.player()?.model()? != original_model {
            return Err(Error::Refused("restored player has the wrong model"));
        }
        crate::log!("player model: back to the player's own ped");
        Ok(())
    }

    /// Whether the player is playing as another model (see [`Game::set_player_model`]).
    pub fn player_model_changed(&self) -> bool {
        live(self.state().borrow().player_swap.original).is_some()
    }
}
