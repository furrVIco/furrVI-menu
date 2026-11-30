# Vehicle wrapper hunt (build 1794606036)

Status 2026-11-27: **wrapper RVA not found yet**. Ped/object paths work; vehicle stays `[blocked]`.

## What we know

| Piece | Value |
|---|---|
| Native module (program hash) | `0x48391B87` (`native`) |
| Ped wrapper | `native.func_018247` → `script_function_call(0x48391B87, 0x18247)` |
| Object wrapper | `native.func_01BE38` → `0x1BE38` |
| Vehicle block init | `native.func_00D151` (fills 96-byte CREATE_VEHICLE block) |
| Vehicle async native | `VI_CREATE_VEHICLE_ASYNC` handler RVA `0x4A80260` |
| Why blocked | Trainer still calls the native with a built-in `Task` token (`0x8000002E`); needs the script wrapper like ped/object |

The NativeDB review already saw **a caller of `func_00D151`** that leaves `+0x3A` and `+0x45` set — that caller *is* the missing wrapper (or sits immediately under it). The third-party script dump and `../analysis/nativedb/callsites.js` used to name ped/object are **not in this checkout**.

## How we find it (no IDA required for the shortlist)

1. Flag is already on: `package-1.0.2.1\shvi\native_census.on`
2. Launch once under the SHVI host (`victory-shvi-host.exe` + `VICTORY_LOAD_DLLS` / hosted start) until scripts link.
3. Core writes `shvi\native_census.tsv` (program, site, handler RVA, argc, retc, id).
4. Run:

```bat
node scripthook-vi\tools\find_vehicle_wrapper.js path\to\shvi\native_census.tsv
```

5. Take `VI_CREATE_VEHICLE_ASYNC` sites inside program `0x48391B87`. The wrapper entry is the function that contains that site (same pattern as `0x18247` / `0x1BE38`).
6. Wire `SpawnVehicle` like `SpawnPed`: `script_function_call` + `script_object_pin` + 64-bit model; clear `.blocked`.

## Alternate (already works elsewhere)

Viper creates cars via engine `CREATE_VEHICLE_FROM_PARAMS` (sync population path), not the async script wrapper. That does not unblock SHVI’s trainer, but it is the practical spawn path today.

## Files

- `tools/find_vehicle_wrapper.js` — census filter
- `samples/trainer/trainer.hpp` — `SpawnVehicle` still on direct async + `kAsyncBlocked`
