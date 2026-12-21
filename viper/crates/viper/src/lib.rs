//! # VIper: mods for GTA VI, in Rust
//!
//! A mod registers **actions**: named closures bound to hotkeys. When the player presses an
//! action's hotkey, VIper runs it and hands it a [`Game`], through which it reaches typed,
//! checked handles ([`Player`], [`Ped`], [`Vehicle`]). VIper hooks the game's cheat-input handler
//! to run trainer actions, so actions run inside the game's own input handling.
//!
//! ```ignore
//! #![no_std]
//! use viper::{Error, Key};
//!
//! viper::register!(|m: &mut viper::Mod| {
//!     // Vehicles and weapons by the names the game shows.
//!     m.action("spawn_banshee", Key::F5, |g| {
//!         let banshee = g.find_vehicle_models("Banshee").into_iter().next().ok_or(Error::NotFound)?;
//!         let me = g.player()?;
//!         let car = g.spawn_vehicle(banshee.model, me.ahead(5.0)?, me.heading()?)?;
//!         me.enter(&car)
//!     });
//!     m.action("give_rifle", Key::F6, |g| {
//!         let rifle = g.weapons().into_iter().find(|w| w.name == "Assault Rifle").ok_or(Error::NotFound)?;
//!         g.player()?.give_weapon(rifle.weapon, 250)
//!     });
//!     m.action("clear_wanted", Key::F7, |g| g.player()?.clear_wanted_level());
//! });
//! ```
//!
//! Hotkeys can be rebound by the player in `viper.toml` (`[keys] spawn_vehicle = "Ctrl+F5"`), and
//! the mod can read its own settings from the `[mod]` section ([`Mod::setting`]).
//!
//! A mod crate is a `cdylib` built for `x86_64-pc-windows-msvc` with `panic = "abort"`;
//! `viper-patch` links the DLL into the user's own game executable. See `docs/writing-a-mod.md`.
//!
//! Actions must not panic: a panic is logged and ends the game process.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod appearance;
pub mod audio;
pub mod camera;
pub mod catalog;
pub mod commands;
pub mod console;
pub mod controls;
mod cutscene;
mod bone_rig;
mod entity;
mod error;
pub mod events;
pub mod files;
pub mod facial;
pub mod fire;
mod game;
pub mod glb;
mod groups;
mod hud;
mod ids;
pub mod interior;
pub mod items;
pub mod menu;
pub mod native_mesh;
mod pad;
pub mod paint;
pub mod ped_state;
mod player_ped;
pub mod query;
pub mod profile;
mod particles;
mod prompt;
mod registry;
mod runtime;
pub mod scaleform;
pub mod schedule;
pub mod scene3d;
pub mod scripts;
pub mod stats;
pub mod storage;
pub mod story;
mod tasks;
pub mod textures;
mod spawn;
mod streaming;
mod vehicle_style;
mod vehicles;
pub mod weapons;
pub mod world;

pub use camera::{Camera, CameraView, Ease};
pub use catalog::{VehicleModel, WeaponModel};
pub use cutscene::Cutscene;
pub use entity::{Entity, EntityKind, Object, PoolStats, ScriptHandle};
pub use vehicle_style::{InstalledItem, VehicleCustomItem, VehiclePart, Wheel};
pub use error::{Error, Result};
pub use particles::{EffectOptions, LoopedEffect, ParticleEffect};
pub use events::{Args, GameEvent, ModEvent, RemovedEntity, Value, Zone};
pub use files::{DataFile, DataFileKind};
pub use fire::Fire;
pub use game::{Game, Ped, Player, Vehicle};
pub use hud::{Blip, BlipInfo, BlipType, Subtitle};
pub use ids::{vehicle, Model, Weapon};
pub use interior::Interior;
pub use items::{Item, ItemInfo};
pub use menu::{Menu, MenuHandler, Page, Row};
pub use ped_state::{DamageType, DeathState};
pub use registry::{Mod, ModInfo};
pub use scaleform::{GameMovie, Movie, MovieArg, MovieValue};
pub use schedule::{Flow, Sequence, TaskId};
pub use scripts::Script;
pub use groups::{Formation, Relationship, RelationshipGroup, Squad};
pub use tasks::{DrivingStyle, Gait, Task, TaskKind, TaskSequence, TaskStatus, LEAVE_WARP};
pub use streaming::{Asset, AssetKind};
pub use storage::{Settings, Store};
pub use story::{CriminalStatus, RelationshipLevel};
pub use vehicles::{Door, Seat};
pub use viper_rt::hash;
pub use viper_rt::keys::{Chord, Key};
pub use viper_rt::math::{Rotation, Vec3};
pub use world::{weather, Date, WeatherState};

/// Writes a line to `viper.log` (`format!` syntax).
#[macro_export]
macro_rules! log {
    ($($t:tt)*) => { $crate::__private::rt::log::write_fmt(::core::format_args!($($t)*)) };
}

/// Not public API: what `register!` expands to needs these.
#[doc(hidden)]
pub mod __private {
    pub use crate::runtime::{dispatch, gate, queue_action};
    pub use viper_rt as rt;

    pub fn on_panic(info: &core::panic::PanicInfo) -> ! {
        rt::log::fatal(info);
        rt::sys::abort()
    }
}

/// Declares the mod. Use it once, at the crate root, with a function or non-capturing closure that
/// registers the mod's actions:
///
/// ```ignore
/// viper::register!(|m: &mut viper::Mod| {
///     m.action("hello", viper::Key::F8, |g| { viper::log!("{:?}", g.player()?.position()?); Ok(()) });
/// });
/// ```
///
/// Besides the registration, this emits what makes the crate a VIper image: the link block the
/// patcher fills, the hook entry, the allocator, the panic handler and the few C symbols a
/// freestanding Windows image must define. Registration runs once, on the first hook call.
#[macro_export]
macro_rules! register {
    ($register:expr $(,)?) => {
        #[unsafe(no_mangle)]
        #[used]
        pub static mut VIPER_LINK: $crate::__private::rt::layout::Link = $crate::__private::rt::layout::Link::unlinked();

        extern "C" fn __viper_dispatch() {
            let register: fn(&mut $crate::Mod) = $register;
            // SAFETY: called only from the hook entry below, with our own link block.
            unsafe { $crate::__private::dispatch(::core::ptr::addr_of!(VIPER_LINK), register, env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION")) }
        }

        // The hook entry the patcher points the game at. It saves the argument registers, runs the
        // dispatcher, restores them and continues at the original target, so the game code it sits
        // in front of sees exactly what it would have.
        #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
        ::core::arch::global_asm!(
            ".globl viper_input_hook",
            ".p2align 4",
            "viper_input_hook:",
            ".seh_proc viper_input_hook",
            "push rcx",
            ".seh_pushreg rcx",
            "push rdx",
            ".seh_pushreg rdx",
            "push r8",
            ".seh_pushreg r8",
            "push r9",
            ".seh_pushreg r9",
            "sub rsp, 0x68",
            ".seh_stackalloc 0x68",
            ".seh_endprologue",
            "movdqu [rsp + 0x20], xmm0",
            "movdqu [rsp + 0x30], xmm1",
            "movdqu [rsp + 0x40], xmm2",
            "movdqu [rsp + 0x50], xmm3",
            "call {dispatch}",
            "movdqu xmm0, [rsp + 0x20]",
            "movdqu xmm1, [rsp + 0x30]",
            "movdqu xmm2, [rsp + 0x40]",
            "movdqu xmm3, [rsp + 0x50]",
            "add rsp, 0x68",
            "pop r9",
            "pop r8",
            "pop rdx",
            "pop rcx",
            "jmp qword ptr [rip + {link} + {resume}]",
            ".seh_endproc",
            // Export it, so the patcher can find it.
            ".pushsection .drectve,\"yni\"",
            ".ascii \" /EXPORT:viper_input_hook\"",
            ".popsection",
            dispatch = sym __viper_dispatch,
            link = sym VIPER_LINK,
            resume = const $crate::__private::rt::layout::link_offsets::HOOK_RESUME,
        );

        /// The launcher gate: the patcher has the game's entry point call it once (see
        /// `viper_rt::sys::gate`).
        #[unsafe(no_mangle)]
        pub extern "C" fn viper_gate() {
            // SAFETY: our own link block.
            unsafe { $crate::__private::gate(::core::ptr::addr_of!(VIPER_LINK)) }
        }

        /// Runs one of this mod's actions by name, as if its hotkey had been pressed: tools that
        /// drive a mod (a console, a test harness, a host that loads mods while the game runs)
        /// call it. See `viper::__private::queue_action` for the result.
        ///
        /// # Safety
        /// `name` must point at `len` readable bytes.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn viper_queue_action(name: *const u8, len: usize) -> i32 {
            // SAFETY: the caller's promise.
            $crate::__private::queue_action(unsafe { ::core::slice::from_raw_parts(name, len) })
        }

        // Stack probe for frames over a page (the MSVC `__chkstk` contract: probe `rax` bytes below
        // the caller's stack pointer, preserve every register).
        #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
        ::core::arch::global_asm!(
            ".globl __chkstk",
            "__chkstk:",
            "push rcx",
            "push rax",
            "cmp rax, 0x1000",
            "lea rcx, [rsp + 24]",
            "jb 2f",
            "1:",
            "sub rcx, 0x1000",
            "test [rcx], rcx",
            "sub rax, 0x1000",
            "cmp rax, 0x1000",
            "ja 1b",
            "2:",
            "sub rcx, rax",
            "test [rcx], rcx",
            "pop rax",
            "pop rcx",
            "ret",
        );

        #[cfg(target_os = "windows")]
        #[global_allocator]
        static __VIPER_HEAP: $crate::__private::rt::sys::GameHeap = $crate::__private::rt::sys::GameHeap;

        #[cfg(target_os = "windows")]
        #[panic_handler]
        fn __viper_panic(info: &::core::panic::PanicInfo) -> ! {
            $crate::__private::on_panic(info)
        }

        /// MSVC's marker that floating point is used.
        #[cfg(target_os = "windows")]
        #[unsafe(no_mangle)]
        #[used]
        pub static _fltused: i32 = 0;

        #[cfg(target_os = "windows")]
        const _: () = {
            use ::core::ffi::c_void;
            use $crate::__private::rt::sys;
            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn memcpy(d: *mut c_void, s: *const c_void, n: usize) -> *mut c_void {
                sys::memcpy(d, s, n)
            }
            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn memmove(d: *mut c_void, s: *const c_void, n: usize) -> *mut c_void {
                sys::memmove(d, s, n)
            }
            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn memset(d: *mut c_void, c: i32, n: usize) -> *mut c_void {
                sys::memset(d, c, n)
            }
            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn memcmp(a: *const c_void, b: *const c_void, n: usize) -> i32 {
                sys::memcmp(a, b, n)
            }
            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn bcmp(a: *const c_void, b: *const c_void, n: usize) -> i32 {
                sys::memcmp(a, b, n)
            }
            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn __CxxFrameHandler3(r: *mut c_void, f: *mut c_void, c: *mut c_void, d: *mut c_void) -> i32 {
                sys::cxx_frame_handler3(r, f, c, d)
            }
        };
    };
}
