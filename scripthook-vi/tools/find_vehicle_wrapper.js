#!/usr/bin/env node
/**
 * Vehicle-wrapper hunt for ScriptHook VI (build 1794606036).
 *
 * Ped/object spawn go through native-module script wrappers that pass a real
 * Task<T>. Vehicle spawn is still blocked because that wrapper is not located.
 *
 * After one SHVI session with shvi\native_census.on present, this reads
 * shvi\native_census.tsv and lists CREATE_*_ASYNC call sites inside program
 * 0x48391B87 (module "native"), so we can pick the vehicle wrapper offset the
 * same way ped=0x18247 and object=0x1BE38 were found.
 *
 * Usage:
 *   node tools/find_vehicle_wrapper.js [path/to/native_census.tsv]
 */
'use strict';

const fs = require('fs');
const path = require('path');

const NATIVE_MODULE = 0x48391b87;
const HANDLERS = {
  // RVA of the native handler in game_scarlett_master (1.0.2.1)
  'VI_CREATE_VEHICLE_ASYNC': 0x4a80260,
  'VI_CREATE_PED_ASYNC': 0x4bc8cf0,
  'VI_CREATE_OBJECT_ASYNC': 0x4c129c0,
  'VI_CREATE_WORLD_ITEM_ASYNC': 0x4a803b0,
};

const KNOWN_WRAPPERS = {
  ped: 0x18247,
  object: 0x1be38,
  vehicle_init_block: 0xd151, // native.func_00D151 — fills the 96-byte vehicle block
};

function parseArgs() {
  const a = process.argv[2];
  if (a) return path.resolve(a);
  const candidates = [
    // tools/ is under scripthook-vi/; package lives next to that tree under GTA/
    path.resolve(__dirname, '../../xcl-dev/retail-runs/package-1.0.2.1/shvi/native_census.tsv'),
    'C:/gta/xcl-dev/retail-runs/package-1.0.2.1/shvi/native_census.tsv',
    path.resolve(process.cwd(), 'native_census.tsv'),
  ];
  for (const c of candidates) if (fs.existsSync(c)) return c;
  return candidates[0];
}

function nameForRva(rva) {
  for (const [n, r] of Object.entries(HANDLERS)) {
    if ((rva >>> 0) === (r >>> 0)) return n;
  }
  return null;
}

function main() {
  const file = parseArgs();
  if (!fs.existsSync(file)) {
    console.error(`Missing census TSV: ${file}`);
    console.error('Enable it: create <game>\\shvi\\native_census.on, launch once with SHVI loaded,');
    console.error('then re-run this script on the written native_census.tsv.');
    process.exit(2);
  }

  const lines = fs.readFileSync(file, 'utf8').split(/\r?\n/);
  /** @type {{prog:number,site:number,rva:number,argc:number,retc:number,id:string}[]} */
  const rows = [];
  for (const line of lines) {
    if (!line || line.startsWith('#')) continue;
    const p = line.split('\t');
    if (p.length < 5) continue;
    rows.push({
      prog: parseInt(p[0], 16),
      site: parseInt(p[1], 16),
      rva: parseInt(p[2], 16),
      argc: parseInt(p[3], 10),
      retc: parseInt(p[4], 10),
      id: (p[5] || '').replace(/^\?/, ''),
    });
  }

  const inNative = rows.filter((r) => r.prog === NATIVE_MODULE);
  console.log(`census: ${rows.length} call sites, ${inNative.length} inside native (0x${NATIVE_MODULE.toString(16)})`);
  console.log(`known wrappers: ped=0x${KNOWN_WRAPPERS.ped.toString(16)} object=0x${KNOWN_WRAPPERS.object.toString(16)} init=0x${KNOWN_WRAPPERS.vehicle_init_block.toString(16)}`);
  console.log('');

  const wantRvas = new Set(Object.values(HANDLERS));

  const interesting = inNative
    .filter((r) => wantRvas.has(r.rva >>> 0))
    .sort((a, b) => a.site - b.site || a.rva - b.rva);

  if (!interesting.length) {
    console.log('No CREATE_*_ASYNC calls found in native module.');
    console.log('Either census did not cover program 0x48391B87, or handler RVAs differ.');
    // show nearby RVAs for debugging
    const byRva = new Map();
    for (const r of inNative) byRva.set(r.rva, (byRva.get(r.rva) || 0) + 1);
    const top = [...byRva.entries()].sort((a, b) => b[1] - a[1]).slice(0, 20);
    console.log('Top native-module handler RVAs:');
    for (const [rva, n] of top) console.log(`  0x${rva.toString(16)}  x${n}`);
    process.exit(1);
  }

  console.log('CREATE_*_ASYNC call sites in module native (code offset = site):');
  for (const r of interesting) {
    const name = nameForRva(r.rva) || `handler_0x${r.rva.toString(16)}`;
    const nearPed = Math.abs(r.site - KNOWN_WRAPPERS.ped);
    const nearObj = Math.abs(r.site - KNOWN_WRAPPERS.object);
    const nearInit = Math.abs(r.site - KNOWN_WRAPPERS.vehicle_init_block);
    console.log(
      `  site 0x${r.site.toString(16).padStart(5, '0')}  ${name.padEnd(28)} argc=${r.argc} retc=${r.retc}` +
        `  Δped=${nearPed} Δobj=${nearObj} Δinit=${nearInit}`,
    );
  }

  const veh = interesting.filter((r) => (r.rva >>> 0) === HANDLERS.VI_CREATE_VEHICLE_ASYNC);
  console.log('');
  if (!veh.length) {
    console.log('No VI_CREATE_VEHICLE_ASYNC sites in native — wrapper may live in another program.');
    console.log('Searching all programs for vehicle async…');
    const allVeh = rows.filter((r) => (r.rva >>> 0) === HANDLERS.VI_CREATE_VEHICLE_ASYNC);
    for (const r of allVeh.slice(0, 40)) {
      console.log(`  prog 0x${r.prog.toString(16)} site 0x${r.site.toString(16)} argc=${r.argc}`);
    }
    console.log(`  … ${allVeh.length} total`);
  } else {
    console.log('Vehicle-wrapper candidates (function entry is at or below the call site):');
    for (const r of veh) {
      // Heuristic: wrapper entry is often the nearest round-ish offset below the call,
      // and for ped/object the documented entry is exactly where the function starts.
      // Emit the call site and a suggested probe window back 0x200 bytes.
      const lo = Math.max(0, r.site - 0x200);
      console.log(
        `  probe script_function_call(0x48391B87, offset) for offset in [0x${lo.toString(16)}, 0x${r.site.toString(16)}]` +
          `  (call at 0x${r.site.toString(16)}, argc=${r.argc})`,
      );
      console.log(`  next: IDA/script dump — find the function that contains site 0x${r.site.toString(16)} and calls func_00D151 then CREATE_VEHICLE_ASYNC`);
    }
  }
}

main();
