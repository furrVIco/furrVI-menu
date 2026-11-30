//! Waypoint: an example VIper mod, and the first mod in the VIper mod store.
//!
//! | Action          | Default | What it does                                                    |
//! |-----------------|---------|-----------------------------------------------------------------|
//! | `save_waypoint` | F10     | Remembers where the player stands and which way they face.      |
//! | `go_waypoint`   | F11     | Takes the player back there (and logs where that is).           |
//!
//! It shows two things a mod in the store does: it lives in its own DLL in the game's `mods`
//! folder, next to any other mod, and its actions share state through an `Rc`.
//!
//! Install it with `viper store install waypoint`, or build it (`./build.sh mods/examples/waypoint`)
//! and copy `viper_waypoint.dll` into the `mods` folder. Rebind the keys in `mods/viper_waypoint.toml`:
//!
//! ```toml
//! [keys]
//! save_waypoint = "Ctrl+F10"
//! go_waypoint = "Ctrl+F11"
//! ```

#![no_std]

extern crate alloc;

use alloc::rc::Rc;
use core::cell::Cell;

use viper::{Error, Key, Mod, Vec3};

viper::register!(register);

fn register(m: &mut Mod) {
    let saved: Rc<Cell<Option<(Vec3, f32)>>> = Rc::new(Cell::new(None));

    let slot = saved.clone();
    m.action("save_waypoint", Key::F10, move |g| {
        let me = g.player()?;
        let (p, h) = (me.position()?, me.heading()?);
        slot.set(Some((p, h)));
        viper::log!("waypoint saved at ({:.1}, {:.1}, {:.1})", p.x, p.y, p.z);
        Ok(())
    });

    m.action("go_waypoint", Key::F11, move |g| {
        let (p, h) = saved.get().ok_or(Error::InvalidArgument("no waypoint saved yet (press F10 first)"))?;
        let me = g.player()?;
        me.teleport(p)?;
        me.set_heading(h)?;
        viper::log!("back at the waypoint ({:.1}, {:.1}, {:.1})", p.x, p.y, p.z);
        Ok(())
    });
}
