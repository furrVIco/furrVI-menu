//! Time speed and real-world sync. Neither has a game command this build is known to honour, so one
//! task drives the clock: at a speed other than 1x it adds (or takes back) a multiple of how far the
//! game's own clock moved since the last call, which needs no guess at the game's rate; with sync on
//! it holds the clock stopped and sets it to the PC's time each second.

use alloc::rc::Rc;
use core::cell::RefCell;

use viper::{Flow, Game, TaskId};

use crate::logic::{seconds_between, speed_step, NORMAL_SPEED, TIME_SPEEDS};

pub struct ClockState {
    pub speed: usize,
    pub sync: bool,
    /// The freeze the player asked for (sync stops the clock on its own while on).
    pub frozen: bool,
    task: Option<TaskId>,
    last: Option<u32>,
    carry: f32,
}

impl Default for ClockState {
    fn default() -> Self {
        Self { speed: NORMAL_SPEED, sync: false, frozen: false, task: None, last: None, carry: 0.0 }
    }
}

pub type Shared = Rc<RefCell<ClockState>>;

/// Starts or stops the driving task to match the state, and puts the freeze back when sync ends.
pub fn update(g: &Game<'_>, st: &Shared) {
    let (needed, sync, frozen) = {
        let s = st.borrow();
        (s.sync || s.speed != NORMAL_SPEED, s.sync, s.frozen)
    };
    {
        let mut s = st.borrow_mut();
        s.last = None;
        s.carry = 0.0;
    }
    g.freeze_clock(sync || frozen);
    if !needed {
        if let Some(t) = st.borrow_mut().task.take() {
            g.cancel(t);
        }
        return;
    }
    if st.borrow().task.is_some() {
        return;
    }
    let st2 = st.clone();
    let task = g.every(1, move |g| {
        let mut s = st2.borrow_mut();
        if s.sync {
            if let Some((h, m, sec)) = g.local_time() {
                let want = (h * 3600 + m * 60 + sec) % 86_400;
                if g.clock_seconds() != want {
                    g.set_clock_seconds(want);
                }
            }
            return Ok(Flow::Continue);
        }
        if s.frozen || s.speed == NORMAL_SPEED {
            s.last = None;
            return Ok(Flow::Continue);
        }
        let now = g.clock_seconds();
        let Some(prev) = s.last.replace(now) else { return Ok(Flow::Continue) };
        let speed = TIME_SPEEDS[s.speed].1;
        let add = speed_step(seconds_between(prev, now), speed, &mut s.carry);
        if add != 0 {
            let next = (now as i64 + add as i64).rem_euclid(86_400) as u32;
            g.set_clock_seconds(next);
            s.last = Some(next);
        }
        Ok(Flow::Continue)
    });
    st.borrow_mut().task = Some(task);
}
