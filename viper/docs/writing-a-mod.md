# Writing a mod

A VIper mod is a small Rust crate. It registers **actions**, each a named closure with a default
hotkey; VIper runs an action when its hotkey is pressed, inside the game's cheat-input handler
(which VIper hooks to run trainer actions).

The quickest start is to copy `mods/examples/trainer`.

## The crate

`Cargo.toml`:

```toml
[package]
name = "my-mod"
version = "0.1.0"
edition = "2021"

[workspace]            # a mod is its own workspace

[lib]
crate-type = ["cdylib"]

[dependencies]
viper = { path = "../viper/crates/viper" }   # or a git dependency

[profile.dev]
panic = "abort"

[profile.release]
panic = "abort"
opt-level = "s"
lto = true
codegen-units = 1
strip = true
```

`.cargo/config.toml` (copy it from the example; every mod needs exactly this):

```toml
[build]
target = "x86_64-pc-windows-msvc"

[target.x86_64-pc-windows-msvc]
linker = "rust-lld"
rustflags = ["-C", "link-arg=/NOENTRY", "-C", "link-arg=/NODEFAULTLIB", "-C", "link-arg=/DYNAMICBASE"]
```

`src/lib.rs`:

```rust
#![no_std]

use viper::{Key, Mod};

viper::register!(register);

fn register(m: &mut Mod) {
    m.action("where_am_i", Key::F8, |g| {
        let me = g.player()?;
        let p = me.position()?;
        viper::log!("at ({:.1}, {:.1}, {:.1}), heading {:.2}", p.x, p.y, p.z, me.heading()?);
        Ok(())
    });
}
```

Build with `cargo build --release` in the mod's folder (or `./build.sh path/to/my-mod` from the
VIper checkout), then **copy the DLL into the `mods` folder** in the game folder:

```
<game folder>/
  game_scarlett_master.exe
  mods/
    viper_trainer.dll
    my_mod.dll
    my_mod.toml          (optional: settings embedded with my_mod.dll)
```

The next time VIper starts the game it links every DLL in `mods` into the patched executable, in
file-name order, and chains them: each mod sees every hook call, one after another. Deleting a DLL
removes the mod. With no DLL in `mods`, the trainer built into VIper is linked instead. To link one
mod by hand:

```sh
dist/viper-patch game_scarlett_master.exe -o game_modded.exe --mod path/to/my_mod.dll
```

`viper mods` lists what is in the folder. Mods sharing a hotkey all run on it, so give yours
defaults that the mods you expect it next to don't use, and let players rebind them.

`#![no_std]` is required: there is no Rust standard library inside the game. `alloc` works
(`extern crate alloc;` for `Vec`, `String`, `format!`), backed by the game's own heap.

## Registering actions

```rust
m.action("spawn_vehicle", Key::F5, |g| { ... });                    // default hotkey F5
m.action("panic_button", Chord::new(Key::K).ctrl().shift(), |g| { ... });
m.unbound_action("rare_thing", |g| { ... });                        // the player binds it
```

* Names are lower-case letters, digits and `_`. They identify the action in `viper.log` and in
  the config file.
* A closure may capture and mutate its own state (`FnMut`); actions always run on one thread, inside the hook.
* An action returns `viper::Result<()>`. Errors are logged with the action's name.
* Actions must not panic: a panic is logged and ends the game process.

There is deliberately no callback that runs continuously: everything a mod does starts from an
action.

## The game API

`g: &Game` proves the code runs inside an action, in the hook. Everything else hangs off it:

| Call | Returns |
|---|---|
| `g.player()` | `Result<Player>`; `Error::NotInGame` during loading and menus |
| `g.spawn_vehicle(model, at, heading)` | `Result<Vehicle>`; the model must be loaded (`Error::ModelStreaming` otherwise) |
| `g.spawn_vehicle_cheat(model)` | `Result<()>`; the game's vehicle cheat: loads any model, places the vehicle next to the player a moment later, no handle; **counts as a cheat used** |
| `g.nearest_vehicle(max_m)` | `Result<Vehicle>`; `Error::NotFound` if none (excludes the player's own) |
| `g.max_wanted_level()`, `g.set_max_wanted_level(n)` | `u32` / `Result<()>`; 0..=6, 0 = nobody can become wanted |
| `ped.position()`, `ped.heading()`, `ped.ahead(m)` | `Result<Vec3>` / `Result<f32>` |
| `ped.teleport(to)`, `ped.set_heading(h)` | `Result<()>` |
| `ped.model()`, `ped.vehicle()`, `ped.is_alive()` | `Result<Model>`, `Result<Option<Vehicle>>`, `bool` |
| `player.give_weapon(weapon, ammo)` | `Result<()>`; adds the weapon with ammo and draws it shortly after |
| `player.enter(&vehicle)` | `Result<()>`; driver's seat, at once |
| `player.wanted_level()`, `set_wanted_level(n)`, `clear_wanted_level()` | `Result<u32>` / `Result<()>`; 0..=6, applied at once |
| `player.set_ignored_by_police(b)`, `ignored_by_police()` | `Result<()>` / `Result<bool>`; crimes add no wanted level |
| `player.never_wanted(on)` | `Result<()>`; clears the level, maximum 0, crimes ignored (off restores) |
| `vehicle.position()`, `heading()`, `model()`, `is_alive()` | as for peds |

`Player` dereferences to `Ped`, so every ped method works on the player.

Handles borrow from `g` and can't outlive the action. Each method re-checks that the entity still
exists (`Error::EntityGone` otherwise), so a handle never touches freed memory.

Headings are radians, 0 = north, counter-clockwise; `Vec3` is x east, y north, z up, in metres.

### Models and weapons

* `g.vehicle_models()` lists every vehicle the game has, with the name and make it shows (in the
  player's language); `g.find_vehicle_models("banshee")` searches them (`viper::catalog::search`).
  Each gives a `Model` to spawn.
* `g.weapons()` lists every weapon the game defines as an item, with its name and group;
  `player.can_take_weapon(w)` says whether the player can carry it now.
* Models are 64-bit hashes and weapons 32-bit hashes (`Model::from_hash`, `Weapon::from_hash`), so
  a config can also name them by hash. Weapon names from earlier games (such as `WEAPON_PISTOL`)
  don't exist in this one: look weapons up with `g.weapons()` instead of `weapon!`.

### Errors

`viper::Error` is a small enum: `NotInGame`, `EntityGone`, `UnknownModel`, `WrongModelKind`,
`ModelStreaming`, `ModelNotLoaded`, `UnknownWeapon`, `NoInventory`, `NotFound`,
`InvalidArgument(_)`, `Refused(_)`, `Unsupported(_)`.

`ModelStreaming` is special: returned from an action, it makes VIper run the action again on later
dispatches until the model is in or `viper.model_wait_ms` (default 5000) has passed, after which
the action fails with `ModelNotLoaded`. The action is never blocked while it waits. Models of
vehicles near the player are always loaded; for any other model, fall back to
`g.spawn_vehicle_cheat(model)`, as the example trainer does.

`Unsupported` means a feature's game addresses aren't known for a build (none, in the supported
build).

## Settings

Players configure a mod in `mods/<name>.toml` next to its DLL (embedded with it when the game is
patched), or in `viper.toml` next to the game, which every mod reads and which overrides the
embedded settings. With a single mod, `viper-patch --config` / `--set` embed settings too.

```toml
[viper]
log_file = true          # viper.log next to the game
model_wait_ms = 5000
enabled = true           # false: run no actions

[keys]                   # one line per action: a key, a chord, or "none"
spawn_vehicle = "Ctrl+F5"
give_weapons = "F6"

[mod]                    # free-form, for the mod
vehicle = 0x0123456789ABCDEF
```

Read `[mod]` values while registering (they don't change while the game runs):

```rust
fn register(m: &mut Mod) {
    let ammo = m.setting_u64("ammo").unwrap_or(250) as u32;   // decimal or 0x hex
    let loud = m.setting_bool("loud").unwrap_or(false);
    let name = m.setting("greeting").unwrap_or("hello");      // raw text
    ...
}
```

Key names: `A`–`Z`, `0`–`9`, `F1`–`F12`, `Numpad0`–`Numpad9`, `NumpadAdd`, `NumpadSubtract`,
`NumpadMultiply`, `NumpadDivide`, `NumpadDecimal`, `Space`, `Enter`, `Tab`, `Backspace`, `Escape`,
`Insert`, `Delete`, `Home`, `End`, `PageUp`, `PageDown`, `Up`, `Down`, `Left`, `Right`, `Pause`,
`CapsLock`, and the modifiers `Ctrl`, `Shift`, `Alt`. A chord is modifiers plus one key, joined with
`+`. Modifiers must match exactly: `F5` does not fire while Ctrl is held.

Unknown settings, bad key names, bindings for actions that don't exist and two actions sharing a
hotkey are all reported in `viper.log` when the game starts.

## Logging

`viper::log!("...", args)` writes a line to `viper.log` (and the debugger output). With more than
one mod linked, each mod logs to its own `mods/<package name>.log` instead. VIper itself logs
startup, every binding, every action failure, and what spawns and gives did.

## Publishing in the mod store

Players install store mods with `viper store install <id>`; VIper downloads the DLL into `mods`
and keeps it updated. The store index is signed with the VIper release key, and lists every mod
with its download URL, size and SHA-256, so players only ever get the exact file that was listed.

To have a mod listed, publish its source and a release build of its DLL (built against the current
VIper, whose link ABI is the `abi` field), and add an entry to `store/mods.toml`:

```toml
[[mod]]
id = "my-mod"                     # a-z, 0-9 and -
name = "My mod"
version = "1.0.0"                 # semver; a higher version is offered as an update
author = "you"
description = "One line on what it does."
file = "my_mod.dll"               # its name in the mods folder
url = "https://.../my_mod.dll"    # https, a stable download of exactly this build
sha256 = "..."                    # shasum -a 256 my_mod.dll
size = 123456                     # bytes
abi = 2
source = "https://..."
license = "..."
```

The example in `mods/examples/waypoint` is listed this way (built with each release).

## Status notes

* VIper hooks the game's cheat-input handler to run trainer actions. Which thread the game runs that
  handler on is still to be confirmed in the game; VIper runs actions only on the first thread it
  sees there and logs any other (see `docs/architecture.md`).
* Hotkeys come from the game's own keyboard table, which is only filled when the platform running
  the game delivers keyboard input to it.
* "Never wanted" lasts until a mission sets its own wanted level or maximum; bind it to a key and
  switch it on again afterwards. There is no continuously running callback to re-apply it.
