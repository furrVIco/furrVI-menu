//! Set Money: the player's money is the `currency_cash` inventory item (its count is dollars), held
//! in the wallet and bank boxes. Changes go through the inventory's own add/remove transactions,
//! the way picking up cash does, then the count is read back. `SET_PED_MONEY` is not used: it is
//! the cash a ped drops as loot.

use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use core::cell::RefCell;

use viper::items::MAX_COUNT;
use viper::{Error, Flow, Game, Item, Result};

use crate::logic::{dollars, joaat};

/// `currency_cash`.
pub const CASH: Item = Item::from_hash(joaat("currency_cash"));
/// How long the inventory gets to apply the last transaction before the readback.
const SETTLE_MS: u64 = 1_500;

#[derive(Default)]
pub struct MoneyState {
    pub busy: bool,
    pub status: String,
    /// The amount before the last change, for "Undo".
    pub undo_to: Option<u32>,
    /// Bumped on every status change, so the menu knows to redraw.
    pub version: u32,
}

pub type Shared = Rc<RefCell<MoneyState>>;

fn set_status(st: &Shared, busy: bool, text: String) {
    viper::log!("money: {text}");
    let mut s = st.borrow_mut();
    s.busy = busy;
    s.status = text;
    s.version = s.version.wrapping_add(1);
}

/// The money the player's character holds (every `currency_cash` in their inventory).
pub fn read(g: &Game<'_>) -> Result<u32> {
    g.player()?.item_count(CASH)
}

/// Changes the player's money to `target`, a transaction of at most [`MAX_COUNT`] per tick, and
/// reports what the game kept.
pub fn set(g: &Game<'_>, st: &Shared, target: u32) -> Result<()> {
    if st.borrow().busy {
        let mut s = st.borrow_mut();
        s.status = String::from("Still finishing the last change; try again");
        s.version = s.version.wrapping_add(1);
        return Err(Error::Busy);
    }
    if g.item_info(CASH).is_none() {
        set_status(st, false, String::from("This game build has no currency item"));
        return Err(Error::NotFound);
    }
    let before = match read(g) {
        Ok(n) => n,
        Err(e) => {
            set_status(st, false, format!("Can't read your money: {e}"));
            return Err(e);
        }
    };
    if target == before {
        set_status(st, false, format!("Already {}", dollars(before)));
        return Ok(());
    }
    st.borrow_mut().undo_to = Some(before);
    let up = target > before;
    let mut left = if up { target - before } else { before - target };
    set_status(st, true, format!("Changing {} to {}...", dollars(before), dollars(target)));
    let st = st.clone();
    let mut settle_at: Option<u64> = None;
    g.every(100, move |g| {
        let me = match g.player() {
            Ok(p) => p,
            Err(e) => {
                set_status(&st, false, format!("Stopped: {e}"));
                return Ok(Flow::Stop);
            }
        };
        if left > 0 {
            let n = left.min(MAX_COUNT);
            let done = if up {
                me.give_item(CASH, n)
            } else {
                match me.remove_item(CASH, n) {
                    Ok(0) => Err(Error::Refused("no money left to take")),
                    Ok(_) => Ok(()),
                    Err(e) => Err(e),
                }
            };
            if let Err(e) = done {
                let now = read(g).map(dollars).unwrap_or_else(|_| String::from("?"));
                let why = match e {
                    Error::Refused(_) if up => String::from("no room for more cash"),
                    e => format!("{e}"),
                };
                set_status(&st, false, format!("The game refused ({why}); money now {now}"));
                return Ok(Flow::Stop);
            }
            left -= n;
            if left == 0 {
                settle_at = Some(g.now_ms() + SETTLE_MS);
            }
            return Ok(Flow::Continue);
        }
        if settle_at.is_some_and(|t| g.now_ms() < t) {
            return Ok(Flow::Continue);
        }
        let text = match read(g) {
            Ok(now) if now == target => format!("OK: money now {} (was {})", dollars(now), dollars(before)),
            Ok(now) if now == before => format!("No change: still {}; the game didn't apply it", dollars(now)),
            Ok(now) => format!("Money now {}, asked {} (the game capped it)", dollars(now), dollars(target)),
            Err(e) => format!("Changed, but can't read it back: {e}"),
        };
        set_status(&st, false, text);
        Ok(Flow::Stop)
    });
    Ok(())
}
