# FurrVI mod menu: source

This is the source of the FurrVI menu the launcher installs into the game folder:

| File in the game folder | Built from |
|---|---|
| `mods\viper_trainer.dll` (the F4 menu: player, vehicles, world, emotes, wardrobe, chaos) | `viper/mods/examples/trainer` on the VIper framework (`viper/crates`) |
| `shvi\shvi_core.dll`, `shvi\plugins\trainer.asi` | `scripthook-vi` (ScriptHook VI with FurrVI's trainer changes) |

## Building

- **Menu DLL** (Rust, MSVC toolchain): `cd viper/mods/examples/trainer` then
  `cargo build --release --target x86_64-pc-windows-msvc`.
  - The link flags `/NOENTRY /NODEFAULTLIB /DYNAMICBASE` come from the workspace config.
  - If you set `CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS`, keep those three link args in it.
- **Scaleform menu** (`viper/crates/viper/menu`): `build-menu.bat`, with Haxe 4 on `PATH` or in `%HAXE%`.
  - The built `menu.gfx` / `menu.swf` are checked in, so the DLL builds without Haxe.
- **ScriptHook VI** (C++, CMake + MSVC): configure `scripthook-vi` into `build`, then build the `trainer` and core targets.

## The Cars page

- **Add-on cars**, **Replacement cars** and **Liveries** saved into the game by the FurrVI launcher, then your saved vehicles.
- The launcher writes the lists: `mods\viper-trainer\addon_set.txt` and `mods\viper-trainer\saved_cars.txt` (`addons.rs`).

Parts of FurrVI's own personal build (its extra rows) are not in this source.

No game files are here. Game-derived data and build outputs stay out of the repository.

## Defaults (2026-11-29)

- A session starts at **3 PM with cloudy weather** until the player picks a time or weather in World.
  - After that, the player's choice is restored, including "Natural" weather.
  - Code: `viper/mods/examples/trainer/src/persist.rs`.

## Licenses

- VIper: LGPL-2.1-or-later (`viper/LICENSE`).
- ScriptHook VI: see its upstream repository.
