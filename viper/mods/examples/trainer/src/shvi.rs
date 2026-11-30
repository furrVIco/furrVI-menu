//! Requests to SHVI's trainer through its command file (`shvi\trainer_cmd.txt`). SHVI reads and deletes
//! the file every half second, and a new request can't be written while one is pending, so lines are
//! queued here and sent together as soon as the file is free.
//!
//! Lines are SHVI trainer commands: `<feature> [on|off|number]`, or `call NATIVE args` where an
//! argument is `veh` / `ped` (the player's vehicle or ped), `i:N`, `f:X` or `b:0|1`.

use alloc::vec::Vec;
use core::cell::RefCell;

use viper::{Flow, Game};

struct Outbox {
    lines: RefCell<Vec<u8>>,
    flushing: RefCell<bool>,
}

// SAFETY: the game calls the mod from one thread at a time (VIper's hook); nothing here is shared
// across threads.
unsafe impl Sync for Outbox {}

static OUT: Outbox = Outbox { lines: RefCell::new(Vec::new()), flushing: RefCell::new(false) };

/// Hands what's queued to SHVI; true when nothing is left.
fn flush() -> bool {
    let data = core::mem::take(&mut *OUT.lines.borrow_mut());
    if data.is_empty() {
        return true;
    }
    if crate::request_shvi_cmd(&data) {
        return OUT.lines.borrow().is_empty();
    }
    // Busy: put it back in front of anything queued meanwhile.
    let mut q = OUT.lines.borrow_mut();
    let later = core::mem::replace(&mut *q, data);
    q.extend_from_slice(&later);
    false
}

/// Queues `lines` (each ending in `\r\n`) for SHVI and sends them as soon as it can.
pub fn send(g: &Game<'_>, lines: &[u8]) {
    OUT.lines.borrow_mut().extend_from_slice(lines);
    if *OUT.flushing.borrow() || flush() {
        return;
    }
    *OUT.flushing.borrow_mut() = true;
    let mut tries = 0u32;
    g.every(150, move |_| {
        tries += 1;
        if flush() || tries > 400 {
            if tries > 400 {
                viper::log!("shvi: gave up on {} queued bytes (SHVI not reading its command file)", OUT.lines.borrow().len());
                OUT.lines.borrow_mut().clear();
            }
            *OUT.flushing.borrow_mut() = false;
            return Ok(Flow::Stop);
        }
        Ok(Flow::Continue)
    });
}

/// Queues one line (the `\r\n` is added).
pub fn line(g: &Game<'_>, text: &str) {
    let mut v = Vec::with_capacity(text.len() + 2);
    v.extend_from_slice(text.as_bytes());
    v.extend_from_slice(b"\r\n");
    send(g, &v);
}
