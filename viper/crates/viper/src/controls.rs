//! The game's control actions: what the player's controller (or keyboard and mouse) is doing,
//! in the game's own terms (jump, attack, aim, move...), whatever the bindings are.
//!
//! A [`Control`] is the hash of the action's name, e.g. `control!("INPUT_JUMP")`. Reads reflect
//! the game's last input update; "just pressed" and "just released" compare it with the update
//! before, so a hook call can miss a short tap between two of VIper's calls: prefer [`pressed`]
//! polled from an `every` timer, or VIper's own key bindings, for reliable presses.
//!
//! ```ignore
//! use viper::controls::{self, Control};
//! const JUMP: Control = viper::control!("INPUT_JUMP");
//! if controls::pressed(g, JUMP) { viper::log!("jump held, stick x {}", controls::value(g, controls::MOVE_LR)); }
//! ```

use viper_rt::command::{self as raw, Args};
use viper_rt::layout::game as cmd;
use viper_rt::layout::Command;

use crate::Game;

/// A control action, by the hash of its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Control(u32);

impl Control {
    /// The control action with this name (case-insensitive), e.g. `"INPUT_JUMP"`.
    pub const fn named(name: &str) -> Control {
        Control(viper_rt::hash::joaat(name))
    }
    pub const fn from_hash(hash: u32) -> Control {
        Control(hash)
    }
    pub const fn hash(self) -> u32 {
        self.0
    }
}

/// A [`Control`] by name, hashed at compile time: `control!("INPUT_JUMP")`.
#[macro_export]
macro_rules! control {
    ($name:literal) => {{
        const C: $crate::controls::Control = $crate::controls::Control::named($name);
        C
    }};
}

/// Common control actions (all in the game's tables).
pub const JUMP: Control = Control::named("INPUT_JUMP");
pub const SPRINT: Control = Control::named("INPUT_SPRINT");
pub const ATTACK: Control = Control::named("INPUT_ATTACK");
pub const AIM: Control = Control::named("INPUT_AIM");
pub const RELOAD: Control = Control::named("INPUT_RELOAD");
pub const DUCK: Control = Control::named("INPUT_DUCK");
pub const COVER: Control = Control::named("INPUT_COVER");
pub const ENTER: Control = Control::named("INPUT_ENTER");
pub const CONTEXT: Control = Control::named("INPUT_CONTEXT");
pub const PHONE: Control = Control::named("INPUT_PHONE");
/// Movement stick, left/right (-1.0 left to 1.0 right).
pub const MOVE_LR: Control = Control::named("INPUT_MOVE_LR");
/// Movement stick, up/down (-1.0 up/forward, 1.0 down/back).
pub const MOVE_UD: Control = Control::named("INPUT_MOVE_UD");
/// Camera stick, left/right.
pub const LOOK_LR: Control = Control::named("INPUT_LOOK_LR");
/// Camera stick, up/down.
pub const LOOK_UD: Control = Control::named("INPUT_LOOK_UD");
pub const VEH_ACCELERATE: Control = Control::named("INPUT_VEH_ACCELERATE");
pub const VEH_BRAKE: Control = Control::named("INPUT_VEH_BRAKE");
pub const VEH_HANDBRAKE: Control = Control::named("INPUT_VEH_HANDBRAKE");
pub const VEH_MOVE_LR: Control = Control::named("INPUT_VEH_MOVE_LR");
pub const VEH_MOVE_UD: Control = Control::named("INPUT_VEH_MOVE_UD");
pub const FRONTEND_ACCEPT: Control = Control::named("INPUT_FRONTEND_ACCEPT");
pub const FRONTEND_CANCEL: Control = Control::named("INPUT_FRONTEND_CANCEL");
pub const FRONTEND_UP: Control = Control::named("INPUT_FRONTEND_UP");
pub const FRONTEND_DOWN: Control = Control::named("INPUT_FRONTEND_DOWN");
pub const FRONTEND_RDOWN: Control = Control::named("INPUT_FRONTEND_RDOWN");
pub const FRONTEND_RRIGHT: Control = Control::named("INPUT_FRONTEND_RRIGHT");
pub const FRONTEND_PAUSE: Control = Control::named("INPUT_FRONTEND_PAUSE");
pub const MELEE_ATTACK: Control = Control::named("INPUT_MELEE_ATTACK");
pub const VEH_ATTACK: Control = Control::named("INPUT_VEH_ATTACK");
pub const VEH_AIM: Control = Control::named("INPUT_VEH_AIM");

/// The player's controls (pad group 0).
const PAD: i32 = 0;
/// Frontend / pause-menu pad group — D-pad and face buttons for menu chrome.
pub const PAD_FRONTEND: i32 = 2;

fn query(c: &Command, control: Control) -> raw::Results {
    query_pad(c, PAD, control)
}

fn query_pad(c: &Command, pad: i32, control: Control) -> raw::Results {
    let mut a = Args::new();
    a.i32(pad).u32(control.0);
    // SAFETY: every control query takes (i32 pad, u32 control) and writes one slot.
    unsafe { raw::call(c, &a, 1) }
}

/// Whether the control is held.
pub fn pressed(_: &Game<'_>, control: Control) -> bool {
    query(&cmd::IS_CONTROL_PRESSED, control).bool()
}

/// Whether the control is held on a specific pad group (0 = player, 2 = frontend).
pub fn pressed_pad(_: &Game<'_>, pad: i32, control: Control) -> bool {
    query_pad(&cmd::IS_CONTROL_PRESSED, pad, control).bool()
}

/// Whether the control is up.
pub fn released(_: &Game<'_>, control: Control) -> bool {
    query(&cmd::IS_CONTROL_RELEASED, control).bool()
}

/// Whether the control went down in the game's last input update.
pub fn just_pressed(_: &Game<'_>, control: Control) -> bool {
    query(&cmd::IS_CONTROL_JUST_PRESSED, control).bool()
}

/// Whether the control went up in the game's last input update.
pub fn just_released(_: &Game<'_>, control: Control) -> bool {
    query(&cmd::IS_CONTROL_JUST_RELEASED, control).bool()
}

/// The control's value: -1.0 to 1.0 for sticks, 0.0 to 1.0 for buttons and triggers.
pub fn value(_: &Game<'_>, control: Control) -> f32 {
    query(&cmd::GET_CONTROL_NORMAL, control).f32()
}

/// The control's raw value, not clamped (mouse movement can exceed 1.0).
pub fn raw_value(_: &Game<'_>, control: Control) -> f32 {
    query(&cmd::GET_CONTROL_UNBOUND_NORMAL, control).f32()
}

/// Disables the control action for the game's current input update: it reads as up and does
/// nothing. The game clears the disable at its next update (measured: within 150 ms), which is how
/// its own scripts use it, every frame. VIper's code runs a few times a second, not every frame, so
/// it can't hold a control disabled; this is for blocking one press at the moment you check it.
pub fn disable(_: &Game<'_>, control: Control) {
    let mut a = Args::new();
    a.i32(PAD).u32(control.0).bool(false);
    // SAFETY: (i32 pad, u32 control, bool).
    unsafe { raw::call(&cmd::DISABLE_CONTROL_ACTION, &a, 0) };
}

/// Enables a disabled control action again.
pub fn enable(_: &Game<'_>, control: Control) {
    let mut a = Args::new();
    a.i32(PAD).u32(control.0);
    // SAFETY: (i32 pad, u32 control).
    unsafe { raw::call(&cmd::ENABLE_CONTROL_ACTION, &a, 0) };
}
