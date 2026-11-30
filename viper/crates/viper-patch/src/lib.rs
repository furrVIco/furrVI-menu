//! `viper-patch`: links a VIper mod into the user's own copy of the game executable.
//!
//! [`patch`] does, in order:
//! 1. Checks the executable is the supported build: headers, the signature bytes at every game
//!    address the runtime uses, and the vtable slots it calls through ([`viper_layout::Build`]).
//!    Any mismatch is a refusal, never a guess.
//! 2. Finds the game's own import slot for every OS/CRT function the runtime borrows.
//! 3. Maps the mod DLL (no imports, no TLS, no entry point) into a new `.viper` section after the
//!    image and applies its relocations for the game's preferred base.
//! 4. Fills the mod's link block: game base, where the hooked code continues, import slots, config.
//! 5. Rebuilds the base relocation table (the game's, the mod's and the link block's pointers) and
//!    the exception table (the game's plus the mod's, rebased) inside `.viper`, so ASLR and stack
//!    unwinding keep working.
//! 6. Hooks the build's input dispatch site (the game's cheat-input handler) with the mod's hook
//!    entry: either by retargeting a `call`/`jmp rel32`, or by moving the function's first
//!    instructions into a trampoline and writing a `jmp` to the hook entry in their place. Either
//!    way the hook entry runs first and the game code runs unchanged after it.
//! 7. Recomputes the PE checksum and re-reads its own output to check it.
//!
//! The input is never modified; the result is a new file.

pub mod ab;
pub mod cli;
pub mod easy;
pub mod fetch;
pub mod find;
pub mod mods;
pub mod owner;
pub mod pe;
pub mod prompt;
pub mod registry;
pub mod signed;
pub mod store;
pub mod update;

use std::collections::BTreeSet;

use pe::{align_up, dir, fail, hex, put_u16, put_u32, put_u64, u32_at, u64_at, Error, Pe, Result};
use viper_layout::{
    link_offsets as lo, Build, HookKind, Image, Mismatch, ABI_VERSION, CONFIG_SIZE, GATE_EXPORT, HOOK_EXPORT, IMPORTS, LINK_EXPORT, LINK_MAGIC,
    SECTION_NAME,
};
use viper_rt::config::{Config, Settings, SECTION_KEYS};
use viper_rt::keys::parse_binding;

/// Read, write, execute; initialized data; code.
const SECTION_FLAGS: u32 = 0xE000_0060;

/// One mod to link: its DLL, a name for messages, and the settings to embed for it.
#[derive(Debug, Clone)]
pub struct ModInput<'a> {
    pub name: String,
    pub dll: &'a [u8],
    pub config: String,
}

/// Where [`patch_mods`] put one mod.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkedMod {
    pub name: String,
    pub rva: u32,
    pub size: u32,
    pub hook_entry: u32,
}

/// What [`patch`] did.
#[derive(Debug, Clone, Default)]
pub struct Report {
    pub section_rva: u32,
    pub section_size: u32,
    /// Size of the first mod's image.
    pub mod_size: u32,
    /// Every mod, in chain order: the hook reaches the first, each continues into the next, the
    /// last continues into the game.
    pub mods: Vec<LinkedMod>,
    pub hook_site: u32,
    pub hook_entry: u32,
    pub hook_resume: u32,
    /// For a prologue hook: the trampoline.
    pub trampoline: Option<Trampoline>,
    pub relocs_added: usize,
    pub unwind_entries_added: usize,
    pub handlers_stripped: usize,
    /// `(dll, function, IAT slot RVA)` for each borrowed import.
    pub imports: Vec<(String, String, u32)>,
    /// The entry-point stub, when a mod has a launcher gate.
    pub gate: Option<GateStub>,
}

/// Length of the gate stub's code: `push rcx; push rdx; sub rsp,0x28; call gate; add rsp,0x28;
/// pop rdx; pop rcx; jmp entry`.
pub const GATE_STUB_LEN: u32 = 22;

/// The stub the game's entry point was moved to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GateStub {
    /// The stub, now the entry point.
    pub rva: u32,
    /// The mod's gate it calls.
    pub gate: u32,
    /// The original entry point it continues at.
    pub entry: u32,
}

/// The relocated instructions of a prologue hook, followed by a `jmp rel32` back into the function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Trampoline {
    pub rva: u32,
    /// How many bytes were relocated.
    pub relocated: u8,
    /// Whether the hooked function's unwind data was registered for the trampoline.
    pub unwind: bool,
}

/// The mapped file, as [`viper_layout::Image`] for signature checks.
struct FileImage<'a> {
    pe: &'a Pe,
    bytes: &'a [u8],
}

impl Image for FileImage<'_> {
    fn read(&self, rva: u32, len: usize) -> Option<&[u8]> {
        self.pe.bytes(self.bytes, rva, len).ok()
    }
}

fn describe(m: Mismatch, build: &Build, img: &FileImage<'_>) -> String {
    match m {
        Mismatch::Timestamp { found } => format!(
            "unsupported game build: timestamp {found:#010x} (supported: {}, timestamp {:#010x})",
            build.name, build.timestamp
        ),
        Mismatch::SizeOfImage { found } => format!(
            "unsupported game build: image size {found:#x} (supported: {}, image size {:#x})",
            build.name, build.size_of_image
        ),
        Mismatch::ImageBase { found } => format!("unexpected image base {found:#x} (expected {:#x})", build.preferred_base),
        Mismatch::Site(s) => {
            let found = img
                .read(s.rva, s.bytes.len())
                .map(hex)
                .unwrap_or_else(|| "nothing (not in the file)".into());
            format!(
                "{} at RVA {:#x}: expected {}, found {found} (a different or modified game build?)",
                s.name,
                s.rva,
                hex(s.bytes)
            )
        }
        Mismatch::VtableSlot { slot, found } => format!(
            "vtable {:#x} +{:#x} ({}) holds {found:#x}, expected {:#x}",
            slot.vtable,
            slot.slot,
            slot.name,
            build.preferred_base + slot.target as u64
        ),
        Mismatch::HookShape(s) => format!("{} at RVA {:#x} is not a `call`/`jmp rel32`", s.name, s.rva),
    }
}

/// Checks that `exe` is `build` and that every known site matches. Returns the parsed headers.
pub fn check_game(exe: &[u8], build: &Build) -> Result<Pe> {
    let pe = Pe::parse(exe)?;
    if pe.machine != pe::MACHINE_AMD64 {
        return fail("not an x86-64 executable");
    }
    if pe.sections.iter().any(|s| s.name == SECTION_NAME) {
        return fail("this executable is already patched (it has a .viper section); patch your original copy instead");
    }
    let img = FileImage { pe: &pe, bytes: exe };
    build
        .check_headers(pe.timestamp, pe.size_of_image, pe.image_base)
        .map_err(|m| Error(describe(m, build, &img)))?;
    if pe.dir(exe, dir::SECURITY)?.0 != 0 {
        return fail("the executable carries a signature block; this build is expected without one");
    }
    build.verify(&img).map_err(|m| Error(describe(m, build, &img)))?;
    check_optional_imports(&pe, exe, viper_layout::game::optional_imports(build.timestamp))?;
    Ok(pe)
}

/// Checks that each optional import slot the runtime reads is the import it names.
pub fn check_optional_imports(pe: &Pe, exe: &[u8], slots: &[viper_layout::ImportSlot]) -> Result<()> {
    if slots.is_empty() {
        return Ok(());
    }
    let all = pe.imports(exe)?;
    for s in slots {
        let found = all.iter().find(|(_, _, rva)| *rva == s.rva);
        match found {
            Some((d, n, _)) if d.eq_ignore_ascii_case(s.dll) && n == s.name => {}
            Some((d, n, _)) => return fail(format!("import slot {:#x} is {d}!{n}, not {}!{} as VIper expects", s.rva, s.dll, s.name)),
            None => return fail(format!("import slot {:#x} ({}!{}) is not in the game's import table", s.rva, s.dll, s.name)),
        }
    }
    Ok(())
}

/// The game's IAT slot RVA for each of [`IMPORTS`], in order.
pub fn resolve_imports(pe: &Pe, exe: &[u8]) -> Result<Vec<(String, String, u32)>> {
    let all = pe.imports(exe)?;
    IMPORTS
        .iter()
        .map(|(dll, f)| {
            let hits: Vec<_> = all.iter().filter(|(d, n, _)| d.eq_ignore_ascii_case(dll) && n == f).collect();
            match hits.as_slice() {
                [one] => Ok((*one).clone()),
                [] => fail(format!("the game does not import {dll}!{f}, which the runtime needs")),
                _ => fail(format!("the game imports {dll}!{f} more than once")),
            }
        })
        .collect()
}

/// A mod DLL, mapped.
struct ModImage {
    pe: Pe,
    image: Vec<u8>,
    relocs: Vec<(u32, u16)>,
    link_rva: u32,
    hook_rva: u32,
    /// The launcher gate, if the mod has one (mods built before it existed don't).
    gate_rva: Option<u32>,
    pdata: (u32, u32),
}

fn load_mod(dll: &[u8]) -> Result<ModImage> {
    let pe = Pe::parse(dll).map_err(|e| Error(format!("mod: {e}")))?;
    if pe.machine != pe::MACHINE_AMD64 {
        return fail("mod: not an x86-64 DLL (build it for x86_64-pc-windows-msvc)");
    }
    if pe.entry != 0 {
        return fail("mod: has an entry point (link it with /NOENTRY; see the example mod's .cargo/config.toml)");
    }
    if !pe.imports(dll)?.is_empty() {
        return fail("mod: imports functions from other DLLs; a VIper mod reaches the OS only through the runtime");
    }
    if pe.dir(dll, dir::TLS)?.0 != 0 {
        return fail("mod: uses thread-local storage, which a section of another image can't have");
    }
    let exports = pe.exports(dll)?;
    let export = |n: &str| {
        exports
            .iter()
            .find(|(e, _)| e == n)
            .map(|(_, r)| *r)
            .ok_or_else(|| Error(format!("mod: no `{n}` export (is `viper::register!` used?)")))
    };
    let link_rva = export(LINK_EXPORT)?;
    let hook_rva = export(HOOK_EXPORT)?;
    let gate_rva = exports.iter().find(|(e, _)| e == GATE_EXPORT).map(|(_, r)| *r);
    let image = pe.map(dll)?;
    if u64_at(&image, link_rva as usize + lo::MAGIC)? != LINK_MAGIC {
        return fail("mod: its link block has the wrong magic");
    }
    if u32_at(&image, link_rva as usize + lo::ABI)? != ABI_VERSION {
        return fail("mod: built against a different VIper version than this patcher (link ABI differs)");
    }
    if link_rva as usize + lo::SIZE > image.len() {
        return fail("mod: link block runs past the image");
    }
    let relocs = pe.relocs(dll)?;
    let pdata = pe.dir(dll, dir::EXCEPTION)?;
    Ok(ModImage {
        pe,
        image,
        relocs,
        link_rva,
        hook_rva,
        gate_rva,
        pdata,
    })
}

/// Rebases the unwind info at `u` (mod RVA) in place: strips language handlers (mods are
/// `panic = "abort"`, so there is nothing to run while unwinding through them) and rebases chained
/// entries.
fn fix_unwind(img: &mut [u8], u: u32, delta: u32, seen: &mut BTreeSet<u32>, stripped: &mut usize) -> Result<()> {
    if !seen.insert(u) {
        return Ok(());
    }
    let o = u as usize;
    let head = *img.get(o).ok_or_else(|| Error(format!("mod: unwind info {u:#x} out of range")))?;
    let (version, flags) = (head & 7, head >> 3);
    if !(1..=2).contains(&version) {
        return fail(format!("mod: unwind info {u:#x} has version {version}"));
    }
    let codes = *img.get(o + 2).ok_or_else(|| Error("mod: truncated unwind info".into()))? as usize;
    if flags & 0x3 != 0 {
        img[o] = head & !(0x3 << 3);
        *stripped += 1;
    }
    if flags & 0x4 != 0 {
        let c = o + 4 + 2 * (codes + (codes & 1));
        let chained = u32_at(img, c + 8)?;
        for k in 0..3 {
            let v = u32_at(img, c + 4 * k)?;
            put_u32(img, c + 4 * k, v + delta);
        }
        fix_unwind(img, chained, delta, seen, stripped)?;
    }
    Ok(())
}

/// The unwind info RVA of the game function starting at `begin`, from its exception table.
fn function_unwind(pe: &Pe, exe: &[u8], rva: u32, size: u32, begin: u32) -> Result<Option<u32>> {
    if size == 0 {
        return Ok(None);
    }
    let t = pe.bytes(exe, rva, size as usize)?;
    // The table is sorted by begin address.
    let (mut lo_i, mut hi_i) = (0usize, size as usize / 12);
    while lo_i < hi_i {
        let mid = (lo_i + hi_i) / 2;
        let b = u32_at(t, 12 * mid)?;
        if b == begin {
            return Ok(Some(u32_at(t, 12 * mid + 8)?));
        }
        if b < begin {
            lo_i = mid + 1;
        } else {
            hi_i = mid;
        }
    }
    Ok(None)
}

/// Produces the patched executable: `exe` with `mod_dll` linked in and `config` (viper.toml text)
/// embedded.
pub fn patch(exe: &[u8], mod_dll: &[u8], config: &str, build: &Build) -> Result<(Vec<u8>, Report)> {
    patch_mods(
        exe,
        &[ModInput {
            name: "mod".into(),
            dll: mod_dll,
            config: config.into(),
        }],
        build,
    )
}

/// Most mods one executable can carry.
pub const MAX_MODS: usize = 64;

/// Produces the patched executable with every mod in `mods` linked in, in that order. The hook
/// runs the first mod's hook entry; each mod continues into the next one's, and the last into the
/// game code, so every mod sees every call.
pub fn patch_mods(exe: &[u8], mods: &[ModInput<'_>], build: &Build) -> Result<(Vec<u8>, Report)> {
    if mods.is_empty() {
        return fail("no mod to link");
    }
    if mods.len() > MAX_MODS {
        return fail(format!("{} mods; at most {MAX_MODS} can be linked", mods.len()));
    }
    let pe = check_game(exe, build)?;
    if !build.input_dispatch.is_known() {
        return fail(format!(
            "the input dispatch site for {} is not identified yet ({} in viper-layout), so nothing would run the mod; patching stays disabled until it is",
            build.name, build.input_dispatch.site.name
        ));
    }
    let imports = resolve_imports(&pe, exe)?;
    let mut loaded = Vec::with_capacity(mods.len());
    for input in mods {
        let named = |e: Error| {
            if mods.len() > 1 {
                Error(format!("{}: {}", input.name, e.0))
            } else {
                e
            }
        };
        let m = load_mod(input.dll).map_err(named)?;
        if input.config.len() >= CONFIG_SIZE {
            return Err(named(Error(format!(
                "the config is {} bytes; at most {} fit",
                input.config.len(),
                CONFIG_SIZE - 1
            ))));
        }
        if input.config.as_bytes().contains(&0) {
            return Err(named(Error("the config contains a NUL byte".into())));
        }
        loaded.push(m);
    }

    // Where the new section goes: right after the image.
    let last_end = pe
        .sections
        .iter()
        .map(|s| s.virtual_address + align_up(s.virtual_size.max(s.raw_size), pe.section_alignment))
        .max()
        .unwrap_or(0);
    let s_rva = align_up(pe.size_of_image.max(last_end), pe.section_alignment);
    let base = build.preferred_base;
    let mut new_relocs: Vec<u32> = Vec::new();

    // Each mod at its own page-aligned offset in the section, in order.
    let mut offsets = Vec::with_capacity(loaded.len());
    let mut end = 0usize;
    for m in &loaded {
        let off = end.next_multiple_of(pe.section_alignment as usize);
        offsets.push(off);
        end = off + m.image.len();
    }
    let entries: Vec<u32> = loaded.iter().zip(&offsets).map(|(m, &o)| s_rva + o as u32 + m.hook_rva).collect();

    // The hook. A branch: its original target becomes the resume address. A prologue: the
    // relocated instructions go into a trampoline right after the mod images, which becomes the
    // resume address.
    let hook = build.input_dispatch;
    let site = hook.site.rva;
    let site_off = pe.offset(site)?;
    let entry = entries[0];
    let tramp_off = end.next_multiple_of(16);
    let (resume, trampoline) = match hook.kind {
        HookKind::Branch => {
            let rel = i32::from_le_bytes(exe[site_off + 1..site_off + 5].try_into().unwrap());
            ((site as i64 + 5 + rel as i64) as u32, None)
        }
        HookKind::Prologue { len } => {
            let len = len as usize;
            let tramp_rva = s_rva + tramp_off as u32;
            let mut t = exe[site_off..site_off + len].to_vec();
            let back = (site as i64 + len as i64) - (tramp_rva as i64 + len as i64 + 5);
            t.push(0xE9);
            t.extend_from_slice(
                &i32::try_from(back)
                    .map_err(|_| Error("the trampoline is out of rel32 range".into()))?
                    .to_le_bytes(),
            );
            (tramp_rva, Some(t))
        }
    };

    let (g_pdata_rva, g_pdata_size) = pe.dir(exe, dir::EXCEPTION)?;
    let mut pdata = if g_pdata_size > 0 {
        pe.bytes(exe, g_pdata_rva, g_pdata_size as usize)?.to_vec()
    } else {
        Vec::new()
    };
    let (mut unwind_added, mut stripped) = (0usize, 0usize);
    let count = loaded.len() as u32;
    for (k, m) in loaded.iter_mut().enumerate() {
        let m_rva = s_rva + offsets[k] as u32;
        // Relocate the mod for its new home.
        let delta = (base + m_rva as u64).wrapping_sub(m.pe.image_base);
        for &(r, ty) in &m.relocs {
            match ty {
                pe::REL_ABSOLUTE => {}
                pe::REL_DIR64 => {
                    let v = u64_at(&m.image, r as usize)?;
                    put_u64(&mut m.image, r as usize, v.wrapping_add(delta));
                    new_relocs.push(m_rva + r);
                }
                t => return fail(format!("{}: unsupported relocation type {t} at {r:#x}", mods[k].name)),
            }
        }

        // Fill the link block. Each mod continues into the next; the last into the game.
        let next = entries.get(k + 1).copied().unwrap_or(resume);
        let l = m.link_rva as usize;
        put_u32(&mut m.image, l + lo::LINKED, 1);
        for (field, value) in [(lo::GAME_BASE, base), (lo::HOOK_RESUME, base + next as u64)] {
            put_u64(&mut m.image, l + field, value);
            new_relocs.push(m_rva + (l + field) as u32);
        }
        put_u32(&mut m.image, l + lo::PAYLOAD_RVA, m_rva);
        put_u32(&mut m.image, l + lo::PAYLOAD_SIZE, m.pe.size_of_image);
        put_u32(&mut m.image, l + lo::GAME_TIMESTAMP, pe.timestamp);
        put_u32(&mut m.image, l + lo::MODS, k as u32 | (count << 16));
        for (i, (_, _, slot)) in imports.iter().enumerate() {
            let at = l + lo::IMPORTS + 8 * i;
            put_u64(&mut m.image, at, base + *slot as u64);
            new_relocs.push(m_rva + at as u32);
        }
        let config = &mods[k].config;
        let cfg = &mut m.image[l + lo::CONFIG..l + lo::CONFIG + CONFIG_SIZE];
        cfg.fill(0);
        cfg[..config.len()].copy_from_slice(config.as_bytes());

        // Exception table: the game's entries, then each mod's (all at higher RVAs, and the mods
        // in ascending order, so still sorted).
        let mut functions = Vec::new();
        for i in 0..(m.pdata.1 / 12) as usize {
            let e = m.pdata.0 as usize + 12 * i;
            let f = (u32_at(&m.image, e)?, u32_at(&m.image, e + 4)?, u32_at(&m.image, e + 8)?);
            if f.0 != 0 || f.1 != 0 {
                functions.push(f);
            }
        }
        functions.sort_unstable();
        let mut seen = BTreeSet::new();
        for &(begin, end, unwind) in &functions {
            fix_unwind(&mut m.image, unwind, m_rva, &mut seen, &mut stripped)?;
            for v in [begin, end, unwind] {
                pdata.extend_from_slice(&(v + m_rva).to_le_bytes());
            }
        }
        unwind_added += functions.len();
    }
    // The trampoline runs the hooked function's own prologue at the same offsets, so the function's
    // unwind data describes it exactly (when its prologue fits in the relocated bytes). It sits after
    // the mod images, so its entry keeps the table sorted.
    let mut tramp_unwind = false;
    if let Some(t) = &trampoline {
        if let Some(u) = function_unwind(&pe, exe, g_pdata_rva, g_pdata_size, site)? {
            let prolog = pe.bytes(exe, u + 1, 1)?[0] as usize;
            if prolog <= t.len() - 5 {
                for v in [resume, resume + t.len() as u32, u] {
                    pdata.extend_from_slice(&v.to_le_bytes());
                }
                tramp_unwind = true;
            }
        }
    }

    // The gate stub: the game's entry point calls the first mod's gate once, then continues at the
    // original entry. It keeps rcx and rdx (what a loader may pass an entry point) and the stack
    // alignment, and has unwind data of its own.
    let tramp_end = tramp_off + trampoline.as_ref().map_or(0, Vec::len);
    let gate = loaded
        .iter()
        .zip(&offsets)
        .find_map(|(m, &o)| m.gate_rva.map(|g| s_rva + o as u32 + g))
        .map(|target| {
            let at = tramp_end.next_multiple_of(16) as u32;
            let stub_rva = s_rva + at;
            let rel = |from_end: u32, to: u32| (to as i64 - (stub_rva + from_end) as i64) as i32;
            let mut b = vec![0x51, 0x52, 0x48, 0x83, 0xEC, 0x28, 0xE8];
            b.extend_from_slice(&rel(11, target).to_le_bytes());
            b.extend_from_slice(&[0x48, 0x83, 0xC4, 0x28, 0x5A, 0x59, 0xE9]);
            b.extend_from_slice(&rel(22, pe.entry).to_le_bytes());
            debug_assert_eq!(b.len(), GATE_STUB_LEN as usize);
            b.resize(24, 0xCC);
            // UNWIND_INFO v1: prologue 6 bytes, 3 codes (sub rsp,0x28 at 6; push rdx at 2; push rcx at 1).
            b.extend_from_slice(&[0x01, 0x06, 0x03, 0x00, 0x06, 0x42, 0x02, 0x20, 0x01, 0x10, 0x00, 0x00]);
            for v in [stub_rva, stub_rva + GATE_STUB_LEN, stub_rva + 24] {
                pdata.extend_from_slice(&v.to_le_bytes());
            }
            (at as usize, b, GateStub { rva: stub_rva, gate: target, entry: pe.entry })
        });

    // Section contents: mod image | trampoline | gate stub | exception table | relocation table.
    let mut sec = Vec::with_capacity(tramp_off + 0x1000);
    for (m, &o) in loaded.iter().zip(&offsets) {
        sec.resize(o, 0);
        sec.extend_from_slice(&m.image);
    }
    sec.resize(tramp_off, 0);
    if let Some(t) = &trampoline {
        sec.extend_from_slice(t);
    }
    if let Some((at, b, _)) = &gate {
        sec.resize(*at, 0);
        sec.extend_from_slice(b);
    }
    sec.resize(sec.len().next_multiple_of(16), 0);
    let pdata_off = sec.len() as u32;
    sec.extend_from_slice(&pdata);
    sec.resize(sec.len().next_multiple_of(4), 0);
    let reloc_off = sec.len() as u32;
    let (g_reloc_rva, g_reloc_size) = pe.dir(exe, dir::BASERELOC)?;
    if g_reloc_size > 0 {
        sec.extend_from_slice(pe.bytes(exe, g_reloc_rva, g_reloc_size as usize)?);
    }
    let ours = pe::encode_relocs(new_relocs.clone());
    sec.extend_from_slice(&ours);
    let reloc_size = g_reloc_size + ours.len() as u32;

    // The new section header must fit in the header space, which must be unused there.
    let n = pe.sections.len();
    let hdr = pe.section_table + 40 * n;
    let first_raw = pe
        .sections
        .iter()
        .map(|s| s.raw_offset)
        .filter(|&r| r != 0)
        .min()
        .unwrap_or(pe.size_of_headers);
    if hdr + 40 > pe.size_of_headers.min(first_raw) as usize {
        return fail("no room for another section header");
    }
    if exe[hdr..hdr + 40].iter().any(|&b| b != 0) {
        return fail("the space after the section table is not empty");
    }

    let raw_ptr = align_up(exe.len() as u32, pe.file_alignment);
    let raw_size = align_up(sec.len() as u32, pe.file_alignment);
    let mut out = exe.to_vec();
    out.resize(raw_ptr as usize, 0);
    out.extend_from_slice(&sec);
    out.resize((raw_ptr + raw_size) as usize, 0);

    let h = &mut out[hdr..hdr + 40];
    h[..8].copy_from_slice(&SECTION_NAME);
    put_u32(h, 8, sec.len() as u32);
    put_u32(h, 12, s_rva);
    put_u32(h, 16, raw_size);
    put_u32(h, 20, raw_ptr);
    put_u32(h, 36, SECTION_FLAGS);
    put_u16(&mut out, pe.nt + 6, (n + 1) as u16);
    put_u32(&mut out, pe.opt + 56, s_rva + align_up(sec.len() as u32, pe.section_alignment));
    for field in [4, 8] {
        // SizeOfCode, SizeOfInitializedData
        let v = u32_at(&out, pe.opt + field)?;
        put_u32(&mut out, pe.opt + field, v.wrapping_add(raw_size));
    }
    let d = pe.dir_entry(dir::EXCEPTION);
    put_u32(&mut out, d, s_rva + pdata_off);
    put_u32(&mut out, d + 4, pdata.len() as u32);
    let d = pe.dir_entry(dir::BASERELOC);
    put_u32(&mut out, d, s_rva + reloc_off);
    put_u32(&mut out, d + 4, reloc_size);

    // Point the site at the hook entry: a branch keeps its opcode and gets a new rel32; a prologue
    // becomes `jmp rel32` with the rest of the relocated bytes filled with `int3` (never reached:
    // the trampoline jumps back past them).
    let rel = i32::try_from(entry as i64 - (site as i64 + 5)).map_err(|_| Error("the hook entry is out of rel32 range".into()))?;
    if let HookKind::Prologue { len } = hook.kind {
        out[site_off] = 0xE9;
        out[site_off + 5..site_off + len as usize].fill(0xCC);
    }
    out[site_off + 1..site_off + 5].copy_from_slice(&rel.to_le_bytes());

    if let Some((_, _, g)) = &gate {
        put_u32(&mut out, pe.opt + 16, g.rva); // AddressOfEntryPoint
    }

    let ck = pe.opt + 64;
    let sum = pe::checksum(&out, ck);
    put_u32(&mut out, ck, sum);

    let report = Report {
        section_rva: s_rva,
        section_size: sec.len() as u32,
        mod_size: loaded[0].pe.size_of_image,
        mods: loaded
            .iter()
            .zip(&offsets)
            .zip(mods)
            .zip(&entries)
            .map(|(((m, &o), input), &e)| LinkedMod {
                name: input.name.clone(),
                rva: s_rva + o as u32,
                size: m.pe.size_of_image,
                hook_entry: e,
            })
            .collect(),
        hook_site: site,
        hook_entry: entry,
        hook_resume: resume,
        trampoline: trampoline.map(|t| Trampoline {
            rva: resume,
            relocated: (t.len() - 5) as u8,
            unwind: tramp_unwind,
        }),
        relocs_added: new_relocs.len(),
        unwind_entries_added: unwind_added + tramp_unwind as usize + gate.is_some() as usize,
        handlers_stripped: stripped,
        imports,
        gate: gate.map(|(_, _, g)| g),
    };
    verify(&out, &report)?;
    Ok((out, report))
}

/// Re-reads a patched image and checks what [`patch`] promised.
pub fn verify(out: &[u8], r: &Report) -> Result<()> {
    let pe = Pe::parse(out).map_err(|e| Error(format!("output does not parse: {e}")))?;
    let s = pe
        .sections
        .iter()
        .find(|s| s.name == SECTION_NAME)
        .ok_or_else(|| Error("output has no .viper section".into()))?;
    if s.virtual_address != r.section_rva || pe.size_of_image < s.virtual_address + s.virtual_size {
        return fail("output: the .viper section is not where expected");
    }
    let site = pe.bytes(out, r.hook_site, 5)?;
    let rel = i32::from_le_bytes(site[1..5].try_into().unwrap());
    if !matches!(site[0], 0xE8 | 0xE9) || (r.hook_site as i64 + 5 + rel as i64) as u32 != r.hook_entry {
        return fail("output: the dispatch site does not reach the hook entry");
    }
    if let Some(t) = r.trampoline {
        let j = pe.bytes(out, t.rva + t.relocated as u32, 5)?;
        let back = (t.rva as i64 + t.relocated as i64 + 5 + i32::from_le_bytes(j[1..5].try_into().unwrap()) as i64) as u32;
        if j[0] != 0xE9 || back != r.hook_site + t.relocated as u32 || r.hook_resume != t.rva {
            return fail("output: the trampoline does not lead back into the hooked function");
        }
    }
    if let Some(g) = r.gate {
        let b = pe.bytes(out, g.rva, GATE_STUB_LEN as usize)?;
        let call = (g.rva as i64 + 11 + i32::from_le_bytes(b[7..11].try_into().unwrap()) as i64) as u32;
        let jmp = (g.rva as i64 + 22 + i32::from_le_bytes(b[18..22].try_into().unwrap()) as i64) as u32;
        if pe.entry != g.rva || b[6] != 0xE8 || b[17] != 0xE9 || call != g.gate || jmp != g.entry {
            return fail("output: the entry point does not run the gate stub");
        }
    }
    let relocs = pe.relocs(out)?;
    if relocs.iter().any(|&(_, t)| t != pe::REL_ABSOLUTE && t != pe::REL_DIR64) {
        return fail("output: unexpected relocation type");
    }
    let ours = relocs.iter().filter(|&&(rva, t)| t == pe::REL_DIR64 && s.contains(rva)).count();
    if ours != r.relocs_added {
        return fail(format!("output: {ours} relocations point into .viper, expected {}", r.relocs_added));
    }
    let (prva, psize) = pe.dir(out, dir::EXCEPTION)?;
    let pd = pe.bytes(out, prva, psize as usize)?;
    let mut last_end = 0u32;
    for k in 0..(psize / 12) as usize {
        let (b, e) = (u32_at(pd, 12 * k)?, u32_at(pd, 12 * k + 4)?);
        if b < last_end || e < b {
            return fail(format!("output: exception table out of order at entry {k}"));
        }
        last_end = e;
    }
    if pe::checksum(out, pe.opt + 64) != u32_at(out, pe.opt + 64)? {
        return fail("output: checksum mismatch");
    }
    let info = inspect(out)?;
    if info.imports.len() != IMPORTS.len() || info.hook_resume != r.hook_resume {
        return fail("output: the link block is incomplete");
    }
    if info.mods.len() != r.mods.len() {
        return fail(format!("output: {} link blocks, expected {}", info.mods.len(), r.mods.len()));
    }
    for (k, (got, want)) in info.mods.iter().zip(&r.mods).enumerate() {
        let next = r.mods.get(k + 1).map_or(r.hook_resume, |n| n.hook_entry);
        if got.rva != want.rva || got.hook_resume != next || got.slot != (k as u16, r.mods.len() as u16) {
            return fail(format!("output: mod {k} ({}) is not chained as expected", want.name));
        }
    }
    Ok(())
}

/// One linked mod in a patched executable.
#[derive(Debug, Clone)]
pub struct ModInfo {
    pub rva: u32,
    pub size: u32,
    /// Where it continues: the next mod's hook entry, or the game code.
    pub hook_resume: u32,
    /// `(index, count)`.
    pub slot: (u16, u16),
    pub config: String,
}

/// What a patched executable carries.
#[derive(Debug, Clone)]
pub struct Info {
    pub section_rva: u32,
    /// The first mod.
    pub mod_rva: u32,
    pub mod_size: u32,
    pub game_timestamp: u32,
    /// Where the last mod continues into the game.
    pub hook_resume: u32,
    /// The first mod's embedded config.
    pub config: String,
    /// Every linked mod, in chain order.
    pub mods: Vec<ModInfo>,
    /// `(dll!function, IAT slot RVA)`.
    pub imports: Vec<(String, u32)>,
}

/// Reads the link block back out of a patched executable.
pub fn inspect(exe: &[u8]) -> Result<Info> {
    let pe = Pe::parse(exe)?;
    let s = pe
        .sections
        .iter()
        .find(|s| s.name == SECTION_NAME)
        .ok_or_else(|| Error("not patched (no .viper section)".into()))?;
    let data = exe
        .get(s.raw_offset as usize..(s.raw_offset + s.raw_size) as usize)
        .ok_or_else(|| Error(".viper runs past the end of the file".into()))?;
    let magic = LINK_MAGIC.to_le_bytes();
    let mut blocks = Vec::new();
    let mut i = 0;
    while i + lo::SIZE <= data.len() {
        if data[i..i + 8] == magic && u32_at(data, i + lo::LINKED)? == 1 {
            blocks.push(i);
            i += lo::SIZE;
        } else {
            i += 8;
        }
    }
    let first = *blocks.first().ok_or_else(|| Error("no filled link block in .viper".into()))?;
    let game_base = u64_at(data, first + lo::GAME_BASE)?;
    let mut imports = Vec::new();
    for (k, (dll, f)) in IMPORTS.iter().enumerate() {
        let va = u64_at(data, first + lo::IMPORTS + 8 * k)?;
        if va == 0 {
            break;
        }
        imports.push((format!("{dll}!{f}"), va.wrapping_sub(game_base) as u32));
    }
    let mods = blocks
        .iter()
        .map(|&l| {
            let cfg = &data[l + lo::CONFIG..l + lo::CONFIG + CONFIG_SIZE];
            let n = cfg.iter().position(|&b| b == 0).unwrap_or(CONFIG_SIZE);
            Ok(ModInfo {
                rva: u32_at(data, l + lo::PAYLOAD_RVA)?,
                size: u32_at(data, l + lo::PAYLOAD_SIZE)?,
                hook_resume: u64_at(data, l + lo::HOOK_RESUME)?.wrapping_sub(game_base) as u32,
                slot: viper_layout::Link::slot(u32_at(data, l + lo::MODS)?),
                config: String::from_utf8_lossy(&cfg[..n]).into_owned(),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Info {
        section_rva: s.virtual_address,
        mod_rva: mods[0].rva,
        mod_size: mods[0].size,
        game_timestamp: u32_at(data, first + lo::GAME_TIMESTAMP)?,
        hook_resume: mods.last().unwrap().hook_resume,
        config: mods[0].config.clone(),
        mods,
        imports,
    })
}

/// Checks config text the way the runtime will read it, and returns it normalized for embedding.
/// Mod-specific checks (which actions exist) happen in the game, where they are logged.
pub fn config_text(cfg: &Config) -> Result<String> {
    let (_, bad) = Settings::from_config(cfg);
    let mut problems = bad;
    for (k, v) in cfg.section(SECTION_KEYS) {
        if let Err(e) = parse_binding(v) {
            problems.push(format!("`keys.{k}` = {v}: {e}"));
        }
    }
    if !problems.is_empty() {
        return fail(format!("config: {}", problems.join("; ")));
    }
    let text = cfg.to_text();
    if text.len() >= CONFIG_SIZE {
        return fail(format!(
            "config: {} bytes; at most {} fit (put the rest in viper.toml next to the game)",
            text.len(),
            CONFIG_SIZE - 1
        ));
    }
    Ok(text)
}
