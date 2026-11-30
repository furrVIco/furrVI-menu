# Architecture

VIper turns a mod crate into code that runs inside the game process, without a loader, an injector
or any extra file the game has to find. The patcher links the mod into a copy of the game
executable, so the patched executable runs under anything that runs the original.

```
 your game_scarlett_master.exe ─┐
                                ├─► viper-patch ─► game_modded.exe (original + a .viper section)
 mods/*.dll (viper SDK) ────────┘
```

Every DLL in the game folder's `mods` folder is linked, in file-name order (or the built-in trainer
when there is none). Each mod is a complete image with its own copy of the runtime, so mods don't
share state, and the hook runs them one after another (see *Several mods* below).

## The mod image

A mod is a `cdylib` built for `x86_64-pc-windows-msvc` with:

* `#![no_std]` and `panic = "abort"`;
* no entry point (`/NOENTRY`), no default libraries (`/NODEFAULTLIB`), relocations kept
  (`/DYNAMICBASE`);
* **no imports.** Every OS and CRT function the runtime uses (`malloc`, `memcpy`, `CreateFileW`,
  `QueryPerformanceCounter`, ...) is one the game already imports. The runtime calls it through the
  game's own import-address-table slot, whose address the patcher records. Whatever loads the game
  fills those slots, so the mod needs nothing the game didn't.

`viper::register!` emits the parts every mod image needs: the exported **link block**
(`VIPER_LINK`), the exported **hook entry** (`viper_input_hook`), the global allocator (the game's
CRT heap), the panic handler (log, then abort), and the few C symbols a freestanding Windows image
must define (`memcpy` and friends forwarding to the game's, `__chkstk`, `_fltused`).

## The link block

Defined in `viper-layout` (`Link`, magic `VIPRLNK1`, `ABI_VERSION`). The patcher fills it:

| Field | Meaning |
|---|---|
| `game_base` | The game's base address (a relocated pointer, so correct under ASLR) |
| `hook_resume` | Where the hooked game code continues after the runtime (relocated) |
| `imports[i]` | Address of the game's IAT slot for `IMPORTS[i]` (relocated) |
| `payload_rva`, `payload_size` | Where the mod image sits in the game image |
| `game_timestamp` | The patched executable's timestamp, for the log |
| `mods` | This mod's index (low 16 bits) and the number of mods linked (high 16) |
| `config` | Embedded `viper.toml` text (up to 4 KiB) |

`ABI_VERSION` 2 added `mods`; the patcher refuses mods built for another ABI.

## Several mods

`patch_mods` places each mod image at its own page-aligned offset in `.viper`, relocates it there,
and fills its link block. The hook site jumps to the first mod's hook entry; each mod's
`hook_resume` is the **next** mod's hook entry, and the last one's is the game code (the
trampoline). Every hook entry restores the argument registers before it jumps on, so each mod and
finally the game see exactly the original call. Exception-table entries for all mods follow the
game's, in order, so the table stays sorted.

At run time a mod that is one of several logs to `mods/<package name>.log` instead of `viper.log`,
and doesn't complain about `[keys]` entries in `viper.toml` that belong to the other mods. Its own
settings come from `mods/<file name>.toml`, embedded when the game is patched.

## What the patcher does

`viper-patch` (`crates/viper-patch/src/lib.rs`):

1. **Refuses anything but the supported build.** It checks the headers (timestamp, image size,
   base), then the signature bytes at every game address the runtime uses, and the vtable slots it
   calls through (`viper_layout::Build::verify`). A mismatch names the site and the bytes found.
2. Resolves each borrowed import to the game's IAT slot.
3. Maps the mod DLL into a new `.viper` section after the image and applies its relocations for the
   game's preferred base.
4. Fills the link block.
5. Rebuilds the base relocation table (the game's entries, the mod's, and the link block's
   pointers) and the exception table (the game's entries, then the mod's, rebased) inside `.viper`
   and points the data directories at them. ASLR and stack unwinding keep working through mod code.
6. Hooks the build's **input dispatch site**. VIper hooks the game's cheat-input handler
   (`Cheat_ProcessPadInput`) to run trainer actions. Its first 7 bytes
   (`push rsi; push rdi; push rbx; sub rsp, 0x30`) are whole, position-independent instructions: the
   patcher copies them into a **trampoline** in `.viper` that ends with a jump back to the 8th byte,
   writes a `jmp` to the hook entry over them, and makes the trampoline `hook_resume`. The
   trampoline repeats the handler's prologue at the same offsets, so the handler's own unwind data
   is registered for it. (The layout also supports hooking a `call`/`jmp rel32` by retargeting it.)
7. Recomputes the PE checksum and re-reads the output to check every promise above.

The input file is never written.

## At run time

The hook entry is a short assembly stub. It saves the argument registers (`rcx`, `rdx`, `r8`, `r9`,
`xmm0`–`xmm3`), calls the dispatcher, restores them, and jumps to `hook_resume` (the trampoline), so
the dispatcher runs first and the cheat-input handler then runs exactly as it would have. It has
proper unwind data.

The dispatcher (`crates/viper/src/runtime.rs`):

* **First call:** records the link block, reads the embedded config and then `viper.toml` next to
  the game, opens `viper.log`, calls the mod's registration function, applies hotkey overrides from
  `[keys]` and logs every binding and every config problem.
* **Every call:** copies the current half of the game's double-buffered keyboard table (256 bytes
  indexed by virtual-key code, `0x80` = down) and detects presses against VIper's own previous
  state, so a binding fires once per press however often the handler runs per keyboard update.
  Then, on the home thread (below), it advances pending work (cleanup of vehicle creation
  parameters the world still references, weapons waiting to appear in the inventory before they
  are drawn), re-runs actions waiting for a model, and runs the actions whose hotkeys were pressed.

**Threads.** The game runs the cheat-input handler as a job, and which thread runs it is not
confirmed. The dispatcher records the thread of its first call (the *home* thread) and calls into
the engine only there. A press seen on another thread is queued and runs on the next call from the
home thread (or is dropped after 2 s); each new thread id is logged once. Only one thread is inside
the dispatcher at a time, and it refuses re-entry.

## Safety model

* `Game` can only be created by the dispatcher, is neither `Send` nor `Sync`, and is lent to an
  action for the duration of one call. Handles (`Player`, `Ped`, `Vehicle`) borrow from it, so they
  can't be kept between actions.
* A handle stores the entity's pool slot and generation; every method re-checks it and returns
  `Error::EntityGone` if the entity was destroyed.
* The raw engine calls (`viper_rt::engine`) only call addresses whose bytes the patcher verified.
  A feature whose address is a placeholder in a build reports `Error::Unsupported` instead of
  guessing (none are, in the supported build).

## Crates

| Crate | `no_std` | Host-tested |
|---|---|---|
| `viper-layout`: build description, link ABI, `Build::verify` | yes | verification against fake images, ABI layout, table consistency |
| `viper-rt`: sys, log, config, keys, hash, math, engine | yes (+ `alloc`) | config parsing, key names and chords, the keyboard table, press detection, name hashing, math |
| `viper`: the SDK and dispatcher | yes (+ `alloc`) | registration, hotkey overrides and conflicts, mod settings, ids, thread gating |
| `viper-patch`: PE handling, patching, the mods folder, signed updates and the store, CLI | no | full patch of a synthetic game image (branch and prologue hooks) with a synthetic mod and with the built example mod; refusals; chaining several mods; signature, version, index-serial and path checks; the supported build when `VIPER_GAME_EXE` is set |
| `viper-release`: key generation, update manifest, store index, signing | no | (maintainer tool; its output is checked by `viper-patch`'s parsers when signing) |

## Updates and the mod store

Both run in the launcher before the game starts, never inside the game. Both rely on one Ed25519
key: the public half is `keys/update.pub`, built into `viper-patch`; the private half never enters
the repository (`docs/releasing.md`).

* **Updates** (`viper_patch::update`). Each release publishes, next to the zip players download,
  `update-v1.toml` (every file of the release with its size and SHA-256, and the zip it comes out
  of with the zip's) and its signature `update-v1.toml.sig`. The launcher checks
  the signature and that the version is newer than its own, downloads the zip when a file in it
  differs from what is installed, checks the zip and each file against the manifest, self-tests the
  new program, and only then puts them in place (the running program is moved aside to
  `viper.previous.exe` and restarted). The player's `viper.toml` is never
  replaced, and a bundled mod the player deleted is not brought back. `[viper] update = false`
  turns it off.
  A manifest can also list test releases for ranges of **A/B test groups** (`viper_patch::ab`):
  each computer's group is four hex digits from a hash of its machine ID, never sent anywhere, and
  each copy takes the newest release its group may have (`docs/releasing.md`).
* **The store** (`viper_patch::store`). `store-v1.toml` + `store-v1.toml.sig` list mods with their URL,
  size, SHA-256 and link ABI, under a `serial` that only grows (an older index than one already
  seen is refused). `store install` downloads a mod into `mods`, after checking it against the
  index; `mods/.store.toml` records what the store installed, so only those files are ever
  updated or removed by it and a player's own DLL of the same name is never overwritten.

Downloads go through the system's `curl`. VIper's own addresses are https, but nothing is trusted
for how it arrived, only for matching the signed documents, so plain http works too (a mirror, a
test server): an attacker in the middle can withhold documents, which expiry bounds, but never get
anything installed.

* **Mirrors** (`viper_patch::registry`). When the main source can't be reached, the launcher reads
  a list of mirrors from a smart contract on Base (`contracts/StringSetPublisher.sol`) with one
  JSON-RPC `eth_call` of `getAll()` to a public endpoint, and tries each mirror for the same file
  names. An entry is an http(s) folder URL, or a bare IPv4 address or host name (with an optional
  port and path), read as `http://`. Only the contract's owner can change the list, but neither the
  contract, the endpoint nor a mirror is trusted: what a mirror serves is held to the same
  signatures, expiry and hashes, so the list can only add places to download from.

Opening `viper.exe` asks before installing a release (a task dialog: *Update VIper*, *Skip*, and
*Don't ask me again for 7 days*, which skips the check for a week). How the updater holds up
against the usual failures of update systems:

| Failure | What VIper does |
|---|---|
| Forged, changed or substituted documents | Ed25519 over the exact bytes, checked before parsing; `kind` and `format` checked; no fallback; the transport (http or https) is not trusted |
| Rollback to an old release or index | Only newer versions install; the store `serial` never goes down |
| Freeze (an old, validly signed document served forever) | Every document `expires`; renewed and re-signed by the maintainer |
| Endless or stalled downloads | Size cap enforced while streaming; transfers under 1 KiB/s for 30 s are dropped |
| Mix-and-match, tampered files | Every file pinned by size and SHA-256 in the one signed manifest |
| Paths outside the install, device names | Refused when the manifest is parsed, and again for the journal |
| Check-then-write races | Each file is verified in memory and written from those same bytes |
| Half-installed updates (crash, power cut, full disk) | Everything is downloaded and staged first; swaps follow a journal that the next start completes |
| A new updater that can't start | It must pass `--self-test` with the expected version before it is installed; the old program is kept as `viper.previous.exe` |
| Locked files (virus scanners), two copies updating | Renames are retried; an update lock |
| A future manifest format | The format is in the file name (`update-v1.toml`); old updaters are bridged through a release that reads the new one |
| Key rotation or exposure | Several trusted keys; `.sig` files hold one signature per key |
| A malicious mod in the store | Revoked by hash in the signed index; every copy disables it |


## To confirm in the game

Everything below is checked against the executable's bytes, not yet observed in the game:

* **The handler's thread.** `viper.log` names the home thread and any other thread the handler ran
  on. If it always runs on one thread, confirm that thread is the game's main thread (for example
  by breaking in the hook and comparing with the thread that runs the game's update). If it moves
  between threads, or isn't the main thread, actions should be handed to the main thread instead
  (the handler's own effects go through the game's deferred queue, which is the natural route).
* **Keyboard input.** The table is filled from GameInput keyboard readings; if the platform running
  the game provides none, it stays zero and no hotkey fires. Left/right modifier codes are read
  alongside the generic ones; with NumLock off the game maps the navigation keys to numpad codes.
* **Wanted level.** Raising the level does nothing while crimes are ignored, and is gated by a
  check on the ped that is believed to be "is a player". Whether police already on the scene react
  to a player with "never wanted" on has not been seen.
* **The vehicle cheat.** It creates the vehicle asynchronously and needs 5 free vehicle-pool slots.
