//! Native RAGE9 ped drawable, geometry, meshlet, shader texture, and skeleton inspection &
//! replacement primitives.
//!
//! Operates directly on GTA VI's native `CPedDrawHandler` -> `CPedRenderData` -> `rmcDrawable`
//! -> `grmModel` -> `grmGeometry` (`grcVertexBuffer`, `grcIndexBuffer`, `MeshletData`) and
//! `grmShaderGroup` structures so external `.glb` models are rendered by RAGE9 itself (with full
//! native skeleton animations, ragdoll, shadows, GI, reflections, and depth occlusion).

use alloc::string::String;
use alloc::vec::Vec;

use viper_rt::engine;
use viper_rt::layout::game::{self as g, native_mesh as nm};
use viper_rt::link::game_addr;

use crate::glb::{self, GlbAsset, NativeMeshPack};
use crate::textures::{RuntimeTexture, TextureDict};
use crate::{Game, Ped};

/// Whether `[addr, addr + len)` is committed, readable memory.
fn safe_readable(addr: usize, len: usize) -> bool {
    if addr < 0x1_0000 || len == 0 {
        return false;
    }
    let Some(end) = addr.checked_add(len) else { return false };
    if end >= 0x0000_7FFF_FFFF_0000 {
        return false;
    }
    let mut p = addr;
    while p < end {
        let Some(r) = viper_rt::sys::query(p) else { return false };
        if !r.readable() {
            return false;
        }
        let rend = r.base.saturating_add(r.size);
        if rend <= p {
            return false;
        }
        p = rend;
    }
    true
}

const MAX_MODELS: usize = 128;
const MAX_GEOMS: usize = 64;

/// The models of a `grmLod`.
fn lod_models(lod: usize) -> Vec<usize> {
    let Some(arr) = ptr(lod + nm::LOD_MODELS) else { return Vec::new() };
    let n = (unsafe { rd::<u16>(lod + nm::LOD_COUNT) } as usize).min(MAX_MODELS);
    (0..n).filter_map(|i| ptr(arr + i * 8)).collect()
}

/// The geometries of a `grmModel`.
fn model_geoms(model: usize) -> Vec<usize> {
    let Some(arr) = ptr(model + nm::MODEL_GEOMS) else { return Vec::new() };
    let n = (unsafe { rd::<u16>(model + nm::MODEL_GEOM_COUNT) } as usize).min(MAX_GEOMS);
    (0..n).filter_map(|i| ptr(arr + i * 8)).collect()
}

/// Reads the pointer at `addr` (`None` unless it is committed, readable memory).
fn ptr(addr: usize) -> Option<usize> {
    if !safe_readable(addr, 8) {
        return None;
    }
    let v = unsafe { rd::<usize>(addr) };
    plausible(v).then_some(v)
}

/// Vertex channel mask of the first LOD0 geometry of `drw` (0 if unreadable).
fn drawable_attr_mask(drw: usize) -> u64 {
    let Some(lod0) = ptr(drw + nm::DRAWABLE_LODS) else { return 0 };
    let Some(&m) = lod_models(lod0).first() else { return 0 };
    let Some(&g) = model_geoms(m).first() else { return 0 };
    let Some(vd) = ptr(g + nm::GEOM_VDECL) else { return 0 };
    if !safe_readable(vd + nm::VDECL_ATTR_MASK, 8) {
        return 0;
    }
    unsafe { rd::<u64>(vd + nm::VDECL_ATTR_MASK) }
}

/// Vertex count of `d`'s LOD0 geometries (0 if unreadable).
fn drawable_lod0_verts(d: usize) -> u32 {
    let Some(lod0) = ptr(d + nm::DRAWABLE_LODS) else { return 0 };
    let mut total = 0u32;
    for m in lod_models(lod0) {
        for g in model_geoms(m) {
            let Some(vb) = ptr(g + nm::GEOM_VB) else { continue };
            if !safe_readable(vb + nm::VB_VERT_COUNT, 4) {
                continue;
            }
            total = total.saturating_add(unsafe { rd::<u32>(vb + nm::VB_VERT_COUNT) });
        }
    }
    total
}

/// Whether `p` structurally looks like an `rmcDrawable` with at least one meshlet geometry.
fn looks_like_drawable(p: usize) -> bool {
    (|| -> Option<()> {
        let sg = ptr(p + nm::DRAWABLE_SHADER_GROUP)?;
        if !safe_readable(sg + nm::SG_COUNT, 2) {
            return None;
        }
        let sc = unsafe { rd::<u16>(sg + nm::SG_COUNT) };
        if sc == 0 || sc > 512 {
            return None;
        }
        ptr(sg + nm::SG_SHADERS)?;
        let lod0 = ptr(p + nm::DRAWABLE_LODS)?;
        let models = ptr(lod0 + nm::LOD_MODELS)?;
        if !safe_readable(lod0 + nm::LOD_COUNT, 2) {
            return None;
        }
        let mc = unsafe { rd::<u16>(lod0 + nm::LOD_COUNT) };
        if mc == 0 || mc as usize > MAX_MODELS * 8 {
            return None;
        }
        let m0 = ptr(models)?;
        let geoms = ptr(m0 + nm::MODEL_GEOMS)?;
        if !safe_readable(m0 + nm::MODEL_GEOM_COUNT, 2) {
            return None;
        }
        let gc = unsafe { rd::<u16>(m0 + nm::MODEL_GEOM_COUNT) };
        if gc == 0 || gc as usize > MAX_GEOMS * 8 {
            return None;
        }
        let g0 = ptr(geoms)?;
        ptr(g0 + nm::GEOM_VB)?;
        ptr(g0 + nm::GEOM_VDECL)?;
        Some(())
    })()
    .is_some()
}
const MAX_PED_COMPONENTS: usize = 64;
const MAX_GROUP_SHADERS: usize = 128;
const STREAMING_REF_FLAG: u32 = 0x20;
const VAR_TYPE_TEXTURE: u8 = 0;

/// Checks whether `p` is a plausible 4-byte-aligned x86_64 user-mode pointer.
#[inline]
pub fn plausible(p: usize) -> bool {
    p >= 0x1_0000 && p < 0x0000_7FFF_FFFF_0000 && (p & 3) == 0
}

#[inline]
unsafe fn rd<T: Copy>(addr: usize) -> T {
    core::ptr::read_unaligned(addr as *const T)
}

#[inline]
unsafe fn wr<T: Copy>(addr: usize, val: T) {
    core::ptr::write_unaligned(addr as *mut T, val);
}

/// 32-bit Jenkins one-at-a-time (JOAAT) hash of `s`, ASCII-lowercased first.
pub const fn joaat_lower(s: &str) -> u32 {
    let bytes = s.as_bytes();
    let mut h: u32 = 0;
    let mut i = 0;
    while i < bytes.len() {
        h = h.wrapping_add(bytes[i].to_ascii_lowercase() as u32);
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
        i += 1;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

// --- Skeleton & DrawHandler Resolution -----------------------------------------------------------

/// Resolves a live ped's `crSkeleton*` via `CPed::GetSkeleton`.
pub fn ped_skeleton(ped: &Ped<'_>) -> usize {
    let Ok(ptr) = ped.entity().live() else {
        return 0;
    };
    if !plausible(ptr) {
        return 0;
    }
    unsafe {
        let f: unsafe extern "C" fn(usize) -> usize =
            core::mem::transmute(game_addr(g::CPED_GET_SKELETON.rva));
        f(ptr)
    }
}

/// Converts a 32-bit lowercase JOAAT GTA VI bone ID into a live skeleton bone index.
pub fn skeleton_bone_index(skel: usize, bone_id: u32) -> Option<i32> {
    if !plausible(skel) {
        return None;
    }
    let mut out = -1i32;
    let ok = unsafe {
        let f: unsafe extern "C" fn(usize, u32, *mut i32) -> u8 =
            core::mem::transmute(game_addr(g::SKEL_CONVERT_BONE_ID_TO_IDX.rva));
        f(skel, bone_id, &mut out)
    };
    (ok != 0 && out >= 0).then_some(out)
}

/// Resolves a live ped's `CPedDrawHandler*` (`*(ped + ENTITY_DRAWABLE)`).
pub fn ped_draw_handler(ped: &Ped<'_>) -> usize {
    let Ok(ped_ptr) = ped.entity().live() else {
        return 0;
    };
    if !plausible(ped_ptr) {
        return 0;
    }
    let dh = rd_chk::<usize>(ped_ptr + g::ENTITY_DRAWABLE).unwrap_or(0);
    if plausible(dh) && safe_readable(dh, 0x200) { dh } else { 0 }
}

/// Returns the distinct, plausible `CPedRenderData*` pointers attached to `dh`
/// (`DH_RENDER_DATA_RENDER` first, then `DH_RENDER_DATA_MAIN` if distinct).
pub fn render_data_ptrs(dh: usize) -> Vec<usize> {
    let mut out = Vec::new();
    if !plausible(dh) {
        return out;
    }
    let rd_render = rd_chk::<usize>(dh + nm::DH_RENDER_DATA_RENDER).unwrap_or(0);
    let rd_main = rd_chk::<usize>(dh + nm::DH_RENDER_DATA_MAIN).unwrap_or(0);
    let ok = |r: usize| plausible(r) && safe_readable(r, 0x400);
    if ok(rd_render) {
        out.push(rd_render);
    }
    if ok(rd_main) && rd_main != rd_render {
        out.push(rd_main);
    }
    out
}

/// Resolves any live entity's `CEntityDrawHandler*` (`*(entity + ENTITY_DRAWABLE)`), ped or not.
pub fn entity_draw_handler(entity: usize) -> usize {
    if !plausible(entity) {
        return 0;
    }
    let dh = rd_chk::<usize>(entity + g::ENTITY_DRAWABLE).unwrap_or(0);
    if plausible(dh) && safe_readable(dh, 0x40) { dh } else { 0 }
}

/// The `rmcDrawable*` a draw handler draws (`*(dh + DH_DRAWABLE)`).
pub fn draw_handler_drawable(dh: usize) -> usize {
    if !plausible(dh) {
        return 0;
    }
    rd_chk::<usize>(dh + nm::DH_DRAWABLE).unwrap_or(0)
}

/// LOD0 `(model, geometry)` pairs of a drawable.
pub fn drawable_geometries(drw: usize) -> Vec<(usize, usize)> {
    let Some(lod0) = ptr(drw + nm::DRAWABLE_LODS) else { return Vec::new() };
    let mut out = Vec::new();
    for m in lod_models(lod0) {
        for geom in model_geoms(m) {
            out.push((m, geom));
        }
    }
    out
}

/// Resolves a native `grcTexture*` pointer from a loaded [`TextureDict`] by name hash
/// (or the first valid texture when `tex_hash` is `None`).
pub fn resolve_texture_ptr(dict: TextureDict, tex_hash: Option<u32>) -> Option<usize> {
    let d = engine::txd_dict(dict.slot());
    if !plausible(d) {
        return None;
    }
    let entries = unsafe { engine::txd_entries(d) };
    match tex_hash {
        Some(h) => entries.into_iter().find(|&(eh, t)| eh == h && plausible(t)).map(|(_, t)| t),
        None => entries.into_iter().find(|&(_, t)| plausible(t)).map(|(_, t)| t),
    }
}

/// Resolves the native `grcTexture*` pointer of a ready [`RuntimeTexture`].
pub fn resolve_runtime_texture_ptr(g: &Game<'_>, tex: RuntimeTexture) -> Option<usize> {
    let dict = tex.dict(g)?;
    resolve_texture_ptr(dict, None)
}

// --- Native Ped Outfit Component Hider / Restorer ------------------------------------------------

/// Computes the updated 64-bit component hidden mask (`[u32; 2]`) for `comp_count` components
/// (clamped to 64), setting bit `i` for every component except `keep_index`.
pub fn compute_hidden_mask(base: [u32; 2], comp_count: usize, keep_index: Option<usize>) -> [u32; 2] {
    let mut mask = base;
    let n = comp_count.min(MAX_PED_COMPONENTS);
    for i in 0..n {
        if keep_index != Some(i) {
            mask[i >> 5] |= 1u32 << (i & 31);
        }
    }
    mask
}

/// Saved visibility state for one `CPedRenderData` instance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderDataBackup {
    /// Address of the `CPedRenderData` structure.
    pub render_data: usize,
    /// Saved `RD_HIDDEN_MASK` (`[u32; 2]` at `+0x38C`).
    pub hidden_mask: [u32; 2],
    /// Saved `RD_LOW_LOD_COUNT` (`i32` at `+0x170`).
    pub low_lod_count: i32,
    /// Saved `(entry_addr, original_flags)` for each `CompDrawEntry` (`+0x4B`).
    pub entry_flags: Vec<(usize, u8)>,
}

/// Guard holding saved ped outfit component visibility state across both
/// `DH_RENDER_DATA_RENDER` and `DH_RENDER_DATA_MAIN`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PedComponentGuard {
    pub draw_handler: usize,
    pub keep_index: Option<usize>,
    pub backups: Vec<RenderDataBackup>,
}

impl PedComponentGuard {
    /// Restores all saved hidden masks, low-LOD counts, and component entry flags,
    /// checking pointer plausibility before writing.
    pub fn restore(&self) {
        for b in &self.backups {
            if !plausible(b.render_data) {
                continue;
            }
            unsafe {
                wr::<[u32; 2]>(b.render_data + nm::RD_HIDDEN_MASK, b.hidden_mask);
                wr::<i32>(b.render_data + nm::RD_LOW_LOD_COUNT, b.low_lod_count);
                for &(entry_addr, orig_flags) in &b.entry_flags {
                    if plausible(entry_addr) {
                        wr::<u8>(entry_addr + nm::COMP_FLAGS, orig_flags);
                    }
                }
            }
        }
    }
}

/// Hides all outfit components on `ped` (or all except `keep_index`) across both
/// `DH_RENDER_DATA_RENDER` and `DH_RENDER_DATA_MAIN`, returning a [`PedComponentGuard`]
/// that cleanly restores the original visibility state.
pub fn hide_ped_components(ped: &Ped<'_>, keep_index: Option<usize>) -> Option<PedComponentGuard> {
    let dh = ped_draw_handler(ped);
    let rds = render_data_ptrs(dh);
    if rds.is_empty() {
        return None;
    }

    let mut backups = Vec::with_capacity(rds.len());
    for rd_ptr in rds {
        unsafe {
            let hidden_mask = rd::<[u32; 2]>(rd_ptr + nm::RD_HIDDEN_MASK);
            let low_lod_count = rd::<i32>(rd_ptr + nm::RD_LOW_LOD_COUNT);
            let comp_count = (rd::<u32>(rd_ptr + nm::RD_COMP_COUNT) as usize).min(MAX_PED_COMPONENTS);
            let entries_ptr = rd::<usize>(rd_ptr + nm::RD_COMP_ENTRIES);

            let mut entry_flags = Vec::new();
            if comp_count > 0 && plausible(entries_ptr) {
                entry_flags.reserve(comp_count);
                for i in 0..comp_count {
                    let entry_addr = entries_ptr + i * nm::COMP_ENTRY_STRIDE;
                    let orig = rd::<u8>(entry_addr + nm::COMP_FLAGS);
                    entry_flags.push((entry_addr, orig));
                    if keep_index != Some(i) {
                        wr::<u8>(entry_addr + nm::COMP_FLAGS, orig & !1u8);
                    }
                }
            }

            let new_mask = compute_hidden_mask(hidden_mask, comp_count, keep_index);
            wr::<[u32; 2]>(rd_ptr + nm::RD_HIDDEN_MASK, new_mask);
            wr::<i32>(rd_ptr + nm::RD_LOW_LOD_COUNT, 0);

            backups.push(RenderDataBackup {
                render_data: rd_ptr,
                hidden_mask,
                low_lod_count,
                entry_flags,
            });
        }
    }

    Some(PedComponentGuard { draw_handler: dh, keep_index, backups })
}

/// [`hide_ped_components`] keeping every component in `keep` visible.
pub fn hide_ped_components_keep(ped: &Ped<'_>, keep: &[usize]) -> Option<PedComponentGuard> {
    let dh = ped_draw_handler(ped);
    let rds = render_data_ptrs(dh);
    if rds.is_empty() {
        return None;
    }
    let mut backups = Vec::with_capacity(rds.len());
    for rd_ptr in rds {
        unsafe {
            let hidden_mask = rd::<[u32; 2]>(rd_ptr + nm::RD_HIDDEN_MASK);
            let low_lod_count = rd::<i32>(rd_ptr + nm::RD_LOW_LOD_COUNT);
            let comp_count = (rd::<u32>(rd_ptr + nm::RD_COMP_COUNT) as usize).min(MAX_PED_COMPONENTS);
            let entries_ptr = rd::<usize>(rd_ptr + nm::RD_COMP_ENTRIES);
            let mut entry_flags = Vec::new();
            let mut mask = hidden_mask;
            if comp_count > 0
                && plausible(entries_ptr)
                && safe_readable(entries_ptr, comp_count * nm::COMP_ENTRY_STRIDE)
            {
                for i in 0..comp_count {
                    let entry_addr = entries_ptr + i * nm::COMP_ENTRY_STRIDE;
                    let orig = rd::<u8>(entry_addr + nm::COMP_FLAGS);
                    entry_flags.push((entry_addr, orig));
                    if !keep.contains(&i) {
                        wr::<u8>(entry_addr + nm::COMP_FLAGS, orig & !1u8);
                        mask[i >> 5] |= 1u32 << (i & 31);
                    }
                }
            }
            wr::<[u32; 2]>(rd_ptr + nm::RD_HIDDEN_MASK, mask);
            wr::<i32>(rd_ptr + nm::RD_LOW_LOD_COUNT, 0);
            backups.push(RenderDataBackup { render_data: rd_ptr, hidden_mask, low_lod_count, entry_flags });
        }
    }
    Some(PedComponentGuard { draw_handler: dh, keep_index: keep.first().copied(), backups })
}

/// Restores ped outfit component visibility previously hidden by [`hide_ped_components`].
pub fn restore_ped_components(guard: &PedComponentGuard) {
    guard.restore();
}

// --- Native RAGE9 Shader Texture Binder / Restorer -----------------------------------------------

/// Calls `grcEffect::LookupVar(eff, hash, var_type)` -> 1-based local index (`None` if not found).
pub fn effect_lookup_var(eff: usize, hash: u32, var_type: u8) -> Option<u8> {
    if !plausible(eff) {
        return None;
    }
    let idx = unsafe {
        let f: unsafe extern "C" fn(usize, u32, u8) -> u8 =
            core::mem::transmute(game_addr(g::GRC_EFFECT_LOOKUP_VAR.rva));
        f(eff, hash, var_type)
    };
    (idx != 0).then_some(idx)
}

/// Resolves the `grcInstanceData` slot index for sampler variable `var_hash` on `shader`.
pub fn shader_var_slot(shader: usize, var_hash: u32, var_type: u8) -> Option<u16> {
    if !plausible(shader) {
        return None;
    }
    let tpl = unsafe { rd::<usize>(shader + nm::SHADER_TEMPLATE) };
    if !plausible(tpl) {
        return None;
    }
    let eff = unsafe { rd::<usize>(tpl) };
    let idx = effect_lookup_var(eff, var_hash, var_type)?;
    let li = (idx - 1) as usize;
    let lcnt = unsafe { rd::<u8>(eff + nm::EFFECT_LOCAL_COUNT) } as usize;
    let locals = unsafe { rd::<usize>(eff + nm::EFFECT_LOCALS) };
    if li < lcnt && plausible(locals) {
        Some(unsafe { rd::<u16>(locals + li * 16 + 8) })
    } else {
        None
    }
}

/// Calls `grcInstanceData::GetTextureView(data, slot)` -> `grcTextureView*`.
pub fn instance_get_texture_view(data: usize, slot: u16) -> usize {
    if !plausible(data) {
        return 0;
    }
    unsafe {
        let f: unsafe extern "C" fn(usize, u16) -> usize =
            core::mem::transmute(game_addr(g::GRC_INSTANCE_GET_TEXTURE_VIEW.rva));
        f(data, slot)
    }
}

/// Calls `grmShader::SetTextureBySlot(shader, slot, var_type, view, streaming_ref)`.
pub fn shader_set_texture_by_slot(
    shader: usize,
    slot: u16,
    var_type: u8,
    view: usize,
    streaming_ref: usize,
) {
    if !plausible(shader) {
        return;
    }
    unsafe {
        let f: unsafe extern "C" fn(usize, u16, u8, usize, usize) =
            core::mem::transmute(game_addr(g::GRM_SHADER_SET_TEXTURE_BY_SLOT.rva));
        f(shader, slot, var_type, view, streaming_ref);
    }
}

/// Calls `grmShaderGroup::SetTextureByHash(sg, var_hash, tex)` to bind a `grcTexture*`
/// onto every shader in `sg` that declares sampler variable `var_hash`.
pub fn set_shader_texture_by_hash(sg: usize, var_hash: u32, tex: usize) -> bool {
    if !plausible(sg) || !plausible(tex) {
        return false;
    }
    unsafe {
        let f: unsafe extern "C" fn(usize, u32, usize) =
            core::mem::transmute(game_addr(g::GRM_SHADER_GROUP_SET_TEXTURE_BY_HASH.rva));
        f(sg, var_hash, tex);
    }
    true
}

/// Increments a RAGE9 streaming texture reference count (`flag = 0x20`).
pub fn streaming_tex_ref_addref(ref_ptr: usize) {
    if !plausible(ref_ptr) {
        return;
    }
    unsafe {
        let f: unsafe extern "C" fn(usize, u32) =
            core::mem::transmute(game_addr(g::STREAMING_TEX_REF_ADDREF.rva));
        f(ref_ptr, STREAMING_REF_FLAG);
    }
}

/// Releases a RAGE9 streaming texture reference count (`flag = 0x20`).
pub fn streaming_tex_ref_release(ref_ptr: usize) {
    if !plausible(ref_ptr) {
        return;
    }
    unsafe {
        let f: unsafe extern "C" fn(usize, u32) =
            core::mem::transmute(game_addr(g::STREAMING_TEX_REF_RELEASE.rva));
        f(ref_ptr, STREAMING_REF_FLAG);
    }
}

/// Set of optional native `grcTexture*` pointers to bind onto a shader group or drawable.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TextureBindings {
    /// Diffuse / albedo `grcTexture*` (`HASH_DIFFUSE_TEX`).
    pub diffuse: Option<usize>,
    /// Normal / bump `grcTexture*` (`HASH_BUMP_TEX`).
    pub bump: Option<usize>,
    /// Specular / roughness `grcTexture*` (`HASH_SPEC_TEX`).
    pub spec: Option<usize>,
}

impl TextureBindings {
    fn iter_pairs(&self) -> [(u32, Option<usize>); 3] {
        [
            (nm::HASH_DIFFUSE_TEX, self.diffuse),
            (nm::HASH_BUMP_TEX, self.bump),
            (nm::HASH_SPEC_TEX, self.spec),
        ]
    }
}

/// Saved native texture view state for a single shader sampler slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SavedShaderSlot {
    pub shader: usize,
    pub slot: u16,
    pub var_type: u8,
    pub var_hash: u32,
    pub prev_view: usize,
    /// Optional streaming ref held across the swap (pinned with +1 while we hold the slot;
    /// the pin is released on restore when non-zero).
    pub streaming_ref: usize,
    /// Raw 64-bit `grcInstanceData[slot]` word before we overwrote it (view pointer, or
    /// `STREAMING_REF_TAG | ref` for a streamed texture). 0 when the slot was unreadable.
    pub orig_raw: u64,
    /// Raw word observed after our texture was bound; lets restore positively identify the
    /// slots we changed even if `OUR_VIEWS` has been trimmed.
    pub bound_raw: u64,
}

/// Bit 63 in `grcInstanceData[slot]` marks a RAGE9 streaming texture reference pointer.
pub const STREAMING_REF_TAG: u64 = 0x8000_0000_0000_0000;
pub const STREAMING_REF_MASK: u64 = 0x7FFF_FFFF_FFFF_FFFF;

/// Decodes a raw `data[slot]` word into `Some(streaming_ref)` if tagged, or `None`.
pub const fn decode_streaming_ref(raw: u64) -> Option<usize> {
    if (raw & STREAMING_REF_TAG) != 0 {
        let ptr = (raw & STREAMING_REF_MASK) as usize;
        if ptr >= 0x1_0000 {
            return Some(ptr);
        }
    }
    None
}

/// The `view` argument for `grmShader::SetTextureBySlot` on restore: a zero `view`
/// short-circuits before checking `streaming_ref`, so pass a non-zero sentinel `1` when only a
/// streaming ref is being restored (the function jumps past the `view` dereference then).
pub const fn restore_view_arg(prev_view: usize, streaming_ref: usize) -> usize {
    if prev_view != 0 {
        prev_view
    } else if streaming_ref != 0 {
        1
    } else {
        0
    }
}

fn read_slot_raw(data: usize, slot: u16) -> Option<u64> {
    let addr = data.checked_add(slot as usize * 8)?;
    if !plausible(addr) || !safe_readable(addr, 8) {
        return None;
    }
    Some(unsafe { rd::<u64>(addr) })
}

/// Backup of native shader texture views across one or more `grmShaderGroup*`s.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShaderTextureBackup {
    pub slots: Vec<SavedShaderSlot>,
}

impl ShaderTextureBackup {
    /// Restores all backed-up shader slots to their exact original native view / streaming
    /// reference (releasing every streaming-ref pin we hold), skipping slots that no longer
    /// hold our texture. A streamed-out or reused shader is skipped without writing to it.
    /// Returns the number of slots restored.
    pub fn restore(&self) -> usize {
        let mut restored = 0usize;
        for s in &self.slots {
            let readable = plausible(s.shader) && safe_readable(s.shader, 0x40);
            let data = if readable { unsafe { rd::<usize>(s.shader + nm::SHADER_DATA) } } else { 0 };
            let cur_raw = if plausible(data) { read_slot_raw(data, s.slot) } else { None };
            if let Some(cur_raw) = cur_raw {
                let cur_view = instance_get_texture_view(data, s.slot);
                let modified = cur_raw != s.orig_raw;
                let matches_ours = (s.bound_raw != 0 && cur_raw == s.bound_raw)
                    || OUR_VIEWS.contains(cur_view)
                    || (s.bound_raw == 0 && modified);
                if modified && matches_ours {
                    let view_arg = restore_view_arg(s.prev_view, s.streaming_ref);
                    shader_set_texture_by_slot(s.shader, s.slot, s.var_type, view_arg, s.streaming_ref);
                    restored += 1;
                }
            }
            if s.streaming_ref != 0 {
                streaming_tex_ref_release(s.streaming_ref);
            }
        }
        restored
    }

    /// Records the raw slot words after our texture was bound so [`Self::restore`] can
    /// positively identify every slot we modified.
    pub fn snapshot_bound(&mut self) -> usize {
        let mut changed = 0usize;
        for s in &mut self.slots {
            if s.bound_raw != 0 {
                continue;
            }
            if !plausible(s.shader) || !safe_readable(s.shader, 0x40) {
                continue;
            }
            let data = unsafe { rd::<usize>(s.shader + nm::SHADER_DATA) };
            let Some(cur_raw) = (plausible(data)).then(|| read_slot_raw(data, s.slot)).flatten() else { continue };
            if cur_raw != s.orig_raw {
                s.bound_raw = cur_raw;
                changed += 1;
            }
        }
        changed
    }

    /// Like [`Self::snapshot_bound`], but also refreshes slots that already have a `bound_raw`: a
    /// rebind (fallback -> real picture) over the same slots leaves the recorded word stale, and
    /// `restore` would then rely on `OUR_VIEWS` alone (which drops adds once full). Only slots that
    /// are already ours (`bound_raw != 0`) or hold one of our views are updated.
    pub fn resnapshot_bound(&mut self) -> usize {
        let mut changed = 0usize;
        for s in &mut self.slots {
            if !plausible(s.shader) || !safe_readable(s.shader, 0x40) {
                continue;
            }
            let data = unsafe { rd::<usize>(s.shader + nm::SHADER_DATA) };
            if !plausible(data) {
                continue;
            }
            let Some(cur_raw) = read_slot_raw(data, s.slot) else { continue };
            if cur_raw == s.orig_raw {
                continue;
            }
            let cur_view = instance_get_texture_view(data, s.slot);
            if (s.bound_raw != 0 || OUR_VIEWS.contains(cur_view)) && s.bound_raw != cur_raw {
                s.bound_raw = cur_raw;
                changed += 1;
            }
        }
        changed
    }

    /// One slot to back up before binding a texture: pins any tagged streaming reference so
    /// RAGE9 cannot evict the texture while our view replaces it. Returns false (and pushes
    /// nothing) when the slot is already backed up or already holds one of our runtime views.
    fn push_capture(&mut self, shader: usize, slot: u16, var_hash: u32, data: usize) -> bool {
        if self.slots.iter().any(|s| s.shader == shader && s.slot == slot) {
            return false;
        }
        let prev_view = instance_get_texture_view(data, slot);
        // Already one of ours (another swap shares this shader): that swap's backup holds
        // the original; backing up ours would put it back on restore after it's freed.
        if OUR_VIEWS.contains(prev_view) {
            return false;
        }
        let orig_raw = read_slot_raw(data, slot).unwrap_or(0);
        let streaming_ref = decode_streaming_ref(orig_raw).unwrap_or(0);
        if streaming_ref != 0 {
            streaming_tex_ref_addref(streaming_ref);
        }
        self.slots.push(SavedShaderSlot {
            shader,
            slot,
            var_type: VAR_TYPE_TEXTURE,
            var_hash,
            prev_view,
            streaming_ref,
            orig_raw,
            bound_raw: 0,
        });
        true
    }
}

/// Binds `bindings` onto all shaders in `sg` (`grmShaderGroup*`), appending previous
/// native texture view pointers to `backup`. Returns the number of shader slots backed up.
pub fn bind_shader_group_textures(
    sg: usize,
    bindings: TextureBindings,
    backup: &mut ShaderTextureBackup,
) -> usize {
    if !plausible(sg) {
        return 0;
    }
    let sh_arr = unsafe { rd::<usize>(sg + nm::SG_SHADERS) };
    let sh_cnt = (unsafe { rd::<u16>(sg + nm::SG_COUNT) } as usize).min(MAX_GROUP_SHADERS);

    let mut active = [(0u32, 0usize); 3];
    let mut active_len = 0usize;
    for (hash, maybe_tex) in bindings.iter_pairs() {
        if let Some(tex) = maybe_tex {
            if plausible(tex) {
                active[active_len] = (hash, tex);
                active_len += 1;
            }
        }
    }
    if active_len == 0 {
        return 0;
    }

    let mut backed_up = 0usize;
    if plausible(sh_arr) && sh_cnt > 0 {
        for si in 0..sh_cnt {
            let shader = unsafe { rd::<usize>(sh_arr + si * 8) };
            if !plausible(shader) {
                continue;
            }
            let data = unsafe { rd::<usize>(shader + nm::SHADER_DATA) };
            if !plausible(data) {
                continue;
            }
            for &(var_hash, _) in &active[..active_len] {
                let Some(slot) = shader_var_slot(shader, var_hash, VAR_TYPE_TEXTURE) else {
                    continue;
                };
                if backup.push_capture(shader, slot, var_hash, data) {
                    backed_up += 1;
                }
            }
        }
    }

    for &(var_hash, tex) in &active[..active_len] {
        set_shader_texture_by_hash(sg, var_hash, tex);
    }
    // Remember the views we just put in, so later backups of shared shaders skip them.
    if plausible(sh_arr) {
        for si in 0..sh_cnt {
            let shader = unsafe { rd::<usize>(sh_arr + si * 8) };
            if !plausible(shader) {
                continue;
            }
            let data = unsafe { rd::<usize>(shader + nm::SHADER_DATA) };
            if !plausible(data) {
                continue;
            }
            for &(var_hash, _) in &active[..active_len] {
                if let Some(slot) = shader_var_slot(shader, var_hash, VAR_TYPE_TEXTURE) {
                    OUR_VIEWS.add(instance_get_texture_view(data, slot));
                }
            }
        }
    }

    backed_up
}

/// Binds diffuse/bump/spec `grcTexture*` pointers onto an `rmcDrawable*`'s `grmShaderGroup*`,
/// saving the previous native texture views in the returned [`ShaderTextureBackup`].
pub fn bind_drawable_textures(drw: usize, bindings: TextureBindings) -> ShaderTextureBackup {
    let mut backup = ShaderTextureBackup::default();
    if !plausible(drw) {
        return backup;
    }
    let sg = unsafe { rd::<usize>(drw + nm::DRAWABLE_SHADER_GROUP) };
    bind_shader_group_textures(sg, bindings, &mut backup);
    backup
}

/// Binds diffuse/bump/spec `grcTexture*` pointers across all active shader groups on `ped`
/// (direct drawable and all `CPedRenderData` component entries), saving previous views.
pub fn bind_ped_textures(ped: &Ped<'_>, bindings: TextureBindings) -> ShaderTextureBackup {
    let mut backup = ShaderTextureBackup::default();
    let dh = ped_draw_handler(ped);
    if !plausible(dh) {
        return backup;
    }

    let mut seen_sg: Vec<usize> = Vec::new();
    let mut bind_once = |sg: usize| {
        if plausible(sg) && !seen_sg.contains(&sg) {
            seen_sg.push(sg);
            bind_shader_group_textures(sg, bindings, &mut backup);
        }
    };

    let direct_drw = unsafe { rd::<usize>(dh + nm::DH_DRAWABLE) };
    if plausible(direct_drw) {
        bind_once(unsafe { rd::<usize>(direct_drw + nm::DRAWABLE_SHADER_GROUP) });
    }

    for rd_ptr in render_data_ptrs(dh) {
        let comp_count =
            (unsafe { rd::<u32>(rd_ptr + nm::RD_COMP_COUNT) } as usize).min(MAX_PED_COMPONENTS);
        let entries_ptr = unsafe { rd::<usize>(rd_ptr + nm::RD_COMP_ENTRIES) };
        if comp_count == 0 || !plausible(entries_ptr) {
            continue;
        }
        for i in 0..comp_count {
            let entry = entries_ptr + i * nm::COMP_ENTRY_STRIDE;
            for sg_off in [nm::COMP_SG_HD, nm::COMP_SG_MID, nm::COMP_SG_LOW] {
                bind_once(unsafe { rd::<usize>(entry + sg_off) });
            }
            for drw_off in [nm::COMP_DRW_HD, nm::COMP_DRW_MID, nm::COMP_DRW_LOW] {
                let drw = unsafe { rd::<usize>(entry + drw_off) };
                if plausible(drw) {
                    bind_once(unsafe { rd::<usize>(drw + nm::DRAWABLE_SHADER_GROUP) });
                }
            }
        }
    }

    backup
}

/// Restores shader textures previously replaced by [`bind_drawable_textures`] or
/// [`bind_ped_textures`].
pub fn restore_drawable_textures(backup: &ShaderTextureBackup) {
    backup.restore();
}

// --- Native Geometry & Meshlet Inspector + Swap Scaffold -----------------------------------------

/// Snapshot of a native RAGE9 `grmGeometry` and its vertex, index, vertex-declaration,
/// and meshlet buffers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GeometryDesc {
    /// Address of the `grmGeometry` instance.
    pub geom: usize,
    /// `grcVertexBuffer*` (`*(geom + GEOM_VB)`).
    pub vb: usize,
    pub vert_count: u32,
    pub vert_stride: u16,
    pub vb_gpu_addr: usize,
    /// `grcIndexBuffer*` (`*(geom + GEOM_IB)`).
    pub ib: usize,
    pub index_count: u32,
    pub index_stride: u16,
    pub ib_gpu_addr: usize,
    /// `grcVertexDeclaration*` (`*(geom + GEOM_VDECL)`).
    pub vdecl: usize,
    pub attr_mask: u64,
    /// Pre-skinning buffer pointer (`*(geom + GEOM_PRESKIN)`).
    pub preskin: usize,
    /// `MeshletData*` (`*(geom + GEOM_MESHLET)`).
    pub meshlet_data: usize,
    /// `sgaBuffer*` (`*(meshlet_data + MD_BUFFER)`).
    pub meshlet_buf: usize,
    /// Raw 64-bit meshlet header (`*(meshlet_data + MD_HEADER)`).
    pub meshlet_header: u64,
    /// Meshlet count (`(meshlet_header & 0x7FFF) as u32`).
    pub meshlet_count: u32,
    /// GPU virtual address of the meshlet buffer (`*(meshlet_buf + SGA_BUF_GPU_ADDR)`).
    pub meshlet_gpu_addr: usize,
}

impl GeometryDesc {
    /// Whether this geometry has a valid meshlet buffer with at least one meshlet.
    pub const fn has_meshlets(&self) -> bool {
        self.meshlet_data != 0 && self.meshlet_count > 0 && self.meshlet_gpu_addr != 0
    }

    /// Whether this geometry has a valid vertex buffer.
    pub const fn has_vertex_buffer(&self) -> bool {
        self.vb != 0 && self.vert_count > 0 && self.vert_stride > 0 && self.vb_gpu_addr != 0
    }

    /// Whether this geometry has a valid index buffer.
    pub const fn has_index_buffer(&self) -> bool {
        self.ib != 0 && self.index_count > 0 && self.ib_gpu_addr != 0
    }

    /// Whether this geometry has a pre-skinning buffer attached (skinned mesh).
    pub const fn is_skinned(&self) -> bool {
        self.preskin != 0
    }

    /// Whether vertex attribute `bit` is present in `attr_mask`.
    pub const fn has_attr(&self, bit: u32) -> bool {
        bit < 64 && (self.attr_mask & (1u64 << bit)) != 0
    }

    /// Number of active vertex attributes in `attr_mask`.
    pub const fn attr_count(&self) -> u32 {
        self.attr_mask.count_ones()
    }

    /// Extracts the 15-bit meshlet count from a raw `MD_HEADER` word.
    pub const fn meshlet_count_from_header(header: u64) -> u32 {
        (header & 0x7FFF) as u32
    }

    /// Returns `header` with its low 15-bit meshlet count replaced by `count`, preserving
    /// all upper header flags.
    pub const fn meshlet_header_with_count(header: u64, count: u32) -> u64 {
        (header & !0x7FFF_u64) | ((count as u64) & 0x7FFF)
    }
}

/// Summary of a `grmModel`'s flags, mask, and geometry count.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ModelDesc {
    pub model: usize,
    pub geom_count: u16,
    pub matrix_count: u16,
    pub mask: u8,
    pub flags: u8,
}

/// Summary of an `rmcDrawable`'s bucket masks and LOD0 models.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DrawableDesc {
    pub drawable: usize,
    pub shader_group: usize,
    pub shader_count: u16,
    pub bucket_masks: [u32; 4],
    pub models: Vec<ModelDesc>,
}

/// Inspects a native `grmGeometry*`, returning its vertex, index, vertex-declaration,
/// and meshlet buffer descriptors.
pub fn inspect_geometry(geom: usize) -> Option<GeometryDesc> {
    if !plausible(geom) {
        return None;
    }
    unsafe {
        let vb = rd::<usize>(geom + nm::GEOM_VB);
        let ib = rd::<usize>(geom + nm::GEOM_IB);
        let vdecl = rd::<usize>(geom + nm::GEOM_VDECL);
        let preskin = rd::<usize>(geom + nm::GEOM_PRESKIN);
        let meshlet_data = rd::<usize>(geom + nm::GEOM_MESHLET);

        let (vert_count, vert_stride, vb_gpu_addr) = if plausible(vb) {
            (
                rd::<u32>(vb + nm::VB_VERT_COUNT),
                rd::<u16>(vb + nm::VB_STRIDE) & 0xFFF,
                rd::<usize>(vb + nm::VB_GPU_ADDR),
            )
        } else {
            (0, 0, 0)
        };

        let (index_count, index_stride, ib_gpu_addr) = if plausible(ib) {
            (
                rd::<u32>(ib + nm::IB_INDEX_COUNT),
                rd::<u16>(ib + nm::IB_STRIDE) & 0xFFF,
                rd::<usize>(ib + nm::IB_GPU_ADDR),
            )
        } else {
            (0, 0, 0)
        };

        let attr_mask = if plausible(vdecl) { rd::<u64>(vdecl + nm::VDECL_ATTR_MASK) } else { 0 };

        let (meshlet_buf, meshlet_header, meshlet_count, meshlet_gpu_addr) =
            if plausible(meshlet_data) {
                let b = rd::<usize>(meshlet_data + nm::MD_BUFFER);
                let h = rd::<u64>(meshlet_data + nm::MD_HEADER);
                let g = if plausible(b) { rd::<usize>(b + nm::SGA_BUF_GPU_ADDR) } else { 0 };
                (b, h, GeometryDesc::meshlet_count_from_header(h), g)
            } else {
                (0, 0, 0, 0)
            };

        Some(GeometryDesc {
            geom,
            vb,
            vert_count,
            vert_stride,
            vb_gpu_addr,
            ib,
            index_count,
            index_stride,
            ib_gpu_addr,
            vdecl,
            attr_mask,
            preskin,
            meshlet_data,
            meshlet_buf,
            meshlet_header,
            meshlet_count,
            meshlet_gpu_addr,
        })
    }
}

/// Inspects a native `grmModel*`'s `MODEL_FLAGS`, `MODEL_MASK`, and counts.
pub fn inspect_model(model: usize) -> Option<ModelDesc> {
    if !plausible(model) {
        return None;
    }
    unsafe {
        Some(ModelDesc {
            model,
            geom_count: rd::<u16>(model + nm::MODEL_GEOM_COUNT),
            matrix_count: rd::<u16>(model + nm::MODEL_MATRIX_COUNT),
            mask: rd::<u8>(model + nm::MODEL_MASK),
            flags: rd::<u8>(model + nm::MODEL_FLAGS),
        })
    }
}

/// Inspects an `rmcDrawable*`'s `DRAWABLE_BUCKET_MASKS`, shader group, and LOD0 models.
pub fn inspect_drawable(drw: usize) -> Option<DrawableDesc> {
    if !plausible(drw) {
        return None;
    }
    unsafe {
        let shader_group = rd::<usize>(drw + nm::DRAWABLE_SHADER_GROUP);
        let shader_count =
            if plausible(shader_group) { rd::<u16>(shader_group + nm::SG_COUNT) } else { 0 };
        let bucket_masks = rd::<[u32; 4]>(drw + nm::DRAWABLE_BUCKET_MASKS);
        let mut models = Vec::new();
        let lod0 = rd::<usize>(drw + nm::DRAWABLE_LODS);
        if plausible(lod0) {
            let model_arr = rd::<usize>(lod0 + nm::LOD_MODELS);
            let mcnt = (rd::<u16>(lod0 + nm::LOD_COUNT) as usize).min(64);
            if plausible(model_arr) && mcnt > 0 {
                models.reserve(mcnt);
                for mi in 0..mcnt {
                    let m = rd::<usize>(model_arr + mi * 8);
                    if let Some(desc) = inspect_model(m) {
                        models.push(desc);
                    }
                }
            }
        }
        Some(DrawableDesc { drawable: drw, shader_group, shader_count, bucket_masks, models })
    }
}

/// Fields to patch onto a native `grmGeometry`. Any `None` field is left untouched.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GeometrySwapPatch {
    pub vb_gpu_addr: Option<usize>,
    pub vert_count: Option<u32>,
    pub ib_gpu_addr: Option<usize>,
    pub index_count: Option<u32>,
    pub meshlet_gpu_addr: Option<usize>,
    /// New meshlet count (written into the low 15 bits of `MD_HEADER`, preserving upper bits).
    pub meshlet_count: Option<u32>,
    /// Full replacement for `MD_HEADER` (takes precedence over `meshlet_count`).
    pub meshlet_header: Option<u64>,
}

/// Saved original `grcVertexBuffer`, `grcIndexBuffer`, and `MeshletData` GPU addresses and
/// counts for a patched `grmGeometry`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GeometrySwapBackup {
    pub geom: usize,
    pub vb: usize,
    pub orig_vert_count: u32,
    pub orig_vb_gpu_addr: usize,
    pub ib: usize,
    pub orig_index_count: u32,
    pub orig_ib_gpu_addr: usize,
    pub meshlet_data: usize,
    pub meshlet_buf: usize,
    pub orig_meshlet_header: u64,
    pub orig_meshlet_gpu_addr: usize,
}

impl GeometrySwapBackup {
    /// Restores the original vertex, index, and meshlet buffer addresses and counts,
    /// checking pointer plausibility before writing.
    pub fn restore(&self) {
        unsafe {
            if plausible(self.vb) {
                wr::<usize>(self.vb + nm::VB_GPU_ADDR, self.orig_vb_gpu_addr);
                wr::<u32>(self.vb + nm::VB_VERT_COUNT, self.orig_vert_count);
            }
            if plausible(self.ib) {
                wr::<usize>(self.ib + nm::IB_GPU_ADDR, self.orig_ib_gpu_addr);
                wr::<u32>(self.ib + nm::IB_INDEX_COUNT, self.orig_index_count);
            }
            if plausible(self.meshlet_data) {
                wr::<u64>(self.meshlet_data + nm::MD_HEADER, self.orig_meshlet_header);
                if plausible(self.meshlet_buf) {
                    wr::<usize>(self.meshlet_buf + nm::SGA_BUF_GPU_ADDR, self.orig_meshlet_gpu_addr);
                }
            }
        }
    }
}

/// Saves the original buffer descriptors of `geom` and patches in any provided vertex, index,
/// and meshlet GPU addresses and counts from `patch`.
pub fn swap_geometry_buffers(
    geom: usize,
    patch: &GeometrySwapPatch,
) -> Option<GeometrySwapBackup> {
    let desc = inspect_geometry(geom)?;
    let backup = GeometrySwapBackup {
        geom: desc.geom,
        vb: desc.vb,
        orig_vert_count: desc.vert_count,
        orig_vb_gpu_addr: desc.vb_gpu_addr,
        ib: desc.ib,
        orig_index_count: desc.index_count,
        orig_ib_gpu_addr: desc.ib_gpu_addr,
        meshlet_data: desc.meshlet_data,
        meshlet_buf: desc.meshlet_buf,
        orig_meshlet_header: desc.meshlet_header,
        orig_meshlet_gpu_addr: desc.meshlet_gpu_addr,
    };

    unsafe {
        if plausible(desc.vb) {
            if let Some(addr) = patch.vb_gpu_addr {
                if plausible(addr) {
                    wr::<usize>(desc.vb + nm::VB_GPU_ADDR, addr);
                }
            }
            if let Some(cnt) = patch.vert_count {
                wr::<u32>(desc.vb + nm::VB_VERT_COUNT, cnt);
            }
        }
        if plausible(desc.ib) {
            if let Some(addr) = patch.ib_gpu_addr {
                if plausible(addr) {
                    wr::<usize>(desc.ib + nm::IB_GPU_ADDR, addr);
                }
            }
            if let Some(cnt) = patch.index_count {
                wr::<u32>(desc.ib + nm::IB_INDEX_COUNT, cnt);
            }
        }
        if plausible(desc.meshlet_data) {
            if let Some(hdr) = patch.meshlet_header {
                wr::<u64>(desc.meshlet_data + nm::MD_HEADER, hdr);
            } else if let Some(cnt) = patch.meshlet_count {
                let new_hdr = GeometryDesc::meshlet_header_with_count(desc.meshlet_header, cnt);
                wr::<u64>(desc.meshlet_data + nm::MD_HEADER, new_hdr);
            }
            if let Some(addr) = patch.meshlet_gpu_addr {
                if plausible(desc.meshlet_buf) && plausible(addr) {
                    wr::<usize>(desc.meshlet_buf + nm::SGA_BUF_GPU_ADDR, addr);
                }
            }
        }
    }

    Some(backup)
}

/// Restores geometry buffers previously patched by [`swap_geometry_buffers`].
pub fn restore_geometry_buffers(backup: &GeometrySwapBackup) {
    backup.restore();
}

// --- Native RAGE9 .glb SoA Vertex Buffer, Meshlet Buffer & GPU sgaBuffer Swapper -----------------

/// Converts an `f32` into an IEEE-754 binary16 (`f16`) bit pattern (pure `no_std`).
pub fn f32_to_f16(v: f32) -> u16 {
    let bits = v.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xFF) as i32;
    let mant = bits & 0x007F_FFFF;

    if exp == 0xFF {
        // Inf or NaN
        return sign | 0x7C00 | if mant != 0 { 0x0200 } else { 0 };
    }
    let new_exp = exp - 127 + 15;
    if new_exp >= 31 {
        // Clamp overflow to max finite f16 (65504.0) instead of Inf so shaders stay clean.
        return sign | 0x7BFF;
    }
    if new_exp <= 0 {
        if new_exp < -10 {
            return sign;
        }
        let m = (mant | 0x0080_0000) >> (1 - new_exp);
        return sign | ((m + 0x1000) >> 13) as u16;
    }
    let rounded = mant + 0x1000;
    if rounded >= 0x0080_0000 {
        let ne = new_exp + 1;
        if ne >= 31 {
            return sign | 0x7BFF;
        }
        return sign | ((ne as u16) << 10);
    }
    sign | ((new_exp as u16) << 10) | ((rounded >> 13) as u16)
}

#[inline]
fn clamp01(v: f32) -> f32 {
    if v < 0.0 {
        0.0
    } else if v > 1.0 {
        1.0
    } else {
        v
    }
}

/// Packs a unit normal `n` into `R10G10B10A2_UNORM` (`(n * 0.5 + 0.5) * 1023`).
pub fn pack_norm_10_10_10_2(n: [f32; 3]) -> u32 {
    let x = (clamp01(n[0] * 0.5 + 0.5) * 1023.0 + 0.5) as u32 & 0x3FF;
    let y = (clamp01(n[1] * 0.5 + 0.5) * 1023.0 + 0.5) as u32 & 0x3FF;
    let z = (clamp01(n[2] * 0.5 + 0.5) * 1023.0 + 0.5) as u32 & 0x3FF;
    x | (y << 10) | (z << 20) | (3u32 << 30)
}

/// Quantizes 4 non-negative skin weights into `[u8; 4]` summing to exactly `255`.
fn quantize_weights_u8(w: [f32; 4]) -> [u8; 4] {
    let sum = w[0] + w[1] + w[2] + w[3];
    if sum <= 1e-6 {
        return [255, 0, 0, 0];
    }
    let inv = 255.0 / sum;
    let mut out = [0u8; 4];
    let mut scaled = [0.0f32; 4];
    let mut total = 0u16;
    for i in 0..4 {
        let v = (w[i] * inv).clamp(0.0, 255.0);
        scaled[i] = v;
        out[i] = v as u8;
        total += out[i] as u16;
    }
    while total < 255 {
        let mut best_i = 0usize;
        let mut best_frac = -1.0f32;
        for i in 0..4 {
            if out[i] < 255 {
                let frac = scaled[i] - out[i] as f32;
                if frac > best_frac {
                    best_frac = frac;
                    best_i = i;
                }
            }
        }
        out[best_i] += 1;
        scaled[best_i] = out[best_i] as f32;
        total += 1;
    }
    while total > 255 {
        let mut best_i = 0usize;
        for i in 1..4 {
            if out[i] > out[best_i] {
                best_i = i;
            }
        }
        out[best_i] -= 1;
        total -= 1;
    }
    out
}

/// Template metadata extracted from a live `grcVertexDeclaration` + `grcVertexBuffer` so SoA
/// buffer building can be tested purely in unit tests without live game pointers.
#[derive(Clone, Debug)]
pub struct SoaTemplate {
    pub attr_mask: u64,
    pub formats: [u8; 52],
    pub old_offsets: [u32; 52],
    pub strides: [u8; 52],
    pub header_u32: [u32; 32],
    /// Host vertex count (`VCL_VERT_COUNT >> 10`): how many rows the live VB describes.
    pub vert_count: u32,
}

impl SoaTemplate {
    /// Reads a live template from `vdecl` (`grcVertexDeclaration*`) and `vb` (`grcVertexBuffer*`).
    ///
    /// # Safety
    /// Caller must ensure `vdecl` and `vb` are valid live RAGE9 objects.
    pub unsafe fn from_live(vdecl: usize, vb: usize) -> Option<Self> {
        if !plausible(vdecl) || !plausible(vb) {
            return None;
        }
        let vcl = rd::<usize>(vb + nm::VB_CHANNEL_LAYOUT);
        let vb_cpu = rd::<usize>(vb + nm::VB_GPU_ADDR);
        if !plausible(vcl) || !plausible(vb_cpu) {
            return None;
        }
        let attr_mask = rd::<u64>(vdecl + nm::VDECL_ATTR_MASK);
        let mut formats = [0u8; 52];
        let mut old_offsets = [0u32; 52];
        let mut strides = [0u8; 52];
        for ch in 0..52 {
            formats[ch] = rd::<u8>(vdecl + nm::VDECL_FORMATS + ch);
            old_offsets[ch] = rd::<u32>(vcl + nm::VCL_OFFSETS + ch * 4);
            strides[ch] = rd::<u8>(vcl + nm::VCL_STRIDES + ch);
        }
        let mut header_u32 = [0u32; 32];
        for i in 0..32 {
            header_u32[i] = rd::<u32>(vb_cpu + i * 4);
        }
        let vert_count = rd::<u32>(vcl + nm::VCL_VERT_COUNT) >> 10;
        Some(Self { attr_mask, formats, old_offsets, strides, header_u32, vert_count })
    }
}

/// Logs the host VB template and the extents of the host's own position channel next to the
/// vertex-space bounds of the model being installed, so the layout/axis choice can be checked
/// from the log alone.
pub fn log_host_template(tpl: &SoaTemplate, vb_cpu: usize, vs: &[[f32; 3]]) {
    let mut chans = Vec::new();
    for ch in 0..52usize {
        if (tpl.attr_mask & (1u64 << ch)) != 0 && tpl.strides[ch] != 0 {
            chans.push(alloc::format!(
                "{ch}:f{}s{}@{:#x}",
                tpl.formats[ch], tpl.strides[ch], tpl.old_offsets[ch]
            ));
        }
    }
    crate::log!(
        "native_mesh: host template n0={} channels=[{}]",
        tpl.vert_count,
        chans.join(" ")
    );
    let mut hdr = Vec::new();
    for i in 0..32 {
        hdr.push(alloc::format!("{:#x}", tpl.header_u32[i]));
    }
    crate::log!("native_mesh: host header [{}]", hdr.join(" "));
    let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
    for p in vs {
        for a in 0..3 {
            lo[a] = lo[a].min(p[a]);
            hi[a] = hi[a].max(p[a]);
        }
    }
    crate::log!("native_mesh: our vs bounds min={:?} max={:?}", lo, hi);
    // The same bounds as they would be stored under the host's own swizzle mode (the default
    // pack uses mode 0 straight, so these equal the plain bounds), to compare against the host's
    // own decoded position channel below.
    let perm = storage_perm((tpl.header_u32[27] & 3) as usize);
    let (mut slo, mut shi) = ([f32::MAX; 3], [f32::MIN; 3]);
    for p in vs {
        for k in 0..3 {
            let a = perm[k];
            slo[k] = slo[k].min(p[a]);
            shi[k] = shi[k].max(p[a]);
        }
    }
    crate::log!("native_mesh: our vs bounds in storage order min={:?} max={:?}", slo, shi);
    if let Some((mn, mx)) = unsafe { host_pos_extents(tpl, vb_cpu) } {
        crate::log!("native_mesh: host ch0 bounds min={:?} max={:?}", mn, mx);
    }
}

/// Decodes the host's own position channel with its header bounds (the same 24/24/16 decode the
/// mesh shader uses) and returns per-axis extents, which reveal the host's storage axis order.
pub unsafe fn host_pos_extents(tpl: &SoaTemplate, vb_cpu: usize) -> Option<([f32; 3], [f32; 3])> {
    let st = tpl.strides[0] as usize;
    let off = tpl.old_offsets[0] as usize;
    let n0 = tpl.vert_count as usize;
    if st < 8 || n0 == 0 || !plausible(vb_cpu) {
        return None;
    }
    let lo = [
        f32::from_bits(tpl.header_u32[24]),
        f32::from_bits(tpl.header_u32[25]),
        f32::from_bits(tpl.header_u32[26]),
    ];
    let scl = [
        f32::from_bits(tpl.header_u32[28]),
        f32::from_bits(tpl.header_u32[29]),
        f32::from_bits(tpl.header_u32[30]),
    ];
    if scl.iter().any(|s| !s.is_finite() || *s <= 0.0) || lo.iter().any(|s| !s.is_finite()) {
        return None;
    }
    let (mut mn, mut mx) = ([f32::MAX; 3], [f32::MIN; 3]);
    let step = (n0 / 2000).max(1);
    for i in (0..n0).step_by(step) {
        let p = vb_cpu + off + st * i;
        if !safe_readable(p, 8) {
            continue;
        }
        let raw = rd::<[u32; 2]>(p);
        let dec = [
            (raw[0] >> 8) as f32 * scl[0] + lo[0],
            ((raw[0] & 255) | ((raw[1] & 0xFFFF) << 8)) as f32 * scl[1] + lo[1],
            (raw[1] >> 16) as f32 * scl[2] + lo[2],
        ];
        for a in 0..3 {
            mn[a] = mn[a].min(dec[a]);
            mx[a] = mx[a].max(dec[a]);
        }
    }
    Some((mn, mx))
}

/// Diagnostic: logs the geometry's pre-skinning descriptor and any pointers it holds. The mesh
/// shader reads skinned positions out of the buffer this describes, so a copy of the source
/// vertex data kept here would explain an in-place overwrite that never reaches the skinning pass.
unsafe fn dump_preskin(preskin: usize) {
    if !plausible(preskin) || !safe_readable(preskin, 48) {
        crate::log!("native_mesh: preskin={preskin:#x} (unreadable)");
        return;
    }
    let mut words = Vec::new();
    for i in 0..12 {
        words.push(alloc::format!("{:#x}", rd::<u32>(preskin + i * 4)));
    }
    crate::log!("native_mesh: preskin={preskin:#x} words=[{}]", words.join(" "));
    for i in 0..12 {
        let p = rd::<usize>(preskin + i * 4);
        if plausible(p) && safe_readable(p, 16) {
            let mut t = Vec::new();
            for k in 0..4 {
                t.push(alloc::format!("{:#x}", rd::<u32>(p + k * 4)));
            }
            crate::log!("native_mesh: preskin[{i}] -> {p:#x} words=[{}]", t.join(" "));
        }
    }
}

/// Built RAGE9 SoA vertex buffer ready to upload to a native GPU `sgaBuffer`.
#[derive(Clone, Debug)]
pub struct BuiltSoaVb {
    /// Raw buffer bytes (128-byte GPU channel offset table followed by SoA channel streams,
    /// padded to a multiple of 4 bytes).
    pub bytes: Vec<u8>,
    /// Actual vertex count.
    pub vert_count: u32,
    /// Updated `VertexChannelLayout` byte offsets for channels `0..52`.
    pub channel_offsets: [u32; 52],
}

/// Builds a RAGE9 SoA vertex buffer from `asset` matching `tpl`, remapping `.glb` joint indices
/// via `joint_palette` (direct `crSkeleton` bone indices).
pub fn build_rage_soa_vb_from_template(
    asset: &GlbAsset,
    joint_palette: &[u32],
    fallback_bone: u32,
    tpl: &SoaTemplate,
    scale: f32,
    z_offset: f32,
) -> Option<BuiltSoaVb> {
    let n = asset.positions.len();
    if n == 0 || n > u16::MAX as usize {
        return None;
    }

    let base_color = asset
        .materials
        .first()
        .map(|m| m.base_color_factor)
        .unwrap_or([1.0, 1.0, 1.0, 1.0]);

    // Estimate total size: 128-byte header + sum(stride) * n + alignment padding.
    let stride_sum: usize = (0..52)
        .filter(|&ch| (tpl.attr_mask & (1u64 << ch)) != 0)
        .map(|ch| tpl.strides[ch] as usize)
        .sum();
    let mut bytes = Vec::with_capacity(128 + stride_sum * n + 52 * 16);
    // Reserve 128-byte (0x80) GPU channel offset header.
    bytes.resize(128, 0u8);

    let mut channel_offsets = [0u32; 52];

    for ch in 0..52usize {
        if (tpl.attr_mask & (1u64 << ch)) == 0 {
            continue;
        }
        let stride = tpl.strides[ch] as usize;
        if stride == 0 {
            continue;
        }
        // Align each channel stream to 16 bytes (guarantees even byte offset for (off >> 1) << 8).
        let aligned = (bytes.len() + 15) & !15;
        bytes.resize(aligned, 0u8);
        channel_offsets[ch] = aligned as u32;

        match ch {
            // ch0: POSITION
            0 => {
                for i in 0..n {
                    let p = asset.positions[i];
                    let x = p[0] * scale;
                    let y = p[1] * scale;
                    let z = p[2] * scale + z_offset;
                    match stride {
                        8 => {
                            bytes.extend_from_slice(&f32_to_f16(x).to_le_bytes());
                            bytes.extend_from_slice(&f32_to_f16(y).to_le_bytes());
                            bytes.extend_from_slice(&f32_to_f16(z).to_le_bytes());
                            bytes.extend_from_slice(&f32_to_f16(1.0).to_le_bytes());
                        }
                        12 => {
                            bytes.extend_from_slice(&x.to_le_bytes());
                            bytes.extend_from_slice(&y.to_le_bytes());
                            bytes.extend_from_slice(&z.to_le_bytes());
                        }
                        16 => {
                            bytes.extend_from_slice(&x.to_le_bytes());
                            bytes.extend_from_slice(&y.to_le_bytes());
                            bytes.extend_from_slice(&z.to_le_bytes());
                            bytes.extend_from_slice(&1.0f32.to_le_bytes());
                        }
                        _ => bytes.resize(bytes.len() + stride, 0u8),
                    }
                }
            }
            // ch4: NORMAL
            4 => {
                for i in 0..n {
                    let nrm = asset.normals.get(i).copied().unwrap_or([0.0, 0.0, 1.0]);
                    match stride {
                        4 => {
                            bytes.extend_from_slice(&pack_norm_10_10_10_2(nrm).to_le_bytes());
                        }
                        8 => {
                            bytes.extend_from_slice(&f32_to_f16(nrm[0]).to_le_bytes());
                            bytes.extend_from_slice(&f32_to_f16(nrm[1]).to_le_bytes());
                            bytes.extend_from_slice(&f32_to_f16(nrm[2]).to_le_bytes());
                            bytes.extend_from_slice(&f32_to_f16(0.0).to_le_bytes());
                        }
                        12 => {
                            bytes.extend_from_slice(&nrm[0].to_le_bytes());
                            bytes.extend_from_slice(&nrm[1].to_le_bytes());
                            bytes.extend_from_slice(&nrm[2].to_le_bytes());
                        }
                        _ => bytes.resize(bytes.len() + stride, 0u8),
                    }
                }
            }
            // ch16: BLENDWEIGHTS0
            16 => {
                for i in 0..n {
                    let w = asset.weights.get(i).copied().unwrap_or([1.0, 0.0, 0.0, 0.0]);
                    let q = quantize_weights_u8(w);
                    if stride == 4 {
                        bytes.extend_from_slice(&q);
                    } else if stride == 16 {
                        for k in 0..4 {
                            bytes.extend_from_slice(&w[k].to_le_bytes());
                        }
                    } else {
                        bytes.resize(bytes.len() + stride, 0u8);
                    }
                }
            }
            // ch20: BLENDINDICES0 (direct crSkeleton bone indices!)
            20 => {
                for i in 0..n {
                    let j = asset.joints.get(i).copied().unwrap_or([0; 4]);
                    let bi = [
                        joint_palette.get(j[0] as usize).copied().unwrap_or(fallback_bone),
                        joint_palette.get(j[1] as usize).copied().unwrap_or(fallback_bone),
                        joint_palette.get(j[2] as usize).copied().unwrap_or(fallback_bone),
                        joint_palette.get(j[3] as usize).copied().unwrap_or(fallback_bone),
                    ];
                    match stride {
                        16 => {
                            for b in bi {
                                bytes.extend_from_slice(&b.to_le_bytes());
                            }
                        }
                        8 => {
                            for b in bi {
                                bytes.extend_from_slice(&(b.min(u16::MAX as u32) as u16).to_le_bytes());
                            }
                        }
                        4 => {
                            for b in bi {
                                bytes.push(b.min(255) as u8);
                            }
                        }
                        _ => bytes.resize(bytes.len() + stride, 0u8),
                    }
                }
            }
            // ch24: COLOR0 (vertex color modulated by material baseColorFactor)
            24 => {
                for i in 0..n {
                    let c = asset.colors.get(i).copied().unwrap_or([255, 255, 255, 255]);
                    let rgba = [
                        (clamp01((c[0] as f32 / 255.0) * base_color[0]) * 255.0 + 0.5) as u8,
                        (clamp01((c[1] as f32 / 255.0) * base_color[1]) * 255.0 + 0.5) as u8,
                        (clamp01((c[2] as f32 / 255.0) * base_color[2]) * 255.0 + 0.5) as u8,
                        (clamp01((c[3] as f32 / 255.0) * base_color[3]) * 255.0 + 0.5) as u8,
                    ];
                    if stride == 4 {
                        bytes.extend_from_slice(&rgba);
                    } else {
                        bytes.resize(bytes.len() + stride, 0u8);
                    }
                }
            }
            // ch25/26: COLOR1 / COLOR2 (neutral white)
            25 | 26 => {
                if stride == 4 {
                    for _ in 0..n {
                        bytes.extend_from_slice(&[255u8, 255, 255, 255]);
                    }
                } else {
                    bytes.resize(bytes.len() + stride * n, 0u8);
                }
            }
            // ch28/29: TEXCOORD0 / TEXCOORD1
            28 | 29 => {
                for i in 0..n {
                    let uv = asset.uvs.get(i).copied().unwrap_or([0.0, 0.0]);
                    match stride {
                        4 => {
                            bytes.extend_from_slice(&f32_to_f16(uv[0]).to_le_bytes());
                            bytes.extend_from_slice(&f32_to_f16(uv[1]).to_le_bytes());
                        }
                        8 => {
                            bytes.extend_from_slice(&uv[0].to_le_bytes());
                            bytes.extend_from_slice(&uv[1].to_le_bytes());
                        }
                        _ => bytes.resize(bytes.len() + stride, 0u8),
                    }
                }
            }
            // ch33: TANGENT (or float4 extra)
            33 => {
                for i in 0..n {
                    let t = asset.tangents.get(i).copied().unwrap_or([1.0, 0.0, 0.0, 1.0]);
                    match stride {
                        16 => {
                            for k in 0..4 {
                                bytes.extend_from_slice(&t[k].to_le_bytes());
                            }
                        }
                        8 => {
                            for k in 0..4 {
                                bytes.extend_from_slice(&f32_to_f16(t[k]).to_le_bytes());
                            }
                        }
                        4 => {
                            bytes.extend_from_slice(&pack_norm_10_10_10_2([t[0], t[1], t[2]]).to_le_bytes());
                        }
                        _ => bytes.resize(bytes.len() + stride, 0u8),
                    }
                }
            }
            // ch17 (BLENDWEIGHTS1), ch21 (BLENDINDICES1), and any other channels -> zeroed
            _ => {
                bytes.resize(bytes.len() + stride * n, 0u8);
            }
        }
    }

    // Pad total size to multiple of 4 bytes (sgaBuffer stride = 4).
    let final_len = (bytes.len() + 3) & !3;
    bytes.resize(final_len, 0u8);

    // Patch the 128-byte GPU channel offset header (vb_u32[0..32]) by matching each template slot's
    // old byte offset ((word >> 8) * 2) to its channel and rewriting with ((new_off >> 1) << 8) | low_byte.
    for slot in 0..32usize {
        let word = tpl.header_u32[slot];
        if word == 0 {
            continue;
        }
        let old_off = (word >> 8) * 2;
        let low_byte = word & 0xFF;
        let mut patched = word;
        for ch in 0..52usize {
            if (tpl.attr_mask & (1u64 << ch)) != 0 && tpl.old_offsets[ch] == old_off {
                let new_off = channel_offsets[ch];
                patched = ((new_off >> 1) << 8) | low_byte;
                break;
            }
        }
        bytes[slot * 4..slot * 4 + 4].copy_from_slice(&patched.to_le_bytes());
    }

    Some(BuiltSoaVb { bytes, vert_count: n as u32, channel_offsets })
}

// --- Native encoder (shader-verified layout) ------------------------------------------------------

/// Signed axis permutation + translation mapping `.glb` (raw glTF) coordinates onto the
/// skeleton's bind object space, fitted from matched joints.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlbToBind {
    /// `bind[r] = sign[r] * glb[axis[r]] + t[r]`.
    pub axis: [usize; 3],
    pub sign: [f32; 3],
    pub t: [f32; 3],
    /// Mean joint error after the fit (metres).
    pub err: f32,
}

impl GlbToBind {
    pub fn apply(&self, g: [f32; 3]) -> [f32; 3] {
        [
            self.sign[0] * g[self.axis[0]] + self.t[0],
            self.sign[1] * g[self.axis[1]] + self.t[1],
            self.sign[2] * g[self.axis[2]] + self.t[2],
        ]
    }

    pub fn apply_dir(&self, g: [f32; 3]) -> [f32; 3] {
        [self.sign[0] * g[self.axis[0]], self.sign[1] * g[self.axis[1]], self.sign[2] * g[self.axis[2]]]
    }

    /// Whether the mapping mirrors (determinant -1), which reverses triangle winding.
    pub fn mirrors(&self) -> bool {
        let parity = match self.axis {
            [0, 1, 2] | [1, 2, 0] | [2, 0, 1] => 1.0,
            _ => -1.0,
        };
        parity * self.sign[0] * self.sign[1] * self.sign[2] < 0.0
    }

    /// Fits the best of the 48 signed axis permutations (with a least-squares translation) to
    /// `pairs` of (glb position, bind position).
    pub fn fit(pairs: &[([f32; 3], [f32; 3])]) -> Option<Self> {
        if pairs.len() < 3 {
            return None;
        }
        let perms = [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]];
        let mut best: Option<Self> = None;
        for axis in perms {
            for sbits in 0..8u32 {
                let sign = [
                    if sbits & 1 != 0 { -1.0 } else { 1.0 },
                    if sbits & 2 != 0 { -1.0 } else { 1.0 },
                    if sbits & 4 != 0 { -1.0 } else { 1.0 },
                ];
                let n = pairs.len() as f32;
                let mut t = [0.0f32; 3];
                for (g, b) in pairs {
                    for r in 0..3 {
                        t[r] += b[r] - sign[r] * g[axis[r]];
                    }
                }
                for v in &mut t {
                    *v /= n;
                }
                let cand = Self { axis, sign, t, err: 0.0 };
                let mut err = 0.0f32;
                for (g, b) in pairs {
                    let m = cand.apply(*g);
                    err += dist3(m, *b);
                }
                let err = err / n;
                if best.is_none_or(|b| err < b.err) {
                    best = Some(Self { err, ..cand });
                }
            }
        }
        best
    }
}

#[inline]
fn dist3(a: [f32; 3], b: [f32; 3]) -> f32 {
    let (x, y, z) = (a[0] - b[0], a[1] - b[1], a[2] - b[2]);
    glb::sqrt_f32(x * x + y * y + z * z)
}

/// Game bone IDs for the `.glb`'s joints. Like [`glb::retarget_joint_name`], except that in
/// Humanoid14-style rigs (`L_Shoulder` + `L_Elbow` + `L_Wrist`) a `*Shoulder` joint is the upper
/// arm, not the clavicle.
pub fn native_joint_ids(asset: &GlbAsset) -> Vec<Option<u32>> {
    let lower: Vec<String> = asset.joint_names.iter().map(|n| n.to_ascii_lowercase()).collect();
    let has_elbow = lower.iter().any(|n| n.contains("elbow"));
    asset
        .joint_names
        .iter()
        .zip(&lower)
        .map(|(name, l)| {
            // Exact game bone names (our compiled packs carry them, e.g. "SKEL_L_Finger11")
            // hash directly to their bone id; the retarget table only covers foreign
            // conventions. Every consumer re-validates against the live skeleton, so a
            // hash of a non-bone name simply fails to resolve there.
            let id = glb::retarget_joint_name(name).or_else(|| Some(glb::bones::joaat_lower(name)))?;
            if has_elbow && l.contains("shoulder") {
                if id == glb::bones::SKEL_L_CLAVICLE {
                    return Some(glb::bones::SKEL_L_UPPER_ARM);
                }
                if id == glb::bones::SKEL_R_CLAVICLE {
                    return Some(glb::bones::SKEL_R_UPPER_ARM);
                }
            }
            Some(id)
        })
        .collect()
}

/// World position of each `.glb` joint (translation of its inverse bind matrix's inverse).
pub fn glb_joint_positions(asset: &GlbAsset) -> Vec<[f32; 3]> {
    asset
        .inverse_bind_matrices
        .iter()
        .map(|m| {
            let w = crate::bone_rig::affine_inverse(m);
            [w[12], w[13], w[14]]
        })
        .collect()
}

/// Bind object space -> vertex space of the game's ped mesh buffers (X and Z exchanged).
#[inline]
pub fn bind_to_vertex_space(b: [f32; 3]) -> [f32; 3] {
    [b[2], b[1], b[0]]
}

/// For each skeleton bone in `targets`, picks the closest usable entry of `palette` (bone IDs):
/// the bone itself, else its nearest descendant (roll/helper bones), else its nearest ancestor.
/// Returns palette indices and the summed cost (0 = all exact).
pub fn map_to_palette(
    skel: usize,
    palette: &[u32],
    targets: &[Option<usize>],
    parents: &[Option<usize>],
    binds: &[Option<[f32; 3]>],
) -> (Vec<u16>, f32) {
    let pal_bones: Vec<Option<usize>> =
        palette.iter().map(|&id| skeleton_bone_index(skel, id).map(|i| i as usize)).collect();
    let depth_below = |bone: usize, anc: usize| -> Option<usize> {
        let mut cur = bone;
        for d in 0..64 {
            if cur == anc {
                return Some(d);
            }
            cur = parents.get(cur).copied().flatten()?;
        }
        None
    };
    let dist = |a: usize, b: usize| -> f32 {
        match (binds.get(a).copied().flatten(), binds.get(b).copied().flatten()) {
            (Some(p), Some(q)) => dist3(p, q),
            _ => 1.0,
        }
    };
    let mut out = Vec::with_capacity(targets.len());
    let mut total = 0.0f32;
    for t in targets {
        let Some(t) = *t else {
            out.push(0);
            total += 50.0;
            continue;
        };
        let mut best: Option<(f32, usize)> = None;
        for (pi, pb) in pal_bones.iter().enumerate() {
            let Some(pb) = *pb else { continue };
            let cost = if pb == t {
                0.0
            } else if let Some(d) = depth_below(pb, t) {
                d as f32 + dist(pb, t) * 4.0
            } else if let Some(d) = depth_below(t, pb) {
                10.0 + d as f32 + dist(pb, t) * 4.0
            } else {
                100.0 + dist(pb, t) * 10.0
            };
            if best.is_none_or(|b| cost < b.0) {
                best = Some((cost, pi));
            }
        }
        match best {
            Some((c, pi)) => {
                out.push(pi as u16);
                total += c;
            }
            None => {
                out.push(0);
                total += 1000.0;
            }
        }
    }
    (out, total)
}

/// `atan2(y, x)` to about 1e-4 rad (no_std).
fn atan2_approx(y: f32, x: f32) -> f32 {
    use core::f32::consts::{FRAC_PI_2, PI};
    if x == 0.0 && y == 0.0 {
        return 0.0;
    }
    let (ax, ay) = (x.abs(), y.abs());
    let (mn, mx) = if ax < ay { (ax, ay) } else { (ay, ax) };
    let a = mn / mx;
    let s = a * a;
    // Minimax polynomial for atan on [0, 1].
    let mut r = ((-0.046_496_475 * s + 0.159_314_22) * s - 0.327_622_76) * s * a + a;
    if ay > ax {
        r = FRAC_PI_2 - r;
    }
    if x < 0.0 {
        r = PI - r;
    }
    if y < 0.0 {
        -r
    } else {
        r
    }
}

/// Reorders triangles by the Morton code of their centroids so consecutive triangles are
/// neighbours, which packs meshlets far tighter.
pub fn sort_triangles_spatially(positions: &[[f32; 3]], indices: &mut [u32]) {
    let mut lo = [f32::MAX; 3];
    let mut hi = [f32::MIN; 3];
    for p in positions {
        for a in 0..3 {
            lo[a] = lo[a].min(p[a]);
            hi[a] = hi[a].max(p[a]);
        }
    }
    let spread = |x: u32| -> u64 {
        let mut v = x as u64 & 0x1F_FFFF;
        v = (v | v << 32) & 0x1F_0000_0000_FFFF;
        v = (v | v << 16) & 0x1F_0000_FF00_00FF;
        v = (v | v << 8) & 0x100F_00F0_0F00_F00F;
        v = (v | v << 4) & 0x10C3_0C30_C30C_30C3;
        (v | v << 2) & 0x1249_2492_4924_9249
    };
    let mut tris: Vec<(u64, [u32; 3])> = indices
        .chunks_exact(3)
        .map(|t| {
            let mut key = 0u64;
            for a in 0..3 {
                let c = (positions.get(t[0] as usize).map_or(0.0, |p| p[a])
                    + positions.get(t[1] as usize).map_or(0.0, |p| p[a])
                    + positions.get(t[2] as usize).map_or(0.0, |p| p[a]))
                    / 3.0;
                let n = ((c - lo[a]) / (hi[a] - lo[a]).max(1e-6) * 2_097_151.0) as u32;
                key |= spread(n) << a;
            }
            (key, [t[0], t[1], t[2]])
        })
        .collect();
    tris.sort_by_key(|t| t.0);
    for (i, (_, t)) in tris.iter().enumerate() {
        indices[i * 3..i * 3 + 3].copy_from_slice(t);
    }
}

/// Builds a palette (<= 256 RGBA colours) from per-vertex colours quantized to 5 bits per
/// channel, keeping the most frequent ones; returns the palette and each vertex's slot.
pub fn build_color_palette(colors: &[[u8; 4]]) -> (Vec<[u8; 4]>, Vec<usize>) {
    let q = |c: [u8; 4]| ((c[0] as u32 >> 3) << 10) | ((c[1] as u32 >> 3) << 5) | (c[2] as u32 >> 3);
    let mut counts: alloc::collections::BTreeMap<u32, (u32, [u32; 4])> = alloc::collections::BTreeMap::new();
    for &c in colors {
        let e = counts.entry(q(c)).or_insert((0, [0; 4]));
        e.0 += 1;
        for k in 0..4 {
            e.1[k] += c[k] as u32;
        }
    }
    let mut ranked: Vec<(u32, u32, [u8; 4])> = counts
        .iter()
        .map(|(&key, &(n, sum))| (key, n, [0, 1, 2, 3].map(|k| (sum[k] / n.max(1)) as u8)))
        .collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1));
    ranked.truncate(256);
    let pal: Vec<[u8; 4]> = ranked.iter().map(|r| [r.2[0], r.2[1], r.2[2], 255]).collect();
    let slots = colors
        .iter()
        .map(|&c| {
            let key = q(c);
            if let Some(i) = ranked.iter().position(|r| r.0 == key) {
                return i;
            }
            let mut best = (u32::MAX, 0usize);
            for (i, p) in pal.iter().enumerate() {
                let d: u32 = (0..3).map(|k| (p[k] as i32 - c[k] as i32).unsigned_abs().pow(2)).sum();
                if d < best.0 {
                    best = (d, i);
                }
            }
            best.1
        })
        .collect();
    (pal, slots)
}

/// Packs a bind-frame unit normal `n` and tangent `t` into the ped shaders' 32-bit frame
/// (header slot type 1, decl format 41): bit 31 = 1, bit 30 = bitangent sign (set when
/// `sign < 0`), bits 20..29 = tangent angle around the rebuilt normal basis, bits 10..19 / 0..9 =
/// octahedral normal (v, u), each `q * 2 / 1023 - 1`.
pub fn pack_normal_frame(n: [f32; 3], t: Option<[f32; 3]>, sign: f32) -> u32 {
    let l1 = n[0].abs() + n[1].abs() + n[2].abs();
    let (mut u, mut v) = if l1 > 1e-12 { (n[0] / l1, n[1] / l1) } else { (0.0, 0.0) };
    if l1 > 1e-12 && n[2] < 0.0 {
        let (ou, ov) = (u, v);
        u = (1.0 - ov.abs()) * if ou >= 0.0 { 1.0 } else { -1.0 };
        v = (1.0 - ou.abs()) * if ov >= 0.0 { 1.0 } else { -1.0 };
    }
    let q = |x: f32| -> u32 { (((x + 1.0) * 0.5 * 1023.0) + 0.5).clamp(0.0, 1023.0) as u32 };
    let (qu, qv) = (q(u), q(v));
    // Rebuild the normal from the quantized values (the GPU's basis).
    let fq = |q: u32| q as f32 / 1023.0 * 2.0 - 1.0;
    let (uu, vv) = (fq(qu), fq(qv));
    let zz = 1.0 - uu.abs() - vv.abs();
    let tt = (-zz).clamp(0.0, 1.0);
    let xx = uu + if uu >= 0.0 { -tt } else { tt };
    let yy = vv + if vv >= 0.0 { -tt } else { tt };
    let ln = glb::sqrt_f32(xx * xx + yy * yy + zz * zz).max(1e-12);
    let nq = [xx / ln, yy / ln, zz / ln];
    let sgn = if nq[2] >= 0.0 { 1.0 } else { -1.0 };
    let a = -1.0 / (sgn + nq[2]);
    let b = nq[0] * nq[1] * a;
    let b1 = [1.0 + sgn * nq[0] * nq[0] * a, sgn * b, -sgn * nq[0]];
    let b2 = [b, sgn + nq[1] * nq[1] * a, -nq[1]];
    let qa = match t {
        Some(t) => {
            let d1 = -(t[0] * b1[0] + t[1] * b1[1] + t[2] * b1[2]);
            let d2 = t[0] * b2[0] + t[1] * b2[1] + t[2] * b2[2];
            let th = atan2_approx(d2, d1);
            ((((th + core::f32::consts::PI) / (2.0 * core::f32::consts::PI)) * 1023.0 + 0.5) as u32) % 1024
        }
        None => 512, // T = -b1
    };
    (1 << 31) | (if sign < 0.0 { 1 << 30 } else { 0 }) | (qa << 20) | (qv << 10) | qu
}

#[inline]
fn put_u32(bytes: &mut Vec<u8>, v: u32) {
    bytes.extend_from_slice(&v.to_le_bytes());
}

/// Storage slot -> model-axis mapping for the position swizzle mode in header word 27. The mesh
/// shader decodes `localP` from the stored fields `(decX, decY, decZ)` as `(decZ, decY, decX)`
/// for mode 0, `(decY, decZ, decX)` for mode 1, and in order for mode 2. `localP` must be bind
/// space, which is vertex space with x and z swapped, so each mode's slot mapping differs.
fn storage_perm(mode: usize) -> [usize; 3] {
    match mode {
        1 => [0, 2, 1],
        2 => [2, 1, 0],
        _ => [0, 1, 2],
    }
}

/// Builds a vertex buffer for the host channel set in `tpl` from vertex-space positions `vs`,
/// using the shader-verified position quantization (header words 24..31).
///
/// `palette_idx[i]` / `weights[i]` hold up to 4 (palette index, weight) pairs per vertex.
pub fn build_native_vb(
    tpl: &SoaTemplate,
    vs: &[[f32; 3]],
    normals_vs: &[[f32; 3]],
    uvs: &[[f32; 2]],
    colors: &[[u8; 4]],
    palette_idx: &[[u16; 4]],
    weights: &[[f32; 4]],
) -> Option<BuiltSoaVb> {
    let n = vs.len();
    if n == 0 || n > u16::MAX as usize {
        return None;
    }
    let mut lo = [f32::MAX; 3];
    let mut hi = [f32::MIN; 3];
    for p in vs {
        for a in 0..3 {
            lo[a] = lo[a].min(p[a]);
            hi[a] = hi[a].max(p[a]);
        }
    }
    let max_q = [16_777_215.0f32, 16_777_215.0, 65_535.0];
    let mut scale = [0.0f32; 3];
    for a in 0..3 {
        scale[a] = ((hi[a] - lo[a]) / max_q[a]).max(1e-12);
    }

    let stride_sum: usize = (0..52)
        .filter(|&ch| (tpl.attr_mask & (1u64 << ch)) != 0)
        .map(|ch| tpl.strides[ch] as usize)
        .sum();
    let mut bytes = Vec::with_capacity(128 + stride_sum * n + 52 * 16);
    bytes.resize(128, 0u8);
    let mut channel_offsets = [0u32; 52];
    // Header word 27 selects how the shader permutes the three stored position fields when it
    // decodes them (VODKA ped_mesh_common.hlsli 384-402). `vs` is vertex space, whose x/z swap
    // is the bind space the skin matrices expect, and mode 0 decodes `(c, b, a)` — exactly that
    // swap — so the proven encoding (Tifa's fork, working in game) is a straight pack with mode
    // 0. Honouring the host's own mode stays available as `native_swiz` for bisection.
    let swiz = if NATIVE_SWIZ.load(core::sync::atomic::Ordering::Relaxed) {
        (tpl.header_u32[27] & 3) as usize
    } else {
        0
    };
    // Storage slot `k` carries model axis `perm[k]`, so the mode's decode returns bind space.
    let perm = storage_perm(swiz);

    for ch in 0..52usize {
        if (tpl.attr_mask & (1u64 << ch)) == 0 {
            continue;
        }
        let stride = tpl.strides[ch] as usize;
        if stride == 0 {
            continue;
        }
        let aligned = (bytes.len() + 15) & !15;
        bytes.resize(aligned, 0u8);
        channel_offsets[ch] = aligned as u32;
        let fmt = tpl.formats[ch];
        let start = bytes.len();
        match (ch, fmt, stride) {
            (0, _, 8) => {
                for p in vs {
                    let q = |k: usize| -> u32 {
                        let a = perm[k];
                        let v = ((p[a] - lo[a]) / scale[a] + 0.5) as u32;
                        v.min(max_q[a] as u32)
                    };
                    let (a, b, c) = (q(0), q(1), q(2));
                    put_u32(&mut bytes, (a << 8) | (b & 0xFF));
                    put_u32(&mut bytes, ((b >> 8) & 0xFFFF) | (c << 16));
                }
            }
            (4, 24, 4) => {
                for i in 0..n {
                    let nn = normals_vs.get(i).copied().unwrap_or([1.0, 0.0, 0.0]);
                    put_u32(&mut bytes, pack_norm_10_10_10_2(nn));
                }
            }
            (4, 41, 4) => {
                for i in 0..n {
                    let nn = normals_vs.get(i).copied().unwrap_or([0.0, 0.0, 1.0]);
                    put_u32(&mut bytes, pack_normal_frame(nn, None, 1.0));
                }
            }
            // ch9/ch10: 10_10_10_2 or packed-frame tangent/normal channels (never leave zero-filled,
            // as borrowed DiffuseTex shaders may sample them for lighting/tangent space).
            (9 | 10, 24, 4) => {
                for i in 0..n {
                    let nn = normals_vs.get(i).copied().unwrap_or([0.0, 0.0, 1.0]);
                    let up = if nn[2].abs() < 0.9 { [0.0, 0.0, 1.0] } else { [1.0, 0.0, 0.0] };
                    let tx = up[1] * nn[2] - up[2] * nn[1];
                    let ty = up[2] * nn[0] - up[0] * nn[2];
                    let tz = up[0] * nn[1] - up[1] * nn[0];
                    let tl = glb::sqrt_f32(tx * tx + ty * ty + tz * tz).max(1e-6);
                    put_u32(&mut bytes, pack_norm_10_10_10_2([tx / tl, ty / tl, tz / tl]));
                }
            }
            (9 | 10, 41, 4) => {
                for i in 0..n {
                    let nn = normals_vs.get(i).copied().unwrap_or([0.0, 0.0, 1.0]);
                    put_u32(&mut bytes, pack_normal_frame(nn, None, 1.0));
                }
            }
            // ch28 is the outfit shaders' UV set; 29-31 are further UV sets other (e.g. borrowed)
            // shaders may read: all get the same coordinates.
            (28..=31, 38, 4) => {
                let uv_scale = f32::from_bits(tpl.header_u32[31]).max(1e-6);
                for i in 0..n {
                    let uv = uvs.get(i).copied().unwrap_or([0.0, 0.0]);
                    for c in uv {
                        let v = (c / uv_scale).clamp(-1.0, 1.0);
                        bytes.extend_from_slice(&((v * 32767.0) as i16).to_le_bytes());
                    }
                }
            }
            (28..=31, 16, 8) => {
                for i in 0..n {
                    let uv = uvs.get(i).copied().unwrap_or([0.0, 0.0]);
                    bytes.extend_from_slice(&uv[0].to_le_bytes());
                    bytes.extend_from_slice(&uv[1].to_le_bytes());
                }
            }
            (28..=31, _, 8) => {
                // Packed dual-UV (4 x i16, scaled by uv_scale like ch28 fmt=38).
                let uv_scale = f32::from_bits(tpl.header_u32[31]).max(1e-6);
                for i in 0..n {
                    let uv = uvs.get(i).copied().unwrap_or([0.0, 0.0]);
                    for _ in 0..2 {
                        for c in uv {
                            let v = (c / uv_scale).clamp(-1.0, 1.0);
                            bytes.extend_from_slice(&((v * 32767.0) as i16).to_le_bytes());
                        }
                    }
                }
            }
            (16, 28, 4) => {
                for i in 0..n {
                    let w = weights.get(i).copied().unwrap_or([1.0, 0.0, 0.0, 0.0]);
                    bytes.extend_from_slice(&quantize_weights_u8(w));
                }
            }
            (20, 3, 16) | (21, 3, 16) => {
                for i in 0..n {
                    let pi = palette_idx.get(i).copied().unwrap_or([0; 4]);
                    let w = weights.get(i).copied().unwrap_or([1.0, 0.0, 0.0, 0.0]);
                    let dom = pi[0];
                    for k in 0..4 {
                        let idx = if ch == 20 && w[k] > 0.0 { pi[k] } else { dom };
                        put_u32(&mut bytes, idx as u32);
                    }
                }
            }
            (20, _, 4) | (21, _, 4) => {
                for i in 0..n {
                    let pi = palette_idx.get(i).copied().unwrap_or([0; 4]);
                    let w = weights.get(i).copied().unwrap_or([1.0, 0.0, 0.0, 0.0]);
                    let dom = pi[0];
                    for k in 0..4 {
                        let idx = if ch == 20 && w[k] > 0.0 { pi[k] } else { dom };
                        bytes.push(idx.min(255) as u8);
                    }
                }
            }
            (24, 28, 4) => {
                for i in 0..n {
                    bytes.extend_from_slice(&colors.get(i).copied().unwrap_or([255, 255, 255, 255]));
                }
            }
            // ch25 (header slot 12): white, alpha 0. ch26 (slot 13): body-region bytes; region 0
            // means "never culled by the outfit's covered-skin mask".
            (25, 28, 4) => {
                // MID outfit parts (diagnostic): the colour may come from this channel there.
                let mid = NATIVE_COMP_SLOT.load(core::sync::atomic::Ordering::Relaxed) == nm::COMP_DRW_MID
                    && NATIVE_MID_CH25.load(core::sync::atomic::Ordering::Relaxed);
                for i in 0..n {
                    if mid {
                        let c = colors.get(i).copied().unwrap_or([255, 255, 255, 255]);
                        bytes.extend_from_slice(&[c[0], c[1], c[2], 255]);
                    } else {
                        bytes.extend_from_slice(&[255, 255, 255, 0]);
                    }
                }
            }
            (26, 28, 4) => bytes.resize(start + 4 * n, 0u8),
            _ => bytes.resize(start + stride * n, 0u8),
        }
        debug_assert_eq!(bytes.len(), start + stride * n);
    }

    // Drop-in layout: keep the host's own channel offsets and row count. Anything that captured
    // the host VB's descriptors at load time (the skinning pass included) then reads our data at
    // the addresses it already knows, and rows past our vertex count repeat the last vertex.
    let host_layout = NATIVE_HOST_LAYOUT.load(core::sync::atomic::Ordering::Relaxed)
        && tpl.vert_count as usize >= n
        && (0..52usize).all(|ch| {
            (tpl.attr_mask & (1u64 << ch)) == 0
                || tpl.strides[ch] == 0
                || tpl.old_offsets[ch] >= 128
        });
    if host_layout {
        let n0 = tpl.vert_count as usize;
        let mut end = 128usize;
        for ch in 0..52usize {
            if (tpl.attr_mask & (1u64 << ch)) != 0 && tpl.strides[ch] != 0 {
                end = end.max(tpl.old_offsets[ch] as usize + tpl.strides[ch] as usize * n0);
            }
        }
        let mut out = alloc::vec![0u8; end];
        let mut placed = 0usize;
        for ch in 0..52usize {
            let st = tpl.strides[ch] as usize;
            let src = channel_offsets[ch] as usize;
            if (tpl.attr_mask & (1u64 << ch)) == 0 || st == 0 || src == 0 {
                continue;
            }
            let dst = tpl.old_offsets[ch] as usize;
            if dst + st * n > out.len() || src + st * n > bytes.len() {
                continue;
            }
            for i in 0..n0 {
                let s = src + st * if i < n { i } else { n - 1 };
                let d = dst + st * i;
                out[d..d + st].copy_from_slice(&bytes[s..s + st]);
            }
            channel_offsets[ch] = dst as u32;
            placed += 1;
        }
        crate::log!(
            "native_mesh: host layout: {placed} channels at host offsets, {n} verts padded to {n0}, {} bytes",
            out.len()
        );
        bytes = out;
    }

    let final_len = if host_layout { bytes.len() } else { (bytes.len() + 3) & !3 };
    bytes.resize(final_len, 0u8);

    // Header: channel table words rewritten to the new offsets; quantization words 24..31.
    for slot in 0..23usize {
        let word = tpl.header_u32[slot];
        let mut patched = word;
        if word != 0 {
            let old_off = (word >> 8) * 2;
            let low_byte = word & 0xFF;
            for ch in 0..52usize {
                if (tpl.attr_mask & (1u64 << ch)) != 0 && tpl.old_offsets[ch] == old_off {
                    patched = ((channel_offsets[ch] >> 1) << 8) | low_byte;
                    break;
                }
            }
        }
        bytes[slot * 4..slot * 4 + 4].copy_from_slice(&patched.to_le_bytes());
    }
    let hdr_f = [lo[0], lo[1], lo[2]];
    bytes[23 * 4..24 * 4].copy_from_slice(&tpl.header_u32[23].to_le_bytes());
    for a in 0..3 {
        let m = perm[a];
        bytes[(24 + a) * 4..(25 + a) * 4].copy_from_slice(&hdr_f[m].to_le_bytes());
        bytes[(28 + a) * 4..(29 + a) * 4].copy_from_slice(&scale[m].to_le_bytes());
    }
    bytes[27 * 4..28 * 4].copy_from_slice(&(swiz as u32).to_le_bytes());
    bytes[31 * 4..32 * 4].copy_from_slice(&tpl.header_u32[31].to_le_bytes());

    Some(BuiltSoaVb { bytes, vert_count: n as u32, channel_offsets })
}

/// Builds a RAGE9 SoA vertex buffer from `asset` using a live `crSkeleton`, `grcVertexDeclaration`,
/// and `grcVertexBuffer` template.
pub fn build_rage_soa_vb(
    asset: &GlbAsset,
    skel: usize,
    template_vdecl: usize,
    template_vb: usize,
    scale: f32,
    z_offset: f32,
) -> Option<BuiltSoaVb> {
    let tpl = unsafe { SoaTemplate::from_live(template_vdecl, template_vb)? };
    let fallback_bone = skeleton_bone_index(skel, nm::BONE_PELVIS)
        .or_else(|| skeleton_bone_index(skel, nm::BONE_ROOT))
        .unwrap_or(0) as u32;
    let joint_palette: Vec<u32> = asset
        .joint_names
        .iter()
        .map(|name| {
            glb::retarget_joint_name(name)
                .and_then(|bone_id| skeleton_bone_index(skel, bone_id))
                .map(|idx| idx as u32)
                .unwrap_or(fallback_bone)
        })
        .collect();
    build_rage_soa_vb_from_template(asset, &joint_palette, fallback_bone, &tpl, scale, z_offset)
}

/// Builds the raw GPU meshlet buffer (`Vec<u32>`) and 64-bit `MeshletData::MD_HEADER` word
/// matching RAGE9's live meshlet layout:
/// - `u32[0] = 0x8000_0000 | meshlet_count`
/// - `u32[1] = total_prims`
/// - `u32[2] = total_verts`
/// - `meshlet_count * 4 u32`: per-meshlet 16-byte descriptors
/// - `total_prims u32`: packed local triangle indices `v0 | (v1 << 7) | (v2 << 14)`
/// - `ceil(total_verts / 2) u32`: packed `u16` global vertex indices (2 per dword)
pub fn build_rage_meshlet_buf(pack: &NativeMeshPack) -> Option<(Vec<u32>, u64)> {
    let mcnt = pack.meshlets.len();
    if mcnt == 0 || mcnt > 0x7FFF || pack.vertices.len() > u16::MAX as usize {
        return None;
    }

    let mut total_prims: u32 = 0;
    let mut total_verts: u32 = 0;
    for m in &pack.meshlets {
        let vc = m.vertex_indices.len();
        let pc = m.local_triangles.len();
        if vc == 0 || vc > 128 || pc == 0 || pc > 128 {
            return None;
        }
        total_prims = total_prims.checked_add(pc as u32)?;
        total_verts = total_verts.checked_add(vc as u32)?;
    }

    let vert_dwords = (total_verts as usize + 1) / 2;
    let mut out = Vec::with_capacity(3 + mcnt * 4 + total_prims as usize + vert_dwords);

    out.push(0x8000_0000u32 | (mcnt as u32));
    out.push(total_prims);
    out.push(total_verts);

    let mut prim_off: u32 = 0;
    let mut vert_off: u32 = 0;
    for m in &pack.meshlets {
        let vc = m.vertex_indices.len() as u32;
        let pc = m.local_triangles.len() as u32;
        // Generous bounding radius (>= 2.0m) + neutral center + disabled cone culling so RAGE9
        // never frustum-culls or cone-culls our skinned meshlets.
        let radius = m.bounding_sphere[3].max(2.0);
        let r_f16 = f32_to_f16(radius) as u32;
        let w0 = ((vc - 1) & 0x7F) | (((pc - 1) & 0x7F) << 7) | (r_f16 << 16);
        let w1 = (prim_off << 16) | (vert_off & 0xFFFF);
        let w2 = 0x007F_F7FFu32;
        let w3 = 0x7DF0_0809u32;
        out.push(w0);
        out.push(w1);
        out.push(w2);
        out.push(w3);
        prim_off += pc;
        vert_off += vc;
    }

    for m in &pack.meshlets {
        for tri in &m.local_triangles {
            let packed = (tri[0] as u32 & 0x7F)
                | ((tri[1] as u32 & 0x7F) << 7)
                | ((tri[2] as u32 & 0x7F) << 14);
            out.push(packed);
        }
    }

    let mut pending_lo: Option<u16> = None;
    for m in &pack.meshlets {
        for &vi in &m.vertex_indices {
            let v16 = vi as u16;
            if let Some(lo) = pending_lo.take() {
                out.push((lo as u32) | ((v16 as u32) << 16));
            } else {
                pending_lo = Some(v16);
            }
        }
    }
    if let Some(lo) = pending_lo {
        out.push(lo as u32);
    }

    let md_header: u64 = ((mcnt as u64) & 0x7FFF)
        | (((total_prims as u64) & 0x7F_FFFF) << 16)
        | (((total_verts as u64) & 0x7F_FFFF) << 40);

    Some((out, md_header))
}

#[repr(C)]
struct SgaBufferInitData {
    src_data: *const u8,
    src_size: usize,
    existing_ptr: usize,
    pad: [u64; 2],
}

/// Allocates a native RAGE9 GPU `sgaBuffer` with a valid `ID3D12Resource` and bindless SRV
/// descriptor by calling `sgaBuffer::Create` (`0x6EBAA0`) with flags & format cloned from
/// `template_buf`.
///
/// # Safety
/// `template_buf` must be a valid live `sgaBuffer*` (or `grcVertexBuffer*`).
pub unsafe fn create_sga_buffer_from_template(
    template_buf: usize,
    data: &[u8],
    elem_stride: u32,
) -> Option<usize> {
    if !plausible(template_buf) || data.is_empty() || elem_stride == 0 {
        return None;
    }
    let elem_count = (data.len() / elem_stride as usize) as u32;
    if elem_count == 0 {
        return None;
    }
    let flags = (rd::<u16>(template_buf + nm::SGA_BUF_FLAGS) as u32) | 0x88;
    let w10 = rd::<u16>(template_buf + nm::SGA_BUF_TYPE_FMT);
    let mem_type = (w10 & 3) as u32;
    let a6 = ((w10 >> 3) & 3) as u8;
    let fmt = ((w10 >> 7) & 0x3F) as u8;

    let init = SgaBufferInitData {
        src_data: data.as_ptr(),
        src_size: data.len(),
        existing_ptr: 0,
        pad: [0; 2],
    };

    type CreateFn = unsafe extern "C" fn(
        u32,
        u32,
        u32,
        *const SgaBufferInitData,
        u32,
        u8,
        u8,
        u8,
        *const u8,
    ) -> usize;
    let create: CreateFn = core::mem::transmute(game_addr(g::SGA_BUFFER_CREATE.rva));
    let buf = create(
        elem_count,
        elem_stride,
        mem_type,
        &init,
        flags,
        a6,
        fmt,
        0,
        core::ptr::null(),
    );
    if !plausible(buf) {
        return None;
    }
    let gpu_va = rd::<usize>(buf + nm::SGA_BUF_GPU_ADDR);
    let view = rd::<usize>(buf + nm::SGA_BUF_VIEW);
    if !plausible(gpu_va) || !plausible(view) {
        return None;
    }
    Some(buf)
}

#[derive(Clone, Debug)]
struct SavedCompLods {
    entry_addr: usize,
    orig_drw_mid: usize,
    orig_sg_mid: usize,
    orig_drw_low: usize,
    orig_sg_low: usize,
}

/// One host component's in-place patch (multi-part installs), with everything needed to undo it.
struct HostPatch {
    vb_cpu: usize,
    vb_backup: Vec<u8>,
    md_cpu: usize,
    md_backup: Vec<u8>,
    vcl: usize,
    vcl_offsets: [u32; 52],
    vcl_count: u32,
    meshlet_data: usize,
    md_header: u64,
    /// What the install wrote; restore only touches buffers still holding it (a streamed-out
    /// drawable's memory may already belong to something else).
    installed_header: u64,
    installed_vb_head: [u8; 64],
}

impl HostPatch {
    fn live(&self) -> bool {
        let ok = |a: usize, n: usize| safe_readable(a, n);
        ok(self.meshlet_data + nm::MD_HEADER, 8)
            && unsafe { rd::<u64>(self.meshlet_data + nm::MD_HEADER) } == self.installed_header
            && ok(self.vb_cpu, 64)
            && unsafe { core::slice::from_raw_parts(self.vb_cpu as *const u8, 64) } == &self.installed_vb_head[..]
    }

    fn restore(&self) {
        if !self.live() {
            crate::log!("native_mesh: host at {:#x} no longer holds our mesh; not restoring", self.vb_cpu);
            return;
        }
        unsafe {
            core::ptr::copy_nonoverlapping(self.vb_backup.as_ptr(), self.vb_cpu as *mut u8, self.vb_backup.len());
            core::ptr::copy_nonoverlapping(self.md_backup.as_ptr(), self.md_cpu as *mut u8, self.md_backup.len());
            for ch in 0..52 {
                wr::<u32>(self.vcl + nm::VCL_OFFSETS + ch * 4, self.vcl_offsets[ch]);
            }
            wr::<u32>(self.vcl + nm::VCL_VERT_COUNT, self.vcl_count);
            wr::<u64>(self.meshlet_data + nm::MD_HEADER, self.md_header);
        }
    }
}

#[derive(Clone, Debug)]
struct SavedVbFull {
    vb: usize,
    vcl: usize,
    orig_elem_count: u32,
    orig_cpu_ptr: usize,
    orig_d3d_res: usize,
    orig_view: usize,
    orig_gpu_va: usize,
    orig_vcl_offsets: [u32; 52],
    orig_vcl_vert_count: u32,
}

/// Single-host install: one ped render data's component table as patched (hide other
/// components + point the host entry's MID/LOW LODs at the swapped drawable). The ped rebuilds
/// and reorders this table when its outfit streams (same drawables, different slot indices),
/// so the patch is keyed by the host drawable pointer and re-applied at its current index.
#[derive(Clone, Debug)]
struct HostRdPatch {
    rd_ptr: usize,
    host_drw: usize,
    hide: bool,
    /// Entry table the saved originals below belong to.
    table: usize,
    keep_idx: usize,
    entry_addr: usize,
    /// Original hidden mask / low-LOD count of this render data (before our first patch).
    orig_mask: [u32; 2],
    orig_low_lod: i32,
    /// Mask we last wrote; a different current mask means the game rewrote it.
    applied_mask: [u32; 2],
    /// Original flags by entry address for every entry we have touched.
    orig_flags: Vec<(usize, u8)>,
    /// Original (drw_mid, sg_mid, drw_low, sg_low) of the host entry we repointed.
    orig_lod: [usize; 4],
}

impl HostRdPatch {
    fn new(rd_ptr: usize, host_drw: usize, hide: bool) -> Self {
        let orig_mask = unsafe { rd::<[u32; 2]>(rd_ptr + nm::RD_HIDDEN_MASK) };
        let orig_low_lod = unsafe { rd::<i32>(rd_ptr + nm::RD_LOW_LOD_COUNT) };
        Self {
            rd_ptr,
            host_drw,
            hide,
            table: 0,
            keep_idx: 0,
            entry_addr: 0,
            orig_mask,
            orig_low_lod,
            applied_mask: orig_mask,
            orig_flags: Vec::new(),
            orig_lod: [0; 4],
        }
    }

    /// Patches this render data: hides every component but the host (when `hide`) and points
    /// the host entry's MID/LOW LODs at `host_drw`. `reindexed` means the host moved to another
    /// entry, whose LOD pointers are captured as originals.
    fn apply(&mut self, entries_ptr: usize, comp_count: usize, keep_idx: usize, reindexed: bool) {
        let entry = entries_ptr + keep_idx * nm::COMP_ENTRY_STRIDE;
        unsafe {
            if self.table != entries_ptr {
                // A rebuilt table: its entries are stock, capture them fresh.
                self.orig_flags.clear();
            }
            if reindexed || self.entry_addr != entry {
                self.orig_lod = [
                    rd::<usize>(entry + nm::COMP_DRW_MID),
                    rd::<usize>(entry + nm::COMP_SG_MID),
                    rd::<usize>(entry + nm::COMP_DRW_LOW),
                    rd::<usize>(entry + nm::COMP_SG_LOW),
                ];
            }
            if self.hide {
                for i in 0..comp_count {
                    let e = entries_ptr + i * nm::COMP_ENTRY_STRIDE;
                    let cur = rd::<u8>(e + nm::COMP_FLAGS);
                    let orig = match self.orig_flags.iter().find(|(a, _)| *a == e) {
                        Some(&(_, f)) => f,
                        None => {
                            self.orig_flags.push((e, cur));
                            cur
                        }
                    };
                    let want = if i == keep_idx { orig } else { orig & !1u8 };
                    if cur != want {
                        wr::<u8>(e + nm::COMP_FLAGS, want);
                    }
                }
                let mut mask = compute_hidden_mask(self.orig_mask, comp_count, Some(keep_idx));
                mask[keep_idx >> 5] &= !(1u32 << (keep_idx & 31));
                wr::<[u32; 2]>(self.rd_ptr + nm::RD_HIDDEN_MASK, mask);
                self.applied_mask = mask;
                wr::<i32>(self.rd_ptr + nm::RD_LOW_LOD_COUNT, 0);
            }
            let hd_sg = rd::<usize>(entry + nm::COMP_SG_HD);
            wr::<usize>(entry + nm::COMP_DRW_MID, self.host_drw);
            wr::<usize>(entry + nm::COMP_DRW_LOW, self.host_drw);
            if plausible(hd_sg) {
                wr::<usize>(entry + nm::COMP_SG_MID, hd_sg);
                wr::<usize>(entry + nm::COMP_SG_LOW, hd_sg);
            }
            self.keep_idx = keep_idx;
            self.entry_addr = entry;
            self.table = entries_ptr;
        }
    }

    /// Restores this render data's visibility and the host entry's LOD pointers. Writes into the
    /// entry table only while it is still the exact table that was patched: a rebuilt table's
    /// entries are already stock (the saved addresses may be freed memory).
    fn restore(&self) {
        if !plausible(self.rd_ptr) || !safe_readable(self.rd_ptr + nm::RD_HIDDEN_MASK, 8) {
            return;
        }
        let same_table = safe_readable(self.rd_ptr + nm::RD_COMP_COUNT, 8)
            && unsafe { rd::<usize>(self.rd_ptr + nm::RD_COMP_ENTRIES) } == self.table
            && self.table != 0;
        unsafe {
            if same_table {
                let hd = rd::<usize>(self.entry_addr + nm::COMP_DRW_HD);
                if hd == self.host_drw {
                    wr::<usize>(self.entry_addr + nm::COMP_DRW_MID, self.orig_lod[0]);
                    wr::<usize>(self.entry_addr + nm::COMP_SG_MID, self.orig_lod[1]);
                    wr::<usize>(self.entry_addr + nm::COMP_DRW_LOW, self.orig_lod[2]);
                    wr::<usize>(self.entry_addr + nm::COMP_SG_LOW, self.orig_lod[3]);
                }
                for &(addr, flags) in &self.orig_flags {
                    wr::<u8>(addr + nm::COMP_FLAGS, flags);
                }
            }
            // Only undo the render-data fields if they still hold what we wrote (the struct
            // may have been freed and reused if the ped re-streamed).
            if rd::<[u32; 2]>(self.rd_ptr + nm::RD_HIDDEN_MASK) == self.applied_mask {
                wr::<[u32; 2]>(self.rd_ptr + nm::RD_HIDDEN_MASK, self.orig_mask);
            }
            if rd::<i32>(self.rd_ptr + nm::RD_LOW_LOD_COUNT) == 0 && self.orig_low_lod != 0 {
                wr::<i32>(self.rd_ptr + nm::RD_LOW_LOD_COUNT, self.orig_low_lod);
            }
        }
    }
}

/// Index of the component entry in `entries_ptr`'s table whose HD drawable is `host_drw`.
fn find_host_entry(entries_ptr: usize, comp_count: usize, host_drw: usize) -> Option<usize> {
    if !plausible(entries_ptr)
        || comp_count == 0
        || !safe_readable(entries_ptr, comp_count * nm::COMP_ENTRY_STRIDE)
    {
        return None;
    }
    for i in 0..comp_count {
        let e = entries_ptr + i * nm::COMP_ENTRY_STRIDE;
        if unsafe { rd::<usize>(e + nm::COMP_DRW_HD) } == host_drw {
            return Some(i);
        }
    }
    None
}

/// Active native RAGE9 `.glb` mesh swap on a live ped. Restores every patched buffer,
/// component visibility flag, LOD pointer, model geometry count, and shader texture cleanly
/// on [`NativePedMeshSwap::restore`].
pub struct NativePedMeshSwap {
    /// Extra drawables hidden by bucket mask (render-data paths): (drawable, original masks).
    hidden_drawables: Vec<(usize, [u32; 4])>,
    /// Components whose geometries were silenced (meshlet header count 0): (MeshletData, header).
    killed: Vec<(usize, u64)>,
    /// Multi-part installs: one in-place patch per host component.
    parts: Vec<HostPatch>,
    /// Cached palette maps rewritten for our palette: (address, original u16 entries).
    palmap_backup: Vec<(usize, Vec<u16>)>,
    /// (direct drawable, original bucket masks) when `NATIVE_HIDE_DIRECT` hid it.
    direct_backup: Option<(usize, [u32; 4])>,
    /// Our bone-ID palette installed on the host model (kept alive while patched).
    own_palette: Option<Vec<u32>>,
    /// Original host palette as skeleton bone indices (for finding per-ped cached palette maps).
    pub orig_pal_u16: Vec<u16>,
    /// Installed `own_palette` as skeleton bone indices (written into each ped's cached palette map).
    pub own_pal_u16: Vec<u16>,
    /// In-place mode: (vb cpu, original vb bytes, meshlet cpu, original meshlet bytes).
    in_place_backup: Option<(usize, Vec<u8>, usize, Vec<u8>)>,
    orig_palette_ptr: usize,
    orig_matrix_count: u16,
    pub ped_ptr: usize,
    /// Components that host the mesh (multi-part installs); every other component is hidden.
    pub hosts: Vec<usize>,
    pub host_comp_idx: usize,
    pub host_drw: usize,
    pub host_sgs: Vec<usize>,
    comp_guard: PedComponentGuard,
    saved_lods: Vec<SavedCompLods>,
    /// Single-host install: per-render-data component hide/LOD patches, tracked by the host
    /// drawable pointer because the ped rebuilds and reorders its component table.
    host_rds: Vec<HostRdPatch>,
    /// Whether the component patches hide every other component.
    hide_others: bool,
    /// Meshlet header we installed (re-asserted after a stream reset).
    new_md_hdr: u64,
    /// Single-host install: the patched `grmGeometry*` (for diagnostics).
    geom: usize,
    model: usize,
    orig_model_geom_count: u16,
    saved_vb: SavedVbFull,
    meshlet_data: usize,
    orig_md_buf: usize,
    orig_md_header: u64,
    #[allow(dead_code)]
    new_vb_sga_buf: usize,
    #[allow(dead_code)]
    new_md_sga_buf: usize,
    pending_tex: Option<RuntimeTexture>,
    /// Flat normal map and neutral specular map replacing the host's (skin/cloth detail).
    pending_aux: [Option<RuntimeTexture>; 2],
    tex_bound: bool,
    /// The texture set bound in `tick_texture`, kept so a shader group the ped adopts after a
    /// render-data rebuild receives the same textures.
    bound_tex: Option<TextureBindings>,
    tex_backup: ShaderTextureBackup,
}

/// Offset of the `u32` bone-ID palette pointer in `grmModel` (sorted ascending, length
/// `MODEL_MATRIX_COUNT`); skinned vertex indices index into this palette.
pub const MODEL_BONE_PALETTE: usize = 0x28;

/// Returns the palette (bone IDs) of `model`.
pub fn model_palette(model: usize) -> Vec<u32> {
    let (Some(pal), Some(cnt)) = (rd_chk::<usize>(model + MODEL_BONE_PALETTE), rd_chk::<u16>(model + nm::MODEL_MATRIX_COUNT)) else {
        return Vec::new();
    };
    let cnt = cnt as usize;
    if !plausible(pal) || cnt == 0 || cnt > 1024 || !safe_readable(pal, cnt * 4) {
        return Vec::new();
    }
    (0..cnt).map(|k| unsafe { rd::<u32>(pal + k * 4) }).collect()
}

/// Returns the bone-palette length of `drw`'s first LOD0 model (0 if unreadable).
pub fn drawable_palette_len(drw: usize) -> usize {
    // Checked reads: called on drawables that may have streamed out (freed) since the scan.
    let Some(lod0) = rd_chk::<usize>(drw + nm::DRAWABLE_LODS) else { return 0 };
    let Some(models) = rd_chk::<usize>(lod0 + nm::LOD_MODELS) else { return 0 };
    let Some(model) = rd_chk::<usize>(models) else { return 0 };
    let (Some(pal), Some(cnt)) = (rd_chk::<usize>(model + MODEL_BONE_PALETTE), rd_chk::<u16>(model + nm::MODEL_MATRIX_COUNT)) else {
        return 0;
    };
    let cnt = cnt as usize;
    if !plausible(pal) || cnt > 1024 {
        return 0;
    }
    cnt
}

/// Index of `bone_id` in `model`'s bone palette.
pub fn model_palette_index(model: usize, bone_id: u32) -> Option<usize> {
    model_palette(model).iter().position(|&b| b == bone_id)
}

/// Constant per-vertex visibility region written into our meshlet header (toml `native_region`;
/// `u32::MAX` = per-vertex from the first bone index, like the game's own meshes).
pub static NATIVE_REGION: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(u32::MAX);

/// Test: keep the host's original meshlet buffer and header (toml `native_skip_md`).
pub static NATIVE_SKIP_MD: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Hide the draw handler's own drawable (`dh + DH_DRAWABLE`) during swaps (toml `native_hide_direct`).
pub static NATIVE_HIDE_DIRECT: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Forces the host component index (toml `native_host`).
pub static NATIVE_HOST: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(u32::MAX);

/// Test: forces every vertex's palette index (toml `native_force_index`).
pub static NATIVE_FORCE_INDEX: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(u32::MAX);

/// Render-data drawable paths hidden during swaps (toml `native_hide_drawables =
/// "0x150,0x158,0xa0+0xa8"`); unused slots are `(usize::MAX, _)`.
pub static NATIVE_HIDE_PATHS: PathSlot = PathSlot::new();
/// Which outfit detail level [`NativePedMeshSwap::install_multi`] patches: the offset of the
/// drawable in a component entry (`COMP_DRW_HD`, `COMP_DRW_MID` or `COMP_DRW_LOW`).
/// Write vertex colours into channel 25 of MID installs (diagnostic).
pub static NATIVE_MID_CH25: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
pub static NATIVE_COMP_SLOT: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(nm::COMP_DRW_HD);

/// A tiny lock-free holder for up to 8 render-data paths.
pub struct PathSlot(core::sync::atomic::AtomicUsize, core::cell::UnsafeCell<[(usize, usize); 8]>);
unsafe impl Sync for PathSlot {}
impl PathSlot {
    pub const fn new() -> Self {
        Self(core::sync::atomic::AtomicUsize::new(0), core::cell::UnsafeCell::new([(usize::MAX, usize::MAX); 8]))
    }
    /// Replaces the paths (called from the mod's frame thread only).
    pub fn set(&self, paths: &[(usize, usize)]) {
        let mut v = [(usize::MAX, usize::MAX); 8];
        for (i, p) in paths.iter().take(8).enumerate() {
            v[i] = *p;
        }
        unsafe { *self.1.get() = v };
        self.0.store(paths.len().min(8), core::sync::atomic::Ordering::Release);
    }
    pub fn lock_or_default(&self) -> &[(usize, usize); 8] {
        unsafe { &*self.1.get() }
    }
}

/// Bit mask of components whose geometries are silenced during swaps (toml `native_kill_comps`).
pub static NATIVE_KILL_MASK: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Bit mask of components allowed as multi-part hosts (toml `native_hosts = "7,6"`; 0 = any).
pub static NATIVE_HOSTS_MASK: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Use the multi-part install (toml `native_multi`, default on).
pub static NATIVE_MULTI: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);

/// Minimal native swap (toml `native_minimal`): only the buffers are written; no texture binding,
/// LOD repointing or geometry-count change.
pub static NATIVE_MINIMAL: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Whether native swaps hide the ped's other components (toml `native_hide_others`, default on).
pub static NATIVE_HIDE_OTHERS: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);

/// Whether native swaps overwrite the host's existing buffers in place (toml
/// `native_in_place`, default on) instead of allocating new ones.
pub static NATIVE_IN_PLACE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);

/// Whether native swaps install their own bone palette on the host model (toml
/// `native_own_palette`, default on).
pub static NATIVE_OWN_PALETTE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);

/// Reverses the automatic triangle-winding choice of native swaps (toml `native_flip_winding`).
pub static NATIVE_FLIP_WINDING: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Whether native swaps write their vertex buffer in the host's own channel layout: the host's
/// channel offsets and row count, padded rows repeating the last vertex (toml
/// `native_host_layout`, default on). In-place overwrites must stay readable by consumers that
/// captured the host's descriptors at load time, which a densely repacked buffer is not.
pub static NATIVE_HOST_LAYOUT: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);

/// Whether native swaps honour the host vertex buffer's own position swizzle mode (toml
/// `native_swiz`, default off). Off packs positions straight with mode 0, the encoding Tifa's
/// fork uses in game; on is a bisection variant for hosts whose header uses another mode.
pub static NATIVE_SWIZ: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Diagnostic: bind every vertex rigidly to palette slot 0 with full weight (toml
/// `native_rigid`). A swap that still distorts with this set proves the joint/weight mapping is
/// not the cause.
pub static NATIVE_RIGID: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Picks the host component whose model palette best covers `targets` (skeleton bones of the
/// `.glb` joints), among components with a real skinned, meshlet-backed geometry. Returns
/// `(comp_idx, drw, model, geom, shader_groups, joint -> palette index)`.
fn choose_host_component(
    dh: usize,
    skel: usize,
    targets: &[Option<usize>],
    parents: &[Option<usize>],
    binds: &[Option<[f32; 3]>],
) -> Option<(usize, usize, usize, usize, Vec<usize>, Vec<u16>)> {
    let rd_ptr = *render_data_ptrs(dh).first()?;
    let comp_count = (unsafe { rd::<u32>(rd_ptr + nm::RD_COMP_COUNT) } as usize).min(MAX_PED_COMPONENTS);
    let entries_ptr = unsafe { rd::<usize>(rd_ptr + nm::RD_COMP_ENTRIES) };
    if comp_count == 0 || !plausible(entries_ptr) {
        return None;
    }
    let mut best: Option<(f32, usize, usize, usize, usize, Vec<usize>, Vec<u16>)> = None;
    for i in 0..comp_count {
        let entry = entries_ptr + i * nm::COMP_ENTRY_STRIDE;
        let drw = unsafe { rd::<usize>(entry + nm::COMP_DRW_HD) };
        if !plausible(drw) {
            continue;
        }
        let lod0 = unsafe { rd::<usize>(drw + nm::DRAWABLE_LODS) };
        if !plausible(lod0) {
            continue;
        }
        let models = unsafe { rd::<usize>(lod0 + nm::LOD_MODELS) };
        if !plausible(models) || unsafe { rd::<u16>(lod0 + nm::LOD_COUNT) } == 0 {
            continue;
        }
        let model = unsafe { rd::<usize>(models) };
        let geoms = unsafe { rd::<usize>(model + nm::MODEL_GEOMS) };
        if !plausible(model) || !plausible(geoms) {
            continue;
        }
        let geom = unsafe { rd::<usize>(geoms) };
        let Some(gd) = inspect_geometry(geom) else { continue };
        if !gd.has_meshlets() || !plausible(gd.vb) || !plausible(gd.vdecl) {
            continue;
        }
        let need = (1u64 << 0) | (1u64 << 16) | (1u64 << 20);
        if (gd.attr_mask & need) != need {
            continue;
        }
        let vcl = unsafe { rd::<usize>(gd.vb + nm::VB_CHANNEL_LAYOUT) };
        if !plausible(vcl) {
            continue;
        }
        let vcount = unsafe { rd::<u32>(vcl + nm::VCL_VERT_COUNT) } >> 10;
        let st20 = unsafe { rd::<u8>(vcl + nm::VCL_STRIDES + 20) };
        let pos_stride = unsafe { rd::<u8>(vcl + nm::VCL_STRIDES) };
        if vcount < 1000 || pos_stride != 8 || (st20 != 16 && st20 != 4) {
            continue;
        }
        let pal = model_palette(model);
        if pal.is_empty() || (st20 == 4 && pal.len() > 256) {
            continue;
        }
        let (map, cost) = map_to_palette(skel, &pal, targets, parents, binds);
        {
            // Per-joint cost (debug): how well this palette covers each target bone.
            let mut line = String::new();
            for (j, t) in targets.iter().enumerate() {
                let (_, c) = map_to_palette(skel, &pal, core::slice::from_ref(t), parents, binds);
                let _ = core::fmt::Write::write_fmt(&mut line, format_args!("{j}:{c:.1} "));
            }
            crate::log!("native_mesh: joint costs comp[{i}] {line}");
        }
        let exact: Vec<usize> = targets
            .iter()
            .enumerate()
            .filter(|(_, t)| t.is_some_and(|t| pal.iter().any(|&id| skeleton_bone_index(skel, id) == Some(t as i32))))
            .map(|(j, _)| j)
            .collect();
        crate::log!("native_mesh: host candidate comp[{i}] verts={vcount} palette={} st20={st20} cost={cost:.2} exact_joints={exact:?}", pal.len());
        let forced = NATIVE_HOST.load(core::sync::atomic::Ordering::Relaxed);
        let cost = if forced != u32::MAX { if i as u32 == forced { -1.0 } else { cost + 1.0e6 } } else { cost };
        if best.as_ref().is_none_or(|b| cost < b.0) {
            let mut sgs = Vec::new();
            for sg_off in [nm::COMP_SG_HD, nm::COMP_SG_MID, nm::COMP_SG_LOW] {
                let sgp = unsafe { rd::<usize>(entry + sg_off) };
                if plausible(sgp) && !sgs.contains(&sgp) {
                    sgs.push(sgp);
                }
            }
            let drw_sg = unsafe { rd::<usize>(drw + nm::DRAWABLE_SHADER_GROUP) };
            if plausible(drw_sg) && !sgs.contains(&drw_sg) {
                sgs.push(drw_sg);
            }
            best = Some((cost, i, drw, model, geom, sgs, map));
        }
    }
    best.map(|(_, i, drw, model, geom, sgs, map)| (i, drw, model, geom, sgs, map))
}

/// Picks the best host component `(comp_idx, drw, model, geom)` on `dh` for native `.glb`
/// swapping, preferring an active HD skinned component with `DiffuseTex` + `ch20` (`stride=16`).
fn find_best_host_component(dh: usize) -> Option<(usize, usize, usize, usize, Vec<usize>)> {
    let rds = render_data_ptrs(dh);
    let rd_ptr = *rds.first()?;
    let comp_count = (unsafe { rd::<u32>(rd_ptr + nm::RD_COMP_COUNT) } as usize).min(MAX_PED_COMPONENTS);
    let entries_ptr = unsafe { rd::<usize>(rd_ptr + nm::RD_COMP_ENTRIES) };
    if comp_count == 0 || !plausible(entries_ptr) {
        return None;
    }

    let mut best: Option<(i32, usize, usize, usize, usize, Vec<usize>)> = None;

    for i in 0..comp_count {
        let entry = entries_ptr + i * nm::COMP_ENTRY_STRIDE;
        let drw_hd = unsafe { rd::<usize>(entry + nm::COMP_DRW_HD) };
        let drw_mid = unsafe { rd::<usize>(entry + nm::COMP_DRW_MID) };
        let drw_low = unsafe { rd::<usize>(entry + nm::COMP_DRW_LOW) };
        let drw = if plausible(drw_hd) {
            drw_hd
        } else if plausible(drw_mid) {
            drw_mid
        } else if plausible(drw_low) {
            drw_low
        } else {
            continue;
        };

        let lod0 = unsafe { rd::<usize>(drw + nm::DRAWABLE_LODS) };
        if !plausible(lod0) {
            continue;
        }
        let models = unsafe { rd::<usize>(lod0 + nm::LOD_MODELS) };
        let mcnt = unsafe { rd::<u16>(lod0 + nm::LOD_COUNT) };
        if !plausible(models) || mcnt == 0 {
            continue;
        }
        let model = unsafe { rd::<usize>(models) };
        if !plausible(model) {
            continue;
        }
        let geoms = unsafe { rd::<usize>(model + nm::MODEL_GEOMS) };
        let gcnt = unsafe { rd::<u16>(model + nm::MODEL_GEOM_COUNT) };
        if !plausible(geoms) || gcnt == 0 {
            continue;
        }
        let geom = unsafe { rd::<usize>(geoms) };
        let Some(gd) = inspect_geometry(geom) else {
            continue;
        };
        if !gd.has_meshlets() || !plausible(gd.vb) || !plausible(gd.vdecl) {
            crate::log!("native_mesh: host skip comp[{i}] meshlets={} vb={:#x}", gd.meshlet_count, gd.vb);
            continue;
        }
        let vcl = unsafe { rd::<usize>(gd.vb + nm::VB_CHANNEL_LAYOUT) };
        if !plausible(vcl) {
            continue;
        }
        // Require ch0 (pos), ch16 (weights), ch20 (bone indices).
        if (gd.attr_mask & ((1u64 << 0) | (1u64 << 16) | (1u64 << 20)))
            != ((1u64 << 0) | (1u64 << 16) | (1u64 << 20))
        {
            continue;
        }

        let mut score = 0i32;
        if plausible(drw_hd) {
            score += 40;
        }
        // Prefer the component whose bone palette covers the body (pelvis, spine, limbs, head):
        // our vertices can only reference bones present in the host model's palette.
        let cover = [
            nm::BONE_PELVIS,
            nm::BONE_SPINE3,
            nm::BONE_HEAD,
            nm::BONE_L_THIGH,
            nm::BONE_R_THIGH,
            nm::BONE_L_UPPER_ARM,
            nm::BONE_R_UPPER_ARM,
        ];
        let covered = cover.iter().filter(|&&b| model_palette_index(model, b).is_some()).count();
        score += covered as i32 * 200;
        let vcount = unsafe { rd::<u32>(vcl + nm::VCL_VERT_COUNT) } >> 10;
        if vcount < 1000 {
            continue;
        }
        let ch20_stride = unsafe { rd::<u8>(vcl + nm::VCL_STRIDES + 20) };
        if ch20_stride == 16 {
            score += 100; // Direct u32[4] bone indices -> supports all 884 crSkeleton bones!
        } else if ch20_stride == 8 {
            score += 60;
        }
        if (gd.attr_mask & (1u64 << 24)) != 0 {
            score += 30; // Has COLOR0 vertex color channel
        }
        if (gd.attr_mask & (1u64 << 28)) != 0 {
            score += 20; // Has UV0
        }
        if gcnt == 1 {
            score += 15;
        }

        // Collect shader groups for this component and check for DiffuseTex.
        let mut sgs = Vec::new();
        for sg_off in [nm::COMP_SG_HD, nm::COMP_SG_MID, nm::COMP_SG_LOW] {
            let s = unsafe { rd::<usize>(entry + sg_off) };
            if plausible(s) && !sgs.contains(&s) {
                sgs.push(s);
            }
        }
        let drw_sg = unsafe { rd::<usize>(drw + nm::DRAWABLE_SHADER_GROUP) };
        if plausible(drw_sg) && !sgs.contains(&drw_sg) {
            sgs.push(drw_sg);
        }

        let mut has_diffuse = false;
        for &sg in &sgs {
            let sh_arr = unsafe { rd::<usize>(sg + nm::SG_SHADERS) };
            let sh_cnt = (unsafe { rd::<u16>(sg + nm::SG_COUNT) } as usize).min(MAX_GROUP_SHADERS);
            if plausible(sh_arr) && sh_cnt > 0 {
                let sh0 = unsafe { rd::<usize>(sh_arr) };
                if shader_var_slot(sh0, nm::HASH_DIFFUSE_TEX, VAR_TYPE_TEXTURE).is_some() {
                    has_diffuse = true;
                    break;
                }
            }
        }
        if has_diffuse {
            score += 50;
        }

        crate::log!("native_mesh: host candidate comp[{i}] verts={vcount} covered={covered} score={score}");
        if best.as_ref().is_none_or(|b| score > b.0) {
            best = Some((score, i, drw, model, geom, sgs));
        }
    }

    best.map(|(_, i, drw, model, geom, sgs)| (i, drw, model, geom, sgs))
}

impl NativePedMeshSwap {
    /// Installs a native RAGE9 `.glb` mesh swap onto `ped`, hiding all other outfit components,
    /// replacing the host component's SoA vertex buffer & GPU meshlet buffer with newly allocated
    /// RAGE9 `sgaBuffer`s, and queuing the `.glb`'s albedo texture for `DiffuseTex`.
    pub fn install(
        g: &Game<'_>,
        ped: &Ped<'_>,
        asset: &GlbAsset,
        tex_name: &str,
        scale: f32,
        z_offset: f32,
        baked: Option<(u32, u32, &[u8])>,
    ) -> Option<Self> {
        let ped_ptr = ped.entity().live().ok()?;
        let dh = ped_draw_handler(ped);
        let skel = ped_skeleton(ped);
        if !plausible(dh) || !plausible(skel) {
            crate::log!("native_mesh: install aborted (dh={dh:#x} skel={skel:#x})");
            return None;
        }

        let _ = (scale, z_offset);
        let minimal = NATIVE_MINIMAL.load(core::sync::atomic::Ordering::Relaxed);
        // Skeleton bind pose, and the .glb joints matched to skeleton bones.
        let binds = crate::bone_rig::bind_object_positions(skel);
        let parents = crate::bone_rig::skeleton_parents(skel);
        let gjoints = glb_joint_positions(asset);
        let joint_ids = native_joint_ids(asset);
        let targets: Vec<Option<usize>> = joint_ids
            .iter()
            .map(|id| id.and_then(|id| skeleton_bone_index(skel, id)).map(|i| i as usize))
            .collect();
        let pairs: Vec<([f32; 3], [f32; 3])> = targets
            .iter()
            .enumerate()
            .filter_map(|(j, t)| Some((*gjoints.get(j)?, binds.get((*t)?).copied().flatten()?)))
            .collect();
        let Some(map) = GlbToBind::fit(&pairs) else {
            crate::log!("native_mesh: install aborted (only {} joints matched)", pairs.len());
            return None;
        };
        crate::log!(
            "native_mesh: glb->bind axis={:?} sign={:?} t=({:.3},{:.3},{:.3}) err={:.4}m mirrors={} joints={}",
            map.axis, map.sign, map.t[0], map.t[1], map.t[2], map.err, map.mirrors(), pairs.len()
        );

        let (host_comp_idx, host_drw, model, geom, host_sgs, mut joint_pal) =
            choose_host_component(dh, skel, &targets, &parents, &binds)?;
        // Own palette: exactly the bones our joints use, sorted like the game's palettes.
        let own_palette = if NATIVE_OWN_PALETTE.load(core::sync::atomic::Ordering::Relaxed) {
            let ids: Vec<u32> = joint_ids
                .iter()
                .map(|id| id.filter(|&id| skeleton_bone_index(skel, id).is_some()).unwrap_or(nm::BONE_PELVIS))
                .collect();
            let mut pal = ids.clone();
            pal.sort_unstable();
            pal.dedup();
            joint_pal = ids.iter().map(|id| pal.iter().position(|p| p == id).unwrap_or(0) as u16).collect();
            Some(pal)
        } else {
            None
        };
        let gd = inspect_geometry(geom)?;
        let vcl = unsafe { rd::<usize>(gd.vb + nm::VB_CHANNEL_LAYOUT) };
        if !plausible(vcl) || !plausible(gd.meshlet_buf) {
            return None;
        }
        let tpl = unsafe { SoaTemplate::from_live(gd.vdecl, gd.vb)? };
        crate::log!(
            "native_mesh: geom={geom:#x} vb={:#x} vb_cpu={:#x} vb_va={:#x} meshlet_buf={:#x} meshlet_va={:#x}",
            gd.vb,
            gd.vb_gpu_addr,
            unsafe { rd::<usize>(gd.vb + nm::VB_GPU_VA) },
            gd.meshlet_buf,
            gd.meshlet_gpu_addr
        );
        unsafe { dump_preskin(gd.preskin) };

        // Vertex-space positions/normals, per-vertex palette indices.
        let n = asset.positions.len();
        let vs: Vec<[f32; 3]> = asset.positions.iter().map(|&p| bind_to_vertex_space(map.apply(p))).collect();
        log_host_template(&tpl, gd.vb_gpu_addr, &vs);
        let nvs: Vec<[f32; 3]> = (0..n)
            .map(|i| map.apply_dir(asset.normals.get(i).copied().unwrap_or([0.0, 1.0, 0.0])))
            .collect();
        let pidx: Vec<[u16; 4]> = (0..n)
            .map(|i| {
                let j = asset.joints.get(i).copied().unwrap_or([0; 4]);
                [0, 1, 2, 3].map(|k| joint_pal.get(j[k] as usize).copied().unwrap_or(0))
            })
            .collect();
        // Vertex colours -> palette texture: the ped shader colours from DiffuseTex, so every
        // distinct vertex colour (<= 256, 5-bit quantized) gets a texel of a 16x16 texture and the
        // vertex's UV points at that texel's centre.
        // A baked or caller-shared texture goes with the .glb's own UVs; only without one do the
        // UVs index a palette of its vertex colours.
        let palette = (baked.is_none() && !asset.colors.is_empty()).then(|| build_color_palette(&asset.colors));
        let uvs: Vec<[f32; 2]> = match palette.as_ref() {
            Some((_, slots)) => slots
                .iter()
                .map(|&k| [(k as f32 + 0.5) / 256.0, 0.5])
                .collect(),
            None => asset.uvs.clone(),
        };
        let force = NATIVE_FORCE_INDEX.load(core::sync::atomic::Ordering::Relaxed);
        let pidx: Vec<[u16; 4]> = if force != u32::MAX { alloc::vec![[force as u16; 4]; n] } else { pidx };
        // The ped shader stops at the first zero weight: sort influences by weight, descending.
        let mut pidx = pidx;
        let mut weights: Vec<[f32; 4]> = (0..n).map(|i| asset.weights.get(i).copied().unwrap_or([1.0, 0.0, 0.0, 0.0])).collect();
        for i in 0..n {
            let mut order = [0usize, 1, 2, 3];
            order.sort_by(|&a, &b| weights[i][b].partial_cmp(&weights[i][a]).unwrap_or(core::cmp::Ordering::Equal));
            let (w, p) = (weights[i], pidx[i]);
            weights[i] = order.map(|k| w[k]);
            pidx[i] = order.map(|k| p[k]);
            if weights[i][0] <= 0.0 {
                weights[i] = [1.0, 0.0, 0.0, 0.0];
            }
        }
        if NATIVE_RIGID.load(core::sync::atomic::Ordering::Relaxed) {
            crate::log!("native_mesh: rigid diagnostic: all {n} verts bound to palette slot 0");
            for w in weights.iter_mut() {
                *w = [1.0, 0.0, 0.0, 0.0];
            }
            for p in pidx.iter_mut() {
                *p = [0; 4];
            }
        }
        let built_vb = build_native_vb(&tpl, &vs, &nvs, &uvs, &asset.colors, &pidx, &weights)?;

        // Meshlets over the vertex-space mesh; winding reversed when the mapping mirrors
        // (or when `NATIVE_FLIP_WINDING` asks for the opposite).
        let flip = map.mirrors() != NATIVE_FLIP_WINDING.load(core::sync::atomic::Ordering::Relaxed);
        let mut packed = asset.clone();
        packed.positions = vs.clone();
        if flip {
            for t in packed.indices.chunks_exact_mut(3) {
                t.swap(1, 2);
            }
        }
        sort_triangles_spatially(&packed.positions, &mut packed.indices);
        let pack = NativeMeshPack::from_glb(&packed, |_| 0);
        let (mut md_words, new_md_hdr) = build_rage_meshlet_buf(&pack)?;
        // Constant per-vertex region (bits 29+30 set, id in bits 17..28) so the clothing
        // visibility mask never culls our vertices.
        let region = NATIVE_REGION.load(core::sync::atomic::Ordering::Relaxed);
        if region != u32::MAX {
            md_words[0] = (md_words[0] & !(0x7FFE_0000)) | (3 << 29) | ((region & 0xFFF) << 17);
        }
        crate::log!(
            "native_mesh: region={region:#x} md_w0={:#010x}",
            md_words[0]
        );
        crate::log!(
            "native_mesh: host comp[{host_comp_idx}] palette={:?} flip={flip} verts={n} meshlets={}",
            joint_pal,
            pack.meshlets.len()
        );

        let md_bytes = unsafe {
            core::slice::from_raw_parts(md_words.as_ptr() as *const u8, md_words.len() * 4)
        };
        // In place: overwrite the host's existing vertex and meshlet buffers (the renderer keeps
        // the GPU addresses it set up at load, so repointed buffers are never read).
        let orig_vb_cpu = gd.vb_gpu_addr;
        let orig_vb_len = {
            let n0 = (unsafe { rd::<u32>(vcl + nm::VCL_VERT_COUNT) } >> 10) as usize;
            let mut end = 128usize;
            for ch in 0..52usize {
                if (gd.attr_mask & (1u64 << ch)) != 0 {
                    let off = unsafe { rd::<u32>(vcl + nm::VCL_OFFSETS + ch * 4) } as usize;
                    let st = unsafe { rd::<u8>(vcl + nm::VCL_STRIDES + ch) } as usize;
                    end = end.max(off + st * n0);
                }
            }
            end
        };
        let orig_md_cpu = unsafe { rd::<usize>(gd.meshlet_buf + nm::SGA_BUF_CPU_PTR) };
        let orig_md_len = unsafe { rd::<u32>(gd.meshlet_buf + nm::SGA_BUF_ELEM_COUNT) } as usize * 4;
        let in_place = NATIVE_IN_PLACE.load(core::sync::atomic::Ordering::Relaxed)
            && plausible(orig_vb_cpu)
            && plausible(orig_md_cpu)
            && built_vb.bytes.len() <= orig_vb_len
            && md_bytes.len() <= orig_md_len;
        crate::log!(
            "native_mesh: in_place={in_place} vb {} / {orig_vb_len} bytes, meshlets {} / {orig_md_len} bytes",
            built_vb.bytes.len(),
            md_bytes.len()
        );
        let (new_vb_sga_buf, new_md_sga_buf, in_place_backup) = if in_place {
            let vb_backup = unsafe { core::slice::from_raw_parts(orig_vb_cpu as *const u8, orig_vb_len) }.to_vec();
            let md_backup = unsafe { core::slice::from_raw_parts(orig_md_cpu as *const u8, orig_md_len) }.to_vec();
            (0usize, 0usize, Some((orig_vb_cpu, vb_backup, orig_md_cpu, md_backup)))
        } else {
            // Allocate native GPU sgaBuffers via RAGE9's sgaBuffer::Create.
            let v = unsafe { create_sga_buffer_from_template(gd.vb, &built_vb.bytes, 4)? };
            let m = unsafe { create_sga_buffer_from_template(gd.meshlet_buf, md_bytes, 4)? };
            (v, m, None)
        };

        // Hide all other ped components, keeping only our host component.
        let direct_backup = if NATIVE_HIDE_DIRECT.load(core::sync::atomic::Ordering::Relaxed) {
            let drw = unsafe { rd::<usize>(dh + nm::DH_DRAWABLE) };
            plausible(drw).then(|| {
                let orig = unsafe { rd::<[u32; 4]>(drw + nm::DRAWABLE_BUCKET_MASKS) };
                unsafe { wr::<[u32; 4]>(drw + nm::DRAWABLE_BUCKET_MASKS, [0; 4]) };
                crate::log!("native_mesh: hid direct drawable {drw:#x} buckets={:#x?}", orig);
                (drw, orig)
            })
        } else {
            None
        };
        // Hide all other ped components and point the host entry's MID/LOW LODs at our swapped
        // HD drawable (so zooming out never reverts to the original mesh). Both are tracked per
        // render data in `host_rds` and re-applied when the ped rebuilds/reorders its component
        // table (see `reconcile`): slot indices are not stable across outfit streaming.
        let hide_others = NATIVE_HIDE_OTHERS.load(core::sync::atomic::Ordering::Relaxed);
        let comp_guard = PedComponentGuard { draw_handler: dh, keep_index: Some(host_comp_idx), backups: Vec::new() };
        let mut host_rds: Vec<HostRdPatch> = Vec::new();
        if !minimal {
            for rd_ptr in render_data_ptrs(dh) {
                if !plausible(rd_ptr) || !safe_readable(rd_ptr + nm::RD_COMP_COUNT, 8) {
                    continue;
                }
                let comp_count =
                    (unsafe { rd::<u32>(rd_ptr + nm::RD_COMP_COUNT) } as usize).min(MAX_PED_COMPONENTS);
                let entries_ptr = unsafe { rd::<usize>(rd_ptr + nm::RD_COMP_ENTRIES) };
                // The host is found by its drawable pointer in each render data's own table.
                let Some(idx) = find_host_entry(entries_ptr, comp_count, host_drw) else {
                    continue;
                };
                let mut h = HostRdPatch::new(rd_ptr, host_drw, hide_others);
                h.apply(entries_ptr, comp_count, idx, true);
                host_rds.push(h);
            }
            if host_rds.is_empty() {
                crate::log!("native_mesh: host drawable {host_drw:#x} not in any render data table");
                return None;
            }
        }
        let saved_lods: Vec<SavedCompLods> = Vec::new();

        // Save original VB + VCL + MeshletData + model->geom_count, then patch live pointers.
        let orig_model_geom_count = unsafe { rd::<u16>(model + nm::MODEL_GEOM_COUNT) };
        let palmaps = if own_palette.is_some() { find_cached_palette_maps(dh, skel, model) } else { Vec::new() };
        crate::log!("native_mesh: cached palette maps: {palmaps:#x?}");
        // Both mappings as skeleton bone indices: `orig_pal_u16` finds the game's cached maps
        // again after a render-data rebuild (they are rebuilt from the original palette), and
        // `own_pal_u16` is what our vertices must resolve to.
        let mut orig_pal_u16: Vec<u16> = Vec::new();
        let mut own_pal_u16: Vec<u16> = Vec::new();
        if let Some(pal) = own_palette.as_ref() {
            orig_pal_u16 = model_palette(model)
                .iter()
                .map(|&id| skeleton_bone_index(skel, id).unwrap_or(-1) as u16)
                .collect();
            own_pal_u16 = pal
                .iter()
                .map(|&id| skeleton_bone_index(skel, id).unwrap_or(0) as u16)
                .collect();
            let skel_idx: Vec<i32> = pal
                .iter()
                .map(|&id| skeleton_bone_index(skel, id).unwrap_or(-1))
                .collect();
            let max_pidx = pidx.iter().map(|p| p.iter().copied().max().unwrap_or(0)).max();
            crate::log!(
                "native_mesh: own palette {pal:?} -> skeleton {skel_idx:?} (max vertex palette idx {max_pidx:?})"
            );
        }
        let mut palmap_backup: Vec<(usize, Vec<u16>)> = Vec::new();
        let orig_palette_ptr = unsafe { rd::<usize>(model + MODEL_BONE_PALETTE) };
        let orig_matrix_count = unsafe { rd::<u16>(model + nm::MODEL_MATRIX_COUNT) };
        let mut orig_vcl_offsets = [0u32; 52];
        unsafe {
            for ch in 0..52 {
                orig_vcl_offsets[ch] = rd::<u32>(vcl + nm::VCL_OFFSETS + ch * 4);
            }
        }
        let orig_vcl_vert_count = unsafe { rd::<u32>(vcl + nm::VCL_VERT_COUNT) };

        let saved_vb = unsafe {
            SavedVbFull {
                vb: gd.vb,
                vcl,
                orig_elem_count: rd::<u32>(gd.vb + nm::VB_VERT_COUNT),
                orig_cpu_ptr: rd::<usize>(gd.vb + nm::VB_GPU_ADDR),
                orig_d3d_res: rd::<usize>(gd.vb + nm::VB_D3D_RES),
                orig_view: rd::<usize>(gd.vb + nm::VB_VIEW),
                orig_gpu_va: rd::<usize>(gd.vb + nm::VB_GPU_VA),
                orig_vcl_offsets,
                orig_vcl_vert_count,
            }
        };

        let orig_md_buf = gd.meshlet_buf;
        let orig_md_header = gd.meshlet_header;

        if let Some((vbp, _, mdp, _)) = in_place_backup.as_ref() {
            unsafe {
                core::ptr::copy_nonoverlapping(built_vb.bytes.as_ptr(), *vbp as *mut u8, built_vb.bytes.len());
                if !NATIVE_SKIP_MD.load(core::sync::atomic::Ordering::Relaxed) {
                    core::ptr::copy_nonoverlapping(md_bytes.as_ptr(), *mdp as *mut u8, md_bytes.len());
                }
            }
        }
        unsafe {
            // Patch VB fields from newly allocated sgaBuffer
            if !in_place {
            let new_elem_count = rd::<u32>(new_vb_sga_buf + nm::SGA_BUF_ELEM_COUNT);
            let new_cpu_ptr = rd::<usize>(new_vb_sga_buf + nm::SGA_BUF_CPU_PTR);
            let new_d3d_res = rd::<usize>(new_vb_sga_buf + nm::SGA_BUF_D3D_RES);
            let new_view = rd::<usize>(new_vb_sga_buf + nm::SGA_BUF_VIEW);
            let new_gpu_va = rd::<usize>(new_vb_sga_buf + nm::SGA_BUF_GPU_ADDR);

            wr::<u32>(gd.vb + nm::VB_VERT_COUNT, new_elem_count);
            wr::<usize>(gd.vb + nm::VB_GPU_ADDR, new_cpu_ptr);
            wr::<usize>(gd.vb + nm::VB_D3D_RES, new_d3d_res);
            wr::<usize>(gd.vb + nm::VB_VIEW, new_view);
            wr::<usize>(gd.vb + nm::VB_GPU_VA, new_gpu_va);
            }

            // Patch VCL channel offsets and vertex count (preserving low 10 flag bits)
            for ch in 0..52 {
                if built_vb.channel_offsets[ch] != 0 {
                    wr::<u32>(vcl + nm::VCL_OFFSETS + ch * 4, built_vb.channel_offsets[ch]);
                }
            }
            let vcl_low10 = orig_vcl_vert_count & 0x3FF;
            wr::<u32>(vcl + nm::VCL_VERT_COUNT, (built_vb.vert_count << 10) | vcl_low10);

            // Patch MeshletData buffer pointer + header
            if !in_place {
                wr::<usize>(gd.meshlet_data + nm::MD_BUFFER, new_md_sga_buf);
            }
            if !NATIVE_SKIP_MD.load(core::sync::atomic::Ordering::Relaxed) {
                wr::<u64>(gd.meshlet_data + nm::MD_HEADER, new_md_hdr);
            }

            // Install our bone palette, and rewrite the game's cached palette -> bone maps.
            if let Some(pal) = own_palette.as_ref() {
                for &m in &palmaps {
                    let orig: Vec<u16> = (0..pal.len()).map(|k| rd::<u16>(m + k * 2)).collect();
                    for (k, &id) in pal.iter().enumerate() {
                        let bi = skeleton_bone_index(skel, id).unwrap_or(0) as u16;
                        wr::<u16>(m + k * 2, bi);
                    }
                    palmap_backup.push((m, orig));
                }
                wr::<usize>(model + MODEL_BONE_PALETTE, pal.as_ptr() as usize);
                wr::<u16>(model + nm::MODEL_MATRIX_COUNT, pal.len() as u16);
            }

            // Render only geom[0] on the host component
            if orig_model_geom_count > 1 && !minimal {
                wr::<u16>(model + nm::MODEL_GEOM_COUNT, 1);
            }
        }

        // Queue albedo texture (solid 4x4 base_color_factor RGBA if no embedded image).
        let bc = asset
            .materials
            .first()
            .map(|m| m.base_color_factor)
            .unwrap_or([1.0, 1.0, 1.0, 1.0]);
        let rgba = [
            (clamp01(bc[0]) * 255.0 + 0.5) as u8,
            (clamp01(bc[1]) * 255.0 + 0.5) as u8,
            (clamp01(bc[2]) * 255.0 + 0.5) as u8,
            (clamp01(bc[3]) * 255.0 + 0.5) as u8,
        ];
        let mut pixels = Vec::with_capacity(4 * 4 * 4);
        for _ in 0..16 {
            pixels.extend_from_slice(&rgba);
        }
        let solid = |name: &str, px: [u8; 4]| -> Option<RuntimeTexture> {
            let mut v = Vec::with_capacity(64);
            for _ in 0..16 {
                v.extend_from_slice(&px);
            }
            g.create_texture(name, 4, 4, &v).ok()
        };
        let pending_aux = if minimal {
            [None, None]
        } else {
            [
                solid(&alloc::format!("{tex_name}_n"), [128, 128, 255, 255]),
                solid(&alloc::format!("{tex_name}_s"), [40, 40, 40, 255]),
            ]
        };
        let pending_tex = if minimal {
            None
        } else if let Some((w, h, px)) = baked {
            g.create_texture(tex_name, w, h, px).ok()
        } else if let Some((pal, _)) = palette.as_ref() {
            let mut px = Vec::with_capacity(256 * 2 * 4);
            for _row in 0..2 {
                for k in 0..256 {
                    px.extend_from_slice(&pal.get(k).copied().unwrap_or(rgba));
                }
            }
            g.create_texture(tex_name, 256, 2, &px).ok()
        } else {
            g.create_texture(tex_name, 4, 4, &pixels).ok()
        };

        crate::log!(
            "native_mesh: SWAP INSTALLED ped={ped_ptr:#x} comp[{host_comp_idx}] drw={host_drw:#x} verts={} meshlets={} vb_bytes={} md_words={} new_vb={new_vb_sga_buf:#x} new_md={new_md_sga_buf:#x}",
            built_vb.vert_count,
            pack.meshlets.len(),
            built_vb.bytes.len(),
            md_words.len(),
        );

        Some(Self {
            hidden_drawables: Vec::new(),
            killed: Vec::new(),
            parts: Vec::new(),
            ped_ptr,
            hosts: alloc::vec![host_comp_idx],
            host_comp_idx,
            host_drw,
            host_sgs,
            comp_guard,
            saved_lods,
            host_rds,
            hide_others,
            new_md_hdr,
            geom: gd.geom,
            model,
            orig_model_geom_count,
            own_palette,
            orig_pal_u16,
            own_pal_u16,
            palmap_backup,
            direct_backup,
            in_place_backup,
            orig_palette_ptr,
            orig_matrix_count,
            saved_vb,
            meshlet_data: gd.meshlet_data,
            orig_md_buf,
            orig_md_header,
            new_vb_sga_buf,
            new_md_sga_buf,
            pending_tex,
            pending_aux,
            tex_bound: false,
            bound_tex: None,
            tex_backup: ShaderTextureBackup::default(),
        })
    }

    /// Installs `asset` across several ped components: every joint goes to the component whose own
    /// bone palette covers it best, every triangle to the component of its vertices' dominant
    /// joints, and each part is written in place into that component's buffers with its stock
    /// palette (the game only updates the matrices a component's palette names).
    pub fn install_multi(
        g: &Game<'_>,
        ped: &Ped<'_>,
        asset: &GlbAsset,
        tex_name: &str,
        baked: Option<(u32, u32, &[u8])>,
    ) -> Option<Self> {
        Self::install_multi_inner(g, ped, asset, tex_name, baked, None)
    }

    /// [`install_multi`](Self::install_multi) with textures made once by the caller (diffuse,
    /// then normal and specular), so many swaps of the same model share them instead of each
    /// creating its own (the game's pool of runtime textures is small).
    pub fn install_multi_shared(
        g: &Game<'_>,
        ped: &Ped<'_>,
        asset: &GlbAsset,
        textures: (RuntimeTexture, [Option<RuntimeTexture>; 2]),
    ) -> Option<Self> {
        Self::install_multi_inner(g, ped, asset, "", None, Some(textures))
    }

    fn install_multi_inner(
        g: &Game<'_>,
        ped: &Ped<'_>,
        asset: &GlbAsset,
        tex_name: &str,
        baked: Option<(u32, u32, &[u8])>,
        shared: Option<(RuntimeTexture, [Option<RuntimeTexture>; 2])>,
    ) -> Option<Self> {
        let ped_ptr = ped.entity().live().ok()?;
        let dh = ped_draw_handler(ped);
        let skel = ped_skeleton(ped);
        if !plausible(dh) || !plausible(skel) {
            return None;
        }
        let binds = crate::bone_rig::bind_object_positions(skel);
        let parents = crate::bone_rig::skeleton_parents(skel);
        let gjoints = glb_joint_positions(asset);
        let joint_ids = native_joint_ids(asset);
        let targets: Vec<Option<usize>> =
            joint_ids.iter().map(|id| id.and_then(|id| skeleton_bone_index(skel, id)).map(|i| i as usize)).collect();
        let pairs: Vec<([f32; 3], [f32; 3])> = targets
            .iter()
            .enumerate()
            .filter_map(|(j, t)| Some((*gjoints.get(j)?, binds.get((*t)?).copied().flatten()?)))
            .collect();
        let map = GlbToBind::fit(&pairs)?;
        let nj = asset.joint_names.len();

        // Candidate components and their per-joint palette mapping + cost.
        struct Cand {
            idx: usize,
            drw: usize,
            gd: GeometryDesc,
            vcl: usize,
            map: Vec<u16>,
            cost: Vec<f32>,
            sgs: Vec<usize>,
        }
        let rd_ptr = *render_data_ptrs(dh).first()?;
        let comp_count = (unsafe { rd::<u32>(rd_ptr + nm::RD_COMP_COUNT) } as usize).min(MAX_PED_COMPONENTS);
        let entries_ptr = unsafe { rd::<usize>(rd_ptr + nm::RD_COMP_ENTRIES) };
        let mut cands: Vec<Cand> = Vec::new();
        for i in 0..comp_count {
            let entry = entries_ptr + i * nm::COMP_ENTRY_STRIDE;
            let drw = unsafe { rd::<usize>(entry + NATIVE_COMP_SLOT.load(core::sync::atomic::Ordering::Relaxed)) };
            if !plausible(drw) {
                continue;
            }
            let lod0 = unsafe { rd::<usize>(drw + nm::DRAWABLE_LODS) };
            let models = if plausible(lod0) { unsafe { rd::<usize>(lod0 + nm::LOD_MODELS) } } else { 0 };
            let model = if plausible(models) { unsafe { rd::<usize>(models) } } else { 0 };
            let geoms = if plausible(model) { unsafe { rd::<usize>(model + nm::MODEL_GEOMS) } } else { 0 };
            if !plausible(geoms) {
                continue;
            }
            let Some(gd) = inspect_geometry(unsafe { rd::<usize>(geoms) }) else { continue };
            let need = (1u64 << 0) | (1u64 << 16) | (1u64 << 20);
            if !gd.has_meshlets() || !plausible(gd.vb) || !plausible(gd.vdecl) || (gd.attr_mask & need) != need {
                continue;
            }
            let vcl = unsafe { rd::<usize>(gd.vb + nm::VB_CHANNEL_LAYOUT) };
            if !plausible(vcl) {
                continue;
            }
            let vcount = unsafe { rd::<u32>(vcl + nm::VCL_VERT_COUNT) } >> 10;
            let st20 = unsafe { rd::<u8>(vcl + nm::VCL_STRIDES + 20) };
            let pos_stride = unsafe { rd::<u8>(vcl + nm::VCL_STRIDES) };
            if vcount < 1000 || pos_stride != 8 || (st20 != 16 && st20 != 4) {
                continue;
            }
            let pal = model_palette(model);
            if pal.is_empty() || (st20 == 4 && pal.len() > 256) {
                continue;
            }
            let (m, _) = map_to_palette(skel, &pal, &targets, &parents, &binds);
            let cost: Vec<f32> = targets
                .iter()
                .map(|t| map_to_palette(skel, &pal, core::slice::from_ref(t), &parents, &binds).1)
                .collect();
            let mut sgs = Vec::new();
            for sg_off in [nm::COMP_SG_HD, nm::COMP_SG_MID, nm::COMP_SG_LOW] {
                let sgp = unsafe { rd::<usize>(entry + sg_off) };
                if plausible(sgp) && !sgs.contains(&sgp) {
                    sgs.push(sgp);
                }
            }
            let drw_sg = unsafe { rd::<usize>(drw + nm::DRAWABLE_SHADER_GROUP) };
            if plausible(drw_sg) && !sgs.contains(&drw_sg) {
                sgs.push(drw_sg);
            }
            cands.push(Cand { idx: i, drw, gd, vcl, map: m, cost, sgs });
        }
        if cands.is_empty() {
            return None;
        }
        // Preferred host set: restrict to the hosts allowed by NATIVE_HOSTS (if set).
        let allowed = NATIVE_HOSTS_MASK.load(core::sync::atomic::Ordering::Relaxed);
        // Single-host own_palette: when restricted to one component (`allowed` has 1 bit set),
        // replace that host model's bone palette with the exact 14-19 skeleton bones our .glb uses
        // so every joint (arms, legs, wrists, head, torso) articulates with cost=0.0 instead of
        // collapsing missing limbs onto a single spine/pelvis bone.
        let mut multi_own_pal: Option<(usize, usize, Vec<u32>, Vec<u16>, Vec<u16>)> = None;
        if allowed != 0 && allowed.count_ones() == 1 && NATIVE_OWN_PALETTE.load(core::sync::atomic::Ordering::Relaxed) {
            if let Some(c) = cands.iter_mut().find(|c| (allowed >> c.idx) & 1 != 0) {
                let lod0 = unsafe { rd::<usize>(c.drw + nm::DRAWABLE_LODS) };
                let models = if plausible(lod0) { unsafe { rd::<usize>(lod0 + nm::LOD_MODELS) } } else { 0 };
                let model = if plausible(models) { unsafe { rd::<usize>(models) } } else { 0 };
                let orig_pal = model_palette(model);
                let ids: Vec<u32> = joint_ids
                    .iter()
                    .map(|id| id.filter(|&id| skeleton_bone_index(skel, id).is_some()).unwrap_or(nm::BONE_PELVIS))
                    .collect();
                let mut pal = ids.clone();
                pal.sort_unstable();
                pal.dedup();
                if orig_pal.len() >= pal.len() && !pal.is_empty() {
                    let orig_u16: Vec<u16> = orig_pal
                        .iter()
                        .map(|&id| skeleton_bone_index(skel, id).unwrap_or(-1) as u16)
                        .collect();
                    let own_u16: Vec<u16> = pal
                        .iter()
                        .map(|&id| skeleton_bone_index(skel, id).unwrap_or(0) as u16)
                        .collect();
                    c.map = ids.iter().map(|id| pal.iter().position(|p| p == id).unwrap_or(0) as u16).collect();
                    c.cost = alloc::vec![0.0f32; nj];
                    multi_own_pal = Some((c.idx, model, pal, orig_u16, own_u16));
                }
            }
        }
        // Equal-cost ties go to the component with the most vertex-buffer room.
        let caps: Vec<f32> = cands
            .iter()
            .map(|c| (unsafe { rd::<u32>(c.vcl + nm::VCL_VERT_COUNT) } >> 10) as f32)
            .collect();
        let max_cap = caps.iter().cloned().fold(1.0f32, f32::max);
        let joint_host: Vec<usize> = (0..nj)
            .map(|j| {
                let mut best = (f32::MAX, 0usize);
                for (ci, c) in cands.iter().enumerate() {
                    if allowed != 0 && (allowed >> c.idx) & 1 == 0 {
                        continue;
                    }
                    let cst = c.cost.get(j).copied().unwrap_or(1e9) - 0.5 * caps[ci] / max_cap;
                    if cst < best.0 {
                        best = (cst, ci);
                    }
                }
                best.1
            })
            .collect();
        let jh_log: Vec<usize> = joint_host.iter().map(|&ci| cands[ci].idx).collect();
        crate::log!("native_mesh: multi joint->comp {jh_log:?}");

        // Per-vertex data in bind/vertex space, weights sorted.
        let n = asset.positions.len();
        let vs: Vec<[f32; 3]> = asset.positions.iter().map(|&p| bind_to_vertex_space(map.apply(p))).collect();
        let nvs: Vec<[f32; 3]> =
            (0..n).map(|i| map.apply_dir(asset.normals.get(i).copied().unwrap_or([0.0, 1.0, 0.0]))).collect();
        let mut wsorted: Vec<([f32; 4], [u16; 4])> = Vec::with_capacity(n);
        for i in 0..n {
            let w = asset.weights.get(i).copied().unwrap_or([1.0, 0.0, 0.0, 0.0]);
            let j = asset.joints.get(i).copied().unwrap_or([0; 4]);
            let mut order = [0usize, 1, 2, 3];
            order.sort_by(|&a, &b| w[b].partial_cmp(&w[a]).unwrap_or(core::cmp::Ordering::Equal));
            let mut ws = order.map(|k| w[k]);
            let js = order.map(|k| j[k]);
            if ws[0] <= 0.0 {
                ws = [1.0, 0.0, 0.0, 0.0];
            }
            wsorted.push((ws, js));
        }
        let vhost: Vec<usize> = wsorted.iter().map(|(_, js)| joint_host.get(js[0] as usize).copied().unwrap_or(0)).collect();
        // A baked or caller-shared texture goes with the .glb's own UVs; only without one do the
        // UVs index a palette of its vertex colours.
        let palette = (baked.is_none() && shared.is_none() && !asset.colors.is_empty()).then(|| build_color_palette(&asset.colors));
        let uvs: Vec<[f32; 2]> = match palette.as_ref() {
            Some((_, slots)) => slots.iter().map(|&k| [(k as f32 + 0.5) / 256.0, 0.5]).collect(),
            None => asset.uvs.clone(),
        };
        let flip = map.mirrors() != NATIVE_FLIP_WINDING.load(core::sync::atomic::Ordering::Relaxed);

        // Partition triangles by host (majority of their vertices' hosts).
        // Each triangle goes to the host that covers every joint its vertices use best (lowest
        // worst-joint cost; ties to the roomier host), so a seam never splits a joint mapping.
        let _ = &vhost;
        let mut tri_host: Vec<usize> = Vec::with_capacity(asset.indices.len() / 3);
        for t in asset.indices.chunks_exact(3) {
            let mut best = (f32::MAX, 0usize);
            for (ci, c) in cands.iter().enumerate() {
                if allowed != 0 && (allowed >> c.idx) & 1 == 0 {
                    continue;
                }
                let mut worst = 0.0f32;
                for &v in t {
                    let (ws, js) = wsorted[v as usize];
                    for k in 0..4 {
                        if ws[k] > 0.0 {
                            worst = worst.max(c.cost.get(js[k] as usize).copied().unwrap_or(1e9));
                        }
                    }
                }
                let score = worst - 0.5 * caps[ci] / max_cap;
                if score < best.0 {
                    best = (score, ci);
                }
            }
            tri_host.push(best.1);
        }
        let mut parts: Vec<HostPatch> = Vec::new();
        let mut hosts_used: Vec<usize> = Vec::new();
        let mut sgs_all: Vec<usize> = Vec::new();
        for (ci, cand) in cands.iter().enumerate() {
            let tris: Vec<[u32; 3]> = asset
                .indices
                .chunks_exact(3)
                .zip(&tri_host)
                .filter(|(_, &h)| h == ci)
                .map(|(t, _)| [t[0], t[1], t[2]])
                .collect();
            if tris.is_empty() {
                continue;
            }
            let mut remap: alloc::collections::BTreeMap<u32, u32> = alloc::collections::BTreeMap::new();
            let mut order: Vec<u32> = Vec::new();
            let mut local_idx: Vec<u32> = Vec::with_capacity(tris.len() * 3);
            for t in &tris {
                let tt = if flip { [t[0], t[2], t[1]] } else { *t };
                for v in tt {
                    let id = *remap.entry(v).or_insert_with(|| {
                        order.push(v);
                        (order.len() - 1) as u32
                    });
                    local_idx.push(id);
                }
            }
            let sub = |i: &u32| *i as usize;
            let p_vs: Vec<[f32; 3]> = order.iter().map(|i| vs[sub(i)]).collect();
            let p_n: Vec<[f32; 3]> = order.iter().map(|i| nvs[sub(i)]).collect();
            let p_uv: Vec<[f32; 2]> = order.iter().map(|i| uvs.get(sub(i)).copied().unwrap_or([0.0, 0.0])).collect();
            let p_col: Vec<[u8; 4]> =
                order.iter().map(|i| asset.colors.get(sub(i)).copied().unwrap_or([255, 255, 255, 255])).collect();
            let p_w: Vec<[f32; 4]> = order.iter().map(|i| wsorted[sub(i)].0).collect();
            let p_idx: Vec<[u16; 4]> = order
                .iter()
                .map(|i| wsorted[sub(i)].1.map(|j| cand.map.get(j as usize).copied().unwrap_or(0)))
                .collect();
            let tpl = unsafe { SoaTemplate::from_live(cand.gd.vdecl, cand.gd.vb)? };
            {
                let chans: Vec<(usize, u8, u8)> = (0..52)
                    .filter(|&c| tpl.attr_mask & (1u64 << c) != 0)
                    .map(|c| (c, tpl.formats[c] as u8, tpl.strides[c] as u8))
                    .collect();
                crate::log!("native_mesh: multi part comp[{}] channels (ch,fmt,stride)={chans:?}", cand.idx);
                let hdr: Vec<f32> = tpl.header_u32.iter().map(|&u| f32::from_bits(u)).collect();
                crate::log!("native_mesh: multi part comp[{}] header u32 {:x?} as f32 {:?}", cand.idx, tpl.header_u32, hdr);
            }
            let built = build_native_vb(&tpl, &p_vs, &p_n, &p_uv, &p_col, &p_idx, &p_w)?;
            let mut packed = asset.clone();
            packed.positions = p_vs.clone();
            packed.indices = local_idx;
            sort_triangles_spatially(&packed.positions, &mut packed.indices);
            let pack = NativeMeshPack::from_glb(&packed, |_| 0);
            let (md_words, md_hdr) = build_rage_meshlet_buf(&pack)?;
            let md_bytes = unsafe { core::slice::from_raw_parts(md_words.as_ptr() as *const u8, md_words.len() * 4) };
            // Capacities of the host's existing buffers.
            let n0 = (unsafe { rd::<u32>(cand.vcl + nm::VCL_VERT_COUNT) } >> 10) as usize;
            let mut vb_len = 128usize;
            for ch in 0..52usize {
                if (cand.gd.attr_mask & (1u64 << ch)) != 0 {
                    let off = unsafe { rd::<u32>(cand.vcl + nm::VCL_OFFSETS + ch * 4) } as usize;
                    let st = unsafe { rd::<u8>(cand.vcl + nm::VCL_STRIDES + ch) } as usize;
                    vb_len = vb_len.max(off + st * n0);
                }
            }
            let md_cpu = unsafe { rd::<usize>(cand.gd.meshlet_buf + nm::SGA_BUF_CPU_PTR) };
            let md_len = unsafe { rd::<u32>(cand.gd.meshlet_buf + nm::SGA_BUF_ELEM_COUNT) } as usize * 4;
            crate::log!(
                "native_mesh: multi part comp[{}] verts={} tris={} vb {}/{} md {}/{}",
                cand.idx,
                order.len(),
                tris.len(),
                built.bytes.len(),
                vb_len,
                md_bytes.len(),
                md_len
            );
            if built.bytes.len() > vb_len || md_bytes.len() > md_len || !plausible(md_cpu) || !plausible(cand.gd.vb_gpu_addr) {
                crate::log!("native_mesh: multi part comp[{}] does not fit, aborting", cand.idx);
                for p in parts.drain(..) {
                    p.restore();
                }
                return None;
            }
            let mut vcl_offsets = [0u32; 52];
            for ch in 0..52 {
                vcl_offsets[ch] = unsafe { rd::<u32>(cand.vcl + nm::VCL_OFFSETS + ch * 4) };
            }
            let patch = HostPatch {
                vb_cpu: cand.gd.vb_gpu_addr,
                vb_backup: unsafe { core::slice::from_raw_parts(cand.gd.vb_gpu_addr as *const u8, vb_len) }.to_vec(),
                md_cpu,
                md_backup: unsafe { core::slice::from_raw_parts(md_cpu as *const u8, md_len) }.to_vec(),
                vcl: cand.vcl,
                vcl_offsets,
                vcl_count: unsafe { rd::<u32>(cand.vcl + nm::VCL_VERT_COUNT) },
                meshlet_data: cand.gd.meshlet_data,
                md_header: cand.gd.meshlet_header,
                installed_header: md_hdr,
                installed_vb_head: {
                    let mut h = [0u8; 64];
                    let n = built.bytes.len().min(64);
                    h[..n].copy_from_slice(&built.bytes[..n]);
                    h
                },
            };
            unsafe {
                core::ptr::copy_nonoverlapping(built.bytes.as_ptr(), cand.gd.vb_gpu_addr as *mut u8, built.bytes.len());
                core::ptr::copy_nonoverlapping(md_bytes.as_ptr(), md_cpu as *mut u8, md_bytes.len());
                for ch in 0..52 {
                    if built.channel_offsets[ch] != 0 {
                        wr::<u32>(cand.vcl + nm::VCL_OFFSETS + ch * 4, built.channel_offsets[ch]);
                    }
                }
                wr::<u32>(cand.vcl + nm::VCL_VERT_COUNT, (built.vert_count << 10) | (patch.vcl_count & 0x3FF));
                wr::<u64>(cand.gd.meshlet_data + nm::MD_HEADER, md_hdr);
            }
            parts.push(patch);
            hosts_used.push(cand.idx);
            for &sg in &cand.sgs {
                if !sgs_all.contains(&sg) {
                    sgs_all.push(sg);
                }
            }
            let _ = cand.drw;
        }
        if parts.is_empty() {
            return None;
        }
        let comp_guard = hide_ped_components_keep(ped, &hosts_used)?;
        let direct_backup = if NATIVE_HIDE_DIRECT.load(core::sync::atomic::Ordering::Relaxed) {
            let drw = unsafe { rd::<usize>(dh + nm::DH_DRAWABLE) };
            plausible(drw).then(|| {
                let orig = unsafe { rd::<[u32; 4]>(drw + nm::DRAWABLE_BUCKET_MASKS) };
                unsafe { wr::<[u32; 4]>(drw + nm::DRAWABLE_BUCKET_MASKS, [0; 4]) };
                (drw, orig)
            })
        } else {
            None
        };

        // Textures: baked / palette diffuse + flat normal + neutral specular.
        let solid = |name: &str, px: [u8; 4]| -> Option<RuntimeTexture> {
            let mut v = Vec::with_capacity(64);
            for _ in 0..16 {
                v.extend_from_slice(&px);
            }
            g.create_texture(name, 4, 4, &v).ok()
        };
        let (pending_tex, pending_aux) = if let Some((t, aux)) = shared {
            (Some(t), aux)
        } else {
        let pending_aux = [
            solid(&alloc::format!("{tex_name}_n"), [128, 128, 255, 255]),
            solid(&alloc::format!("{tex_name}_s"), [40, 40, 40, 255]),
        ];
        let pending_tex = if let Some((w, h, px)) = baked {
            g.create_texture(tex_name, w, h, px).ok()
        } else if let Some((pal, _)) = palette.as_ref() {
            let mut px = Vec::with_capacity(256 * 2 * 4);
            for _row in 0..2 {
                for k in 0..256 {
                    px.extend_from_slice(&pal.get(k).copied().unwrap_or([255, 255, 255, 255]));
                }
            }
            g.create_texture(tex_name, 256, 2, &px).ok()
        } else {
            solid(tex_name, [255, 255, 255, 255])
        };
        (pending_tex, pending_aux)
        };
        // Silence components listed in NATIVE_KILL_MASK (every LOD0 geometry: meshlet count 0).
        let kill = NATIVE_KILL_MASK.load(core::sync::atomic::Ordering::Relaxed);
        let mut killed = Vec::new();
        for i in 0..comp_count {
            if (kill >> i) & 1 == 0 || hosts_used.contains(&i) {
                continue;
            }
            let entry = entries_ptr + i * nm::COMP_ENTRY_STRIDE;
            for off in [nm::COMP_DRW_HD, nm::COMP_DRW_MID, nm::COMP_DRW_LOW] {
                let drw = unsafe { rd::<usize>(entry + off) };
                if !plausible(drw) {
                    continue;
                }
                let lod0 = unsafe { rd::<usize>(drw + nm::DRAWABLE_LODS) };
                let models = if plausible(lod0) { unsafe { rd::<usize>(lod0 + nm::LOD_MODELS) } } else { 0 };
                let mcnt = if plausible(lod0) { (unsafe { rd::<u16>(lod0 + nm::LOD_COUNT) }) as usize } else { 0 };
                for mi in 0..mcnt.min(8) {
                    let model = if plausible(models) { unsafe { rd::<usize>(models + mi * 8) } } else { 0 };
                    let Some(md) = inspect_model(model) else { continue };
                    let geoms = unsafe { rd::<usize>(model + nm::MODEL_GEOMS) };
                    for gi in 0..(md.geom_count as usize).min(16) {
                        let Some(gd) = inspect_geometry(unsafe { rd::<usize>(geoms + gi * 8) }) else { continue };
                        if plausible(gd.meshlet_data) && !killed.iter().any(|(m, _)| *m == gd.meshlet_data) {
                            killed.push((gd.meshlet_data, gd.meshlet_header));
                            unsafe { wr::<u64>(gd.meshlet_data + nm::MD_HEADER, gd.meshlet_header & !0x7FFF) };
                        }
                    }
                }
            }
        }
        // Extra drawables (hair, lashes...) named by render-data paths in NATIVE_HIDE_PATHS:
        // each path is `off` (`*(rd + off)`) or `off+off2` (`*(*(rd + off) + off2)`).
        let mut hidden_drawables = Vec::new();
        let paths = *NATIVE_HIDE_PATHS.lock_or_default();
        for &(off, off2) in paths.iter().filter(|p| p.0 != usize::MAX) {
            let mut p = unsafe { rd::<usize>(rd_ptr + off) };
            if off2 != usize::MAX && plausible(p) {
                p = unsafe { rd::<usize>(p + off2) };
            }
            if plausible(p) && looks_like_drawable(p) {
                let orig = unsafe { rd::<[u32; 4]>(p + nm::DRAWABLE_BUCKET_MASKS) };
                unsafe { wr::<[u32; 4]>(p + nm::DRAWABLE_BUCKET_MASKS, [0; 4]) };
                hidden_drawables.push((p, orig));
            }
        }
        let (
            pal_model,
            orig_model_geom_count,
            own_palette,
            orig_palette_ptr,
            orig_matrix_count,
            palmap_backup,
            orig_pal_u16,
            own_pal_u16,
        ) = if let Some((comp_idx, model, pal, orig_u16, own_u16)) = multi_own_pal {
            if hosts_used.contains(&comp_idx) && plausible(model) {
                let pmaps = find_cached_palette_maps_for_want(dh, &orig_u16);
                let orig_geom_cnt = unsafe { rd::<u16>(model + nm::MODEL_GEOM_COUNT) };
                let orig_ptr = unsafe { rd::<usize>(model + MODEL_BONE_PALETTE) };
                let orig_cnt = unsafe { rd::<u16>(model + nm::MODEL_MATRIX_COUNT) };
                let pal_writable = plausible(orig_ptr)
                    && viper_rt::sys::query(orig_ptr)
                        .is_some_and(|r| r.writable() && orig_ptr + pal.len() * 4 <= r.base + r.size);
                let mut backups = Vec::new();
                let mut saved_orig_ids: Option<Vec<u32>> = None;
                unsafe {
                    for &m in &pmaps {
                        let orig: Vec<u16> = (0..own_u16.len()).map(|k| rd::<u16>(m + k * 2)).collect();
                        for (k, &bi) in own_u16.iter().enumerate() {
                            wr::<u16>(m + k * 2, bi);
                        }
                        backups.push((m, orig));
                    }
                    if pal_writable {
                        let orig_ids: Vec<u32> = (0..pal.len()).map(|k| rd::<u32>(orig_ptr + k * 4)).collect();
                        for (k, &id) in pal.iter().enumerate() {
                            wr::<u32>(orig_ptr + k * 4, id);
                        }
                        saved_orig_ids = Some(orig_ids);
                    }
                }
                crate::log!(
                    "native_mesh: OWN_PALETTE_INPLACE comp[{comp_idx}] model={model:#x} orig_len={} own_len={} pmaps={} pal_writable={pal_writable}",
                    orig_u16.len(),
                    pal.len(),
                    pmaps.len()
                );
                (model, orig_geom_cnt, saved_orig_ids, orig_ptr, orig_cnt, backups, orig_u16, own_u16)
            } else {
                (0, 0, None, 0, 0, Vec::new(), Vec::new(), Vec::new())
            }
        } else {
            (0, 0, None, 0, 0, Vec::new(), Vec::new(), Vec::new())
        };
        crate::log!(
            "native_mesh: MULTI SWAP INSTALLED ped={ped_ptr:#x} hosts={hosts_used:?} verts={n} killed={} hidden_drawables={}",
            killed.len(),
            hidden_drawables.len()
        );
        Some(Self {
            hidden_drawables,
            killed,
            parts,
            ped_ptr,
            hosts: hosts_used.clone(),
            host_comp_idx: hosts_used[0],
            host_drw: 0,
            host_sgs: sgs_all,
            comp_guard,
            saved_lods: Vec::new(),
            host_rds: Vec::new(),
            hide_others: false,
            new_md_hdr: 0,
            geom: 0,
            model: pal_model,
            orig_model_geom_count,
            own_palette,
            orig_pal_u16,
            own_pal_u16,
            palmap_backup,
            direct_backup,
            in_place_backup: None,
            orig_palette_ptr,
            orig_matrix_count,
            saved_vb: SavedVbFull {
                vb: 0,
                vcl: 0,
                orig_elem_count: 0,
                orig_cpu_ptr: 0,
                orig_d3d_res: 0,
                orig_view: 0,
                orig_gpu_va: 0,
                orig_vcl_offsets: [0; 52],
                orig_vcl_vert_count: 0,
            },
            meshlet_data: 0,
            orig_md_buf: 0,
            orig_md_header: 0,
            new_vb_sga_buf: 0,
            new_md_sga_buf: 0,
            pending_tex,
            pending_aux,
            tex_bound: false,
            bound_tex: None,
            tex_backup: ShaderTextureBackup::default(),
        })
    }

    /// Polls the queued albedo `RuntimeTexture` and binds it onto `DiffuseTex` once ready.
    pub fn tick_texture(&mut self, g: &Game<'_>) {
        if self.tex_bound {
            return;
        }
        let Some(rt) = self.pending_tex else {
            self.tex_bound = true;
            return;
        };
        if !rt.is_ready(g) || self.pending_aux.iter().flatten().any(|t| !t.is_ready(g)) {
            return;
        }
        if let Some(tex_ptr) = resolve_runtime_texture_ptr(g, rt) {
            let aux = |t: Option<RuntimeTexture>| t.and_then(|t| resolve_runtime_texture_ptr(g, t));
            let bindings = TextureBindings {
                diffuse: Some(tex_ptr),
                bump: aux(self.pending_aux[0]),
                spec: aux(self.pending_aux[1]),
            };
            self.bound_tex = Some(bindings);
            let mut total = 0usize;
            for &sg in &self.host_sgs {
                total += bind_shader_group_textures(sg, bindings, &mut self.tex_backup);
                // Some ped shaders (e.g. soldiers' outfit shaders) have no DiffuseTex: their
                // colour comes from sampler 0x0149D3C3. Bind the colour there too.
                total += bind_shader_group_texture_hashes(sg, &[HASH_ALT_DIFFUSE], tex_ptr, &mut self.tex_backup);
            }
            let snapped = self.tex_backup.snapshot_bound();
            let pinned = self.tex_backup.slots.iter().filter(|s| s.streaming_ref != 0).count();
            crate::log!(
                "native_mesh: bound DiffuseTex={tex_ptr:#x} across {} shader slots (backed up {}, pinned streaming refs {}, changed {})",
                total,
                self.tex_backup.slots.len(),
                pinned,
                snapped
            );
        }
        self.tex_bound = true;
    }

    /// Restores the ped's original vertex buffer, meshlet buffer, component LODs,
    /// `model->geom_count`, shader textures, and component visibility masks.
    /// Drops the texture backups so [`restore`](Self::restore) leaves our textures bound: putting
    /// the old ones back makes the game release our views, which crashed on hot reload. Runtime
    /// textures are never freed implicitly, so they stay valid.
    pub fn forget_textures(&mut self) {
        self.tex_backup.slots.clear();
    }

    /// Checks the swap against the ped's current render data. The ped rebuilds and reorders
    /// its component table when its outfit streams (same drawables, different slot indices),
    /// so the host is located by its drawable pointer; when its slot or the table changed,
    /// the hide/LOD patches are re-applied at the new entry instead of treating the swap as
    /// streamed out. Also re-asserts the geometry patches if a stream event reset them.
    /// Returns false when the host drawable is no longer on the ped.
    pub fn reconcile(&mut self, ped: &Ped<'_>) -> bool {
        if !self.parts.is_empty() {
            return self.parts.iter().all(|p| p.live());
        }
        if self.host_drw == 0 || !plausible(self.host_drw) {
            return false;
        }
        let dh = self.comp_guard.draw_handler;
        if ped_draw_handler(ped) != dh || !plausible(dh) || !safe_readable(dh + nm::DH_DRAWABLE, 8) {
            return false;
        }
        let rds = render_data_ptrs(dh);
        if rds.is_empty() {
            return false;
        }
        let mut found = false;
        for rd_ptr in rds {
            if !plausible(rd_ptr) || !safe_readable(rd_ptr + nm::RD_COMP_COUNT, 8) {
                continue;
            }
            let comp_count =
                (unsafe { rd::<u32>(rd_ptr + nm::RD_COMP_COUNT) } as usize).min(MAX_PED_COMPONENTS);
            let entries_ptr = unsafe { rd::<usize>(rd_ptr + nm::RD_COMP_ENTRIES) };
            let Some(idx) = find_host_entry(entries_ptr, comp_count, self.host_drw) else {
                continue;
            };
            found = true;
            let cur_mask = unsafe { rd::<[u32; 2]>(rd_ptr + nm::RD_HIDDEN_MASK) };
            let cur_low = unsafe { rd::<i32>(rd_ptr + nm::RD_LOW_LOD_COUNT) };
            if let Some(h) = self.host_rds.iter_mut().find(|h| h.rd_ptr == rd_ptr) {
                let reindexed = h.keep_idx != idx || h.table != entries_ptr;
                let mask_reset = h.hide && (cur_mask != h.applied_mask || cur_low != 0);
                // The game rewrites the entry's MID/LOW LOD pointers when the ped rebuilds its
                // LOD data, leaving the mask untouched: re-assert them whenever they drifted.
                let lod_reset = safe_readable(h.entry_addr, nm::COMP_ENTRY_STRIDE) && unsafe {
                    rd::<usize>(h.entry_addr + nm::COMP_DRW_MID) != h.host_drw
                        || rd::<usize>(h.entry_addr + nm::COMP_DRW_LOW) != h.host_drw
                };
                if reindexed || mask_reset || lod_reset {
                    if h.hide && cur_mask != h.applied_mask {
                        // The game rewrote the mask: that value is the new original.
                        h.orig_mask = cur_mask;
                    }
                    if h.hide && cur_low != 0 {
                        h.orig_low_lod = cur_low;
                    }
                    h.apply(entries_ptr, comp_count, idx, reindexed);
                    crate::log!(
                        "native_mesh: resynced host comp[{idx}] on render data {rd_ptr:#x} (reindexed={reindexed} mask_reset={mask_reset} lod_reset={lod_reset})"
                    );
                }
            } else {
                let mut h = HostRdPatch::new(rd_ptr, self.host_drw, self.hide_others);
                h.apply(entries_ptr, comp_count, idx, true);
                self.host_rds.push(h);
                let fl = unsafe { rd::<u8>(entries_ptr + idx * nm::COMP_ENTRY_STRIDE + nm::COMP_FLAGS) };
                let m = unsafe { rd::<[u32; 2]>(rd_ptr + nm::RD_HIDDEN_MASK) };
                let sg = unsafe { rd::<usize>(entries_ptr + idx * nm::COMP_ENTRY_STRIDE + nm::COMP_SG_HD) };
                let known_sg = self.host_sgs.contains(&sg);
                crate::log!(
                    "native_mesh: adopted host comp[{idx}] on render data {rd_ptr:#x} count={comp_count} flags={fl:#x} sg={sg:#x} mask={m:#x?} known_sg={known_sg}"
                );
                // A rebuilt render data draws through a fresh shader group: bind the textures to
                // it too, or the body renders with the host's textures.
                if !known_sg && plausible(sg) {
                    if let Some(b) = self.bound_tex {
                        let mut n = bind_shader_group_textures(sg, b, &mut self.tex_backup);
                        if let Some(d) = b.diffuse {
                            n += bind_shader_group_texture_hashes(
                                sg,
                                &[HASH_ALT_DIFFUSE],
                                d,
                                &mut self.tex_backup,
                            );
                        }
                        self.host_sgs.push(sg);
                        crate::log!("native_mesh: bound textures onto adopted shader group {sg:#x} ({n} slots)");
                    }
                }
                // A rebuilt render data gets fresh cached palette maps. When the game built them
                // from the host's original palette, our vertex palette indices resolve to the
                // wrong bones and the mesh tears apart; rewrite any map still holding the
                // original mapping, exactly as `install` does.
                if self.own_palette.is_some()
                    && !self.orig_pal_u16.is_empty()
                    && !self.own_pal_u16.is_empty()
                {
                    let mut fixed = 0usize;
                    for mp in find_cached_palette_maps_for_want(dh, &self.orig_pal_u16) {
                        if !safe_readable(mp, self.own_pal_u16.len() * 2) {
                            continue;
                        }
                        // The find verified the map still holds the original mapping; keep the
                        // first rewrite's backup if this address was already recorded.
                        let orig: Vec<u16> = (0..self.own_pal_u16.len())
                            .map(|k| unsafe { rd::<u16>(mp + k * 2) })
                            .collect();
                        for (k, &bi) in self.own_pal_u16.iter().enumerate() {
                            unsafe { wr::<u16>(mp + k * 2, bi) };
                        }
                        if !self.palmap_backup.iter().any(|(a, _)| *a == mp) {
                            self.palmap_backup.push((mp, orig));
                        }
                        fixed += 1;
                    }
                    if fixed > 0 {
                        crate::log!(
                            "native_mesh: rewrote {fixed} rebuilt cached palette map(s) for our palette"
                        );
                    }
                }
            }
        }
        if !found {
            return false;
        }
        if let Some(h) = self.host_rds.first() {
            self.host_comp_idx = h.keep_idx;
        }
        // Re-assert geometry-level patches if a stream event reset them to the stock values.
        if !plausible(self.meshlet_data) || !safe_readable(self.meshlet_data + nm::MD_BUFFER, 8) {
            return false;
        }
        let md = unsafe { rd::<usize>(self.meshlet_data + nm::MD_BUFFER) };
        if self.new_md_sga_buf != 0 {
            if md == self.orig_md_buf {
                unsafe { wr::<usize>(self.meshlet_data + nm::MD_BUFFER, self.new_md_sga_buf) };
                crate::log!("native_mesh: re-applied meshlet buffer");
            } else if md != self.new_md_sga_buf {
                return false;
            }
        } else if md != self.orig_md_buf {
            return false;
        }
        if !NATIVE_SKIP_MD.load(core::sync::atomic::Ordering::Relaxed)
            && safe_readable(self.meshlet_data + nm::MD_HEADER, 8)
            && unsafe { rd::<u64>(self.meshlet_data + nm::MD_HEADER) } != self.new_md_hdr
        {
            unsafe { wr::<u64>(self.meshlet_data + nm::MD_HEADER, self.new_md_hdr) };
        }
        if self.new_vb_sga_buf != 0
            && plausible(self.saved_vb.vb)
            && safe_readable(self.saved_vb.vb + nm::VB_GPU_ADDR, 8)
        {
            let new_cpu = unsafe { rd::<usize>(self.new_vb_sga_buf + nm::SGA_BUF_CPU_PTR) };
            let cur = unsafe { rd::<usize>(self.saved_vb.vb + nm::VB_GPU_ADDR) };
            if cur == self.saved_vb.orig_cpu_ptr {
                unsafe {
                    wr::<u32>(self.saved_vb.vb + nm::VB_VERT_COUNT, rd::<u32>(self.new_vb_sga_buf + nm::SGA_BUF_ELEM_COUNT));
                    wr::<usize>(self.saved_vb.vb + nm::VB_GPU_ADDR, new_cpu);
                    wr::<usize>(self.saved_vb.vb + nm::VB_D3D_RES, rd::<usize>(self.new_vb_sga_buf + nm::SGA_BUF_D3D_RES));
                    wr::<usize>(self.saved_vb.vb + nm::VB_VIEW, rd::<usize>(self.new_vb_sga_buf + nm::SGA_BUF_VIEW));
                    wr::<usize>(self.saved_vb.vb + nm::VB_GPU_VA, rd::<usize>(self.new_vb_sga_buf + nm::SGA_BUF_GPU_ADDR));
                }
                crate::log!("native_mesh: re-applied vertex buffer");
            } else if cur != new_cpu {
                return false;
            }
        }
        if let Some(pal) = self.own_palette.as_ref() {
            if plausible(self.model) && safe_readable(self.model + MODEL_BONE_PALETTE, 16) {
                let cur = unsafe { rd::<usize>(self.model + MODEL_BONE_PALETTE) };
                if cur == self.orig_palette_ptr {
                    unsafe {
                        wr::<usize>(self.model + MODEL_BONE_PALETTE, pal.as_ptr() as usize);
                        wr::<u16>(self.model + nm::MODEL_MATRIX_COUNT, pal.len() as u16);
                    }
                    crate::log!("native_mesh: re-applied bone palette");
                } else if cur != pal.as_ptr() as usize {
                    return false;
                }
            }
        }
        if self.orig_model_geom_count > 1
            && plausible(self.model)
            && safe_readable(self.model + nm::MODEL_GEOM_COUNT, 2)
        {
            let cur = unsafe { rd::<u16>(self.model + nm::MODEL_GEOM_COUNT) };
            if cur != 1 && cur == self.orig_model_geom_count {
                unsafe { wr::<u16>(self.model + nm::MODEL_GEOM_COUNT, 1) };
            } else if cur != 1 {
                return false;
            }
        }
        true
    }

    /// Periodic diagnostic dump of everything the single-host swap patched, as the renderer
    /// would read it (the trainer calls this every couple of seconds while the swap is live).
    pub fn diagnose(&self) {
        let dh = self.comp_guard.draw_handler;
        let r8 = |a: usize| rd_chk::<usize>(a).unwrap_or(0);
        let direct = r8(dh + nm::DH_DRAWABLE);
        let rd_render = r8(dh + nm::DH_RENDER_DATA_RENDER);
        let rd_main = r8(dh + nm::DH_RENDER_DATA_MAIN);
        let geom_count_now = if plausible(self.model) && safe_readable(self.model + nm::MODEL_GEOM_COUNT, 2) {
            unsafe { rd::<u16>(self.model + nm::MODEL_GEOM_COUNT) }
        } else {
            0xFFFF
        };
        let pal_now = if plausible(self.model) && safe_readable(self.model + MODEL_BONE_PALETTE, 10) {
            unsafe { rd::<usize>(self.model + MODEL_BONE_PALETTE) }
        } else {
            0
        };
        crate::log!(
            "native_mesh: diag dh={dh:#x} direct={direct:#x} rd_render={rd_render:#x} rd_main={rd_main:#x} host_drw={:#x} geom={:#x} model={:#x} geom_count={geom_count_now}/{} pal={pal_now:#x} own={:#x} geom_ptr_now={:#x}",
            self.host_drw,
            self.geom,
            self.model,
            self.orig_model_geom_count,
            self.own_palette.as_ref().map_or(0, |p| p.as_ptr() as usize),
            {
                let ga = if plausible(self.model) && safe_readable(self.model + nm::MODEL_GEOMS, 8) {
                    unsafe { rd::<usize>(self.model + nm::MODEL_GEOMS) }
                } else { 0 };
                if plausible(ga) { unsafe { rd::<usize>(ga) } } else { 0 }
            }
        );
        for h in &self.host_rds {
            if !plausible(h.rd_ptr) || !safe_readable(h.rd_ptr + nm::RD_HIDDEN_MASK, 8) {
                continue;
            }
            let mask = unsafe { rd::<[u32; 2]>(h.rd_ptr + nm::RD_HIDDEN_MASK) };
            let low = unsafe { rd::<i32>(h.rd_ptr + nm::RD_LOW_LOD_COUNT) };
            let entries = unsafe { rd::<usize>(h.rd_ptr + nm::RD_COMP_ENTRIES) };
            let count = (unsafe { rd::<u32>(h.rd_ptr + nm::RD_COMP_COUNT) } as usize).min(MAX_PED_COMPONENTS);
            let same = entries == h.table && count > h.keep_idx && safe_readable(h.entry_addr, nm::COMP_ENTRY_STRIDE);
            let (flags, drw, sg, mid, mid_sg, lowp) = if same {
                unsafe {
                    (
                        rd::<u8>(h.entry_addr + nm::COMP_FLAGS),
                        rd::<usize>(h.entry_addr + nm::COMP_DRW_HD),
                        rd::<usize>(h.entry_addr + nm::COMP_SG_HD),
                        rd::<usize>(h.entry_addr + nm::COMP_DRW_MID),
                        rd::<usize>(h.entry_addr + nm::COMP_SG_MID),
                        rd::<usize>(h.entry_addr + nm::COMP_DRW_LOW),
                    )
                }
            } else {
                (0, 0, 0, 0, 0, 0)
            };
            crate::log!(
                "native_mesh: diag rd={:#x} same_table={same} idx={} count={count} mask={mask:#x?} applied={:#x?} low={low} flags={flags:#x} hd_is_host={} mid_is_host={} low_is_host={} mid_sg_is_hd={}",
                h.rd_ptr,
                h.keep_idx,
                h.applied_mask,
                drw == h.host_drw,
                mid == h.host_drw,
                lowp == h.host_drw,
                sg != 0 && mid_sg == sg
            );
        }
        let (md_buf, md_hdr) = if plausible(self.meshlet_data) && safe_readable(self.meshlet_data, 16) {
            unsafe { (rd::<usize>(self.meshlet_data + nm::MD_BUFFER), rd::<u64>(self.meshlet_data + nm::MD_HEADER)) }
        } else {
            (0, 0)
        };
        let (vb_cnt, vb_addr, vb_view) = if plausible(self.saved_vb.vb) && safe_readable(self.saved_vb.vb + nm::VB_VERT_COUNT, 0x40) {
            unsafe {
                (
                    rd::<u32>(self.saved_vb.vb + nm::VB_VERT_COUNT),
                    rd::<usize>(self.saved_vb.vb + nm::VB_GPU_ADDR),
                    rd::<usize>(self.saved_vb.vb + nm::VB_VIEW),
                )
            }
        } else {
            (0, 0, 0)
        };
        let new_cpu = rd_chk::<usize>(self.new_vb_sga_buf + nm::SGA_BUF_CPU_PTR).unwrap_or(0);
        crate::log!(
            "native_mesh: diag geom md_buf={md_buf:#x} (new={:#x} orig={:#x}) md_hdr={md_hdr:#x} (new={:#x}) vb_count={vb_cnt} (orig={}) vb_addr={vb_addr:#x} (orig={:#x} new={new_cpu:#x}) vb_view={vb_view:#x} meshlet_data={:#x}",
            self.new_md_sga_buf,
            self.orig_md_buf,
            self.new_md_hdr,
            self.saved_vb.orig_elem_count,
            self.saved_vb.orig_cpu_ptr,
            self.meshlet_data
        );
        // LOD0 models of the host drawable and of the draw handler's direct drawable.
        for (tag, drw) in [("host_drw", self.host_drw), ("direct", direct)] {
            if !plausible(drw) || !safe_readable(drw + nm::DRAWABLE_LODS, 8) {
                continue;
            }
            let lod0 = unsafe { rd::<usize>(drw + nm::DRAWABLE_LODS) };
            let masks = unsafe { rd::<[u32; 4]>(drw + nm::DRAWABLE_BUCKET_MASKS) };
            if !plausible(lod0) || !safe_readable(lod0 + nm::LOD_MODELS, 10) {
                crate::log!("native_mesh: diag {tag} drw={drw:#x} buckets={masks:#x?} lod0 unreadable");
                continue;
            }
            let mc = unsafe { rd::<u16>(lod0 + nm::LOD_COUNT) };
            let ms = unsafe { rd::<usize>(lod0 + nm::LOD_MODELS) };
            let mut parts = String::new();
            for k in 0..(mc as usize).min(4) {
                let m = if plausible(ms) { unsafe { rd::<usize>(ms + k * 8) } } else { 0 };
                let (gn, g0) = if plausible(m) && safe_readable(m + nm::MODEL_GEOM_COUNT, 2) {
                    unsafe {
                        let n = rd::<u16>(m + nm::MODEL_GEOM_COUNT);
                        let ga = rd::<usize>(m + nm::MODEL_GEOMS);
                        let g = if plausible(ga) { rd::<usize>(ga) } else { 0 };
                        (n, g)
                    }
                } else {
                    (0, 0)
                };
                let vc = if plausible(g0) { inspect_geometry(g0).map_or(0, |d| d.vert_count) } else { 0 };
                let _ = core::fmt::Write::write_fmt(
                    &mut parts,
                    format_args!("[{k}] model={m:#x} geoms={gn} geom0={g0:#x} verts={vc} pal={} ; ", model_palette(m).len()),
                );
            }
            crate::log!("native_mesh: diag {tag} drw={drw:#x} buckets={masks:#x?} lod0_models={mc} {parts}");
        }
    }

    pub fn restore(&mut self, g: &Game<'_>) {
        let all_live = self.parts.iter().all(|p| p.live());
        // Always restore shader textures (each slot is checked for liveness; pins are released
        // even for a streamed-out shader) BEFORE our runtime textures are released below.
        if !self.tex_backup.slots.is_empty() {
            let restored = self.tex_backup.restore();
            crate::log!("native_mesh: restored {restored}/{} shader texture slots", self.tex_backup.slots.len());
        }
        for (d, orig) in self.hidden_drawables.drain(..) {
            if safe_readable(d + nm::DRAWABLE_BUCKET_MASKS, 16)
                && unsafe { rd::<[u32; 4]>(d + nm::DRAWABLE_BUCKET_MASKS) } == [0; 4]
                && looks_like_drawable(d)
            {
                unsafe { wr::<[u32; 4]>(d + nm::DRAWABLE_BUCKET_MASKS, orig) };
            }
        }
        for (md, hdr) in self.killed.drain(..) {
            if all_live
                && safe_readable(md + nm::MD_HEADER, 8)
                && unsafe { rd::<u64>(md + nm::MD_HEADER) } == hdr & !0x7FFF
            {
                unsafe { wr::<u64>(md + nm::MD_HEADER, hdr) };
            }
        }
        for p in self.parts.drain(..) {
            p.restore();
        }
        for h in &self.host_rds {
            h.restore();
        }
        for (m, orig) in self.palmap_backup.drain(..) {
            if !all_live {
                continue;
            }
            for (k, v) in orig.iter().enumerate() {
                unsafe { wr::<u16>(m + k * 2, *v) };
            }
        }
        if let Some((drw, orig)) = self.direct_backup.take() {
            if plausible(drw) {
                unsafe { wr::<[u32; 4]>(drw + nm::DRAWABLE_BUCKET_MASKS, orig) };
            }
        }
        if let Some((vbp, vb, mdp, md)) = self.in_place_backup.take() {
            unsafe {
                core::ptr::copy_nonoverlapping(vb.as_ptr(), vbp as *mut u8, vb.len());
                core::ptr::copy_nonoverlapping(md.as_ptr(), mdp as *mut u8, md.len());
            }
        }
        if let Some(rt) = self.pending_tex.take() {
            rt.release(g);
        }
        for t in self.pending_aux.iter_mut() {
            if let Some(rt) = t.take() {
                rt.release(g);
            }
        }
        unsafe {
            if plausible(self.saved_vb.vb) {
                wr::<u32>(self.saved_vb.vb + nm::VB_VERT_COUNT, self.saved_vb.orig_elem_count);
                wr::<usize>(self.saved_vb.vb + nm::VB_GPU_ADDR, self.saved_vb.orig_cpu_ptr);
                wr::<usize>(self.saved_vb.vb + nm::VB_D3D_RES, self.saved_vb.orig_d3d_res);
                wr::<usize>(self.saved_vb.vb + nm::VB_VIEW, self.saved_vb.orig_view);
                wr::<usize>(self.saved_vb.vb + nm::VB_GPU_VA, self.saved_vb.orig_gpu_va);
            }
            if plausible(self.saved_vb.vcl) {
                for ch in 0..52 {
                    wr::<u32>(
                        self.saved_vb.vcl + nm::VCL_OFFSETS + ch * 4,
                        self.saved_vb.orig_vcl_offsets[ch],
                    );
                }
                wr::<u32>(self.saved_vb.vcl + nm::VCL_VERT_COUNT, self.saved_vb.orig_vcl_vert_count);
            }
            if plausible(self.meshlet_data) {
                wr::<usize>(self.meshlet_data + nm::MD_BUFFER, self.orig_md_buf);
                wr::<u64>(self.meshlet_data + nm::MD_HEADER, self.orig_md_header);
            }
            if plausible(self.model) {
                if self.orig_model_geom_count != 0 {
                    wr::<u16>(self.model + nm::MODEL_GEOM_COUNT, self.orig_model_geom_count);
                }
                if let Some(orig_ids) = self.own_palette.as_ref() {
                    if !self.parts.is_empty() {
                        // Multi-part swap overwrote the game's own palette array in place.
                        if plausible(self.orig_palette_ptr)
                            && viper_rt::sys::query(self.orig_palette_ptr)
                                .is_some_and(|r| r.writable() && self.orig_palette_ptr + orig_ids.len() * 4 <= r.base + r.size)
                        {
                            for (k, &id) in orig_ids.iter().enumerate() {
                                wr::<u32>(self.orig_palette_ptr + k * 4, id);
                            }
                        }
                    } else {
                        wr::<usize>(self.model + MODEL_BONE_PALETTE, self.orig_palette_ptr);
                        wr::<u16>(self.model + nm::MODEL_MATRIX_COUNT, self.orig_matrix_count);
                    }
                }
            }
            for s in &self.saved_lods {
                if plausible(s.entry_addr) {
                    wr::<usize>(s.entry_addr + nm::COMP_DRW_MID, s.orig_drw_mid);
                    wr::<usize>(s.entry_addr + nm::COMP_SG_MID, s.orig_sg_mid);
                    wr::<usize>(s.entry_addr + nm::COMP_DRW_LOW, s.orig_drw_low);
                    wr::<usize>(s.entry_addr + nm::COMP_SG_LOW, s.orig_sg_low);
                }
            }
        }
        self.comp_guard.restore();
        crate::log!("native_mesh: SWAP RESTORED ped={:#x} comp[{}]", self.ped_ptr, self.host_comp_idx);
    }
}

/// Logs, per ped component, geom[0]'s vertex count, attribute mask, and the position
/// quantization offset/scale stored in its vertex buffer header (`f32` words 24..31).
static SKEL_FOR_PROBE: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

#[allow(dead_code)]
fn log_component_quantization(dh: usize) {
    let Some(&rd_ptr) = render_data_ptrs(dh).first() else { return };
    let comp_count = (unsafe { rd::<u32>(rd_ptr + nm::RD_COMP_COUNT) } as usize).min(MAX_PED_COMPONENTS);
    let entries = unsafe { rd::<usize>(rd_ptr + nm::RD_COMP_ENTRIES) };
    if !plausible(entries) {
        return;
    }
    for i in 0..comp_count {
        let e = entries + i * nm::COMP_ENTRY_STRIDE;
        let drw = unsafe { rd::<usize>(e + nm::COMP_DRW_HD) };
        if !plausible(drw) {
            continue;
        }
        let lod0 = unsafe { rd::<usize>(drw + nm::DRAWABLE_LODS) };
        if !plausible(lod0) {
            continue;
        }
        let models = unsafe { rd::<usize>(lod0 + nm::LOD_MODELS) };
        let mcnt = unsafe { rd::<u16>(lod0 + nm::LOD_COUNT) } as usize;
        if !plausible(models) {
            continue;
        }
        for mi in 0..mcnt.min(4) {
            let model = unsafe { rd::<usize>(models + mi * 8) };
            let Some(md) = inspect_model(model) else { continue };
            let geoms = unsafe { rd::<usize>(model + nm::MODEL_GEOMS) };
            if !plausible(geoms) {
                continue;
            }
            {
                let pal = unsafe { rd::<usize>(model + 0x28) };
                if plausible(pal) && (i == 7 || i == 5) {
                    let skel = SKEL_FOR_PROBE.load(core::sync::atomic::Ordering::Relaxed);
                    let mut pl = String::new();
                    for k in 0..(md.matrix_count as usize).min(64) {
                        let id = unsafe { rd::<u32>(pal + k * 4) };
                        let bi = skeleton_bone_index(skel, id);
                        let _ = core::fmt::Write::write_fmt(&mut pl, format_args!("{k}:{id:08x}->{bi:?} "));
                    }
                    crate::log!("native_mesh: palette comp[{i}] {pl}");
                }

            }
            for gi in 0..(md.geom_count as usize).min(6) {
                let geom = unsafe { rd::<usize>(geoms + gi * 8) };
                let Some(gd) = inspect_geometry(geom) else { continue };
                if !plausible(gd.vb_gpu_addr) {
                    continue;
                }
                let f = |w: usize| unsafe { rd::<f32>(gd.vb_gpu_addr + w * 4) };
                let vcl = unsafe { rd::<usize>(gd.vb + nm::VB_CHANNEL_LAYOUT) };
                let n = if plausible(vcl) { (unsafe { rd::<u32>(vcl + nm::VCL_VERT_COUNT) }) >> 10 } else { 0 };
                crate::log!(
                    "native_mesh: quant comp[{i}] model[{mi}] geom[{gi}] verts={n} mats={} mask={:#x} off=({:.4},{:.4},{:.4}) scale=({:.3e},{:.3e},{:.3e}) w27={:#x} w31={:.2}",
                    md.matrix_count,
                    gd.attr_mask,
                    f(24), f(25), f(26), f(28), f(29), f(30),
                    unsafe { rd::<u32>(gd.vb_gpu_addr + 27 * 4) },
                    f(31)
                );
            }
        }
    }
}

/// Decodes vertex `i`'s position from a RAGE9 SoA vertex buffer at CPU address `vb` whose
/// position channel starts at byte `off`, exactly as the game's mesh shaders do:
/// `A = w0 >> 8`, `B = (w0 & 0xFF) | ((w1 & 0xFFFF) << 8)`, `C = w1 >> 16`, each scaled by header
/// `f32` words 28..30 and offset by words 24..26, then permuted by header word 27
/// (0 = identity, 1 = swap Y/Z, 2 = swap X/Z).
pub fn decode_position(vb: usize, off: usize, i: usize) -> [f32; 3] {
    unsafe {
        let w0 = rd::<u32>(vb + off + i * 8);
        let w1 = rd::<u32>(vb + off + i * 8 + 4);
        let a = (w0 >> 8) as f32;
        let b = ((w0 & 0xFF) | ((w1 & 0xFFFF) << 8)) as f32;
        let c = (w1 >> 16) as f32;
        let f = |w: usize| rd::<f32>(vb + w * 4);
        let x = a * f(28) + f(24);
        let y = b * f(29) + f(25);
        let z = c * f(30) + f(26);
        match rd::<u32>(vb + 27 * 4) {
            0 => [x, y, z],
            1 => [x, z, y],
            _ => [z, y, x],
        }
    }
}

/// Logs sampled vertices of every ped component next to the bind-pose position of their
/// dominant palette bone, to pin down the vertex space vs the skeleton's object space.
#[allow(dead_code)]
fn log_vertex_vs_bone(dh: usize, skel: usize) {
    let binds = crate::bone_rig::bind_object_positions(skel);
    let Some(&rd_ptr) = render_data_ptrs(dh).first() else { return };
    let comp_count = (unsafe { rd::<u32>(rd_ptr + nm::RD_COMP_COUNT) } as usize).min(MAX_PED_COMPONENTS);
    let entries = unsafe { rd::<usize>(rd_ptr + nm::RD_COMP_ENTRIES) };
    if !plausible(entries) {
        return;
    }
    for ci in 0..comp_count {
        let e = entries + ci * nm::COMP_ENTRY_STRIDE;
        let drw = unsafe { rd::<usize>(e + nm::COMP_DRW_HD) };
        if !plausible(drw) {
            continue;
        }
        let lod0 = unsafe { rd::<usize>(drw + nm::DRAWABLE_LODS) };
        if !plausible(lod0) {
            continue;
        }
        let models = unsafe { rd::<usize>(lod0 + nm::LOD_MODELS) };
        if !plausible(models) {
            continue;
        }
        let model = unsafe { rd::<usize>(models) };
        let pal = model_palette(model);
        let geoms = unsafe { rd::<usize>(model + nm::MODEL_GEOMS) };
        if pal.is_empty() || !plausible(geoms) {
            continue;
        }
        let geom = unsafe { rd::<usize>(geoms) };
        let Some(gd) = inspect_geometry(geom) else { continue };
        let vcl = unsafe { rd::<usize>(gd.vb + nm::VB_CHANNEL_LAYOUT) };
        if !plausible(vcl) || !plausible(gd.vb_gpu_addr) || (gd.attr_mask & (1 << 20)) == 0 {
            continue;
        }
        let n = (unsafe { rd::<u32>(vcl + nm::VCL_VERT_COUNT) } >> 10) as usize;
        let off0 = unsafe { rd::<u32>(vcl + nm::VCL_OFFSETS) } as usize;
        let off16 = unsafe { rd::<u32>(vcl + nm::VCL_OFFSETS + 16 * 4) } as usize;
        let off20 = unsafe { rd::<u32>(vcl + nm::VCL_OFFSETS + 20 * 4) } as usize;
        let st20 = unsafe { rd::<u8>(vcl + nm::VCL_STRIDES + 20) } as usize;
        if n < 100 || (st20 != 16 && st20 != 4) {
            continue;
        }
        let mut line = String::new();
        let mut shown = 0;
        let mut i = 0usize;
        while i < n && shown < 6 {
            let w = unsafe { rd::<u8>(gd.vb_gpu_addr + off16 + i * 4) };
            if w >= 250 {
                let pi = if st20 == 16 {
                    (unsafe { rd::<u32>(gd.vb_gpu_addr + off20 + i * 16) } & 0xFFFF) as usize
                } else {
                    (unsafe { rd::<u8>(gd.vb_gpu_addr + off20 + i * 4) }) as usize
                };
                let p = decode_position(gd.vb_gpu_addr, off0, i);
                let bone = pal.get(pi).and_then(|&id| skeleton_bone_index(skel, id));
                let bp = bone.and_then(|b| binds.get(b as usize).copied().flatten());
                let lateral = bp.is_some_and(|q| q[0].abs() > 0.12);
                if let (Some(b), Some(bp), true) = (bone, bp, lateral) {
                    let _ = core::fmt::Write::write_fmt(
                        &mut line,
                        format_args!(
                            "v=({:.3},{:.3},{:.3}) bone{b}=({:.3},{:.3},{:.3}) | ",
                            p[0], p[1], p[2], bp[0], bp[1], bp[2]
                        ),
                    );
                    shown += 1;
                }
            }
            i += n / 3000 + 1;
        }
        crate::log!("native_mesh: vtx comp[{ci}] st20={st20} sel={} {line}", unsafe { rd::<u32>(gd.vb_gpu_addr + 27 * 4) });
    }
}

static MESHLET_TEST: spin_free::Slot = spin_free::Slot::new();

mod spin_free {
    use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    /// Saved (meshlet_data, original buffer, original header) of the meshlet-rebuild test.
    pub struct Slot {
        md: AtomicUsize,
        buf: AtomicUsize,
        hdr: AtomicU64,
    }
    impl Slot {
        pub const fn new() -> Self {
            Self { md: AtomicUsize::new(0), buf: AtomicUsize::new(0), hdr: AtomicU64::new(0) }
        }
        pub fn set(&self, md: usize, buf: usize, hdr: u64) {
            self.buf.store(buf, Ordering::Relaxed);
            self.hdr.store(hdr, Ordering::Relaxed);
            self.md.store(md, Ordering::Relaxed);
        }
        pub fn take(&self) -> Option<(usize, usize, u64)> {
            let md = self.md.swap(0, Ordering::Relaxed);
            (md != 0).then(|| (md, self.buf.load(Ordering::Relaxed), self.hdr.load(Ordering::Relaxed)))
        }
    }
}

static VB_TEST: spin_free::Slot = spin_free::Slot::new();

struct HideSlot(core::sync::atomic::AtomicPtr<PedComponentGuard>);
impl HideSlot {
    fn put(&self, g: PedComponentGuard) {
        let old = self.0.swap(alloc::boxed::Box::into_raw(alloc::boxed::Box::new(g)), core::sync::atomic::Ordering::Relaxed);
        if !old.is_null() {
            drop(unsafe { alloc::boxed::Box::from_raw(old) });
        }
    }
    fn lock_take(&self) -> Option<PedComponentGuard> {
        let p = self.0.swap(core::ptr::null_mut(), core::sync::atomic::Ordering::Relaxed);
        (!p.is_null()).then(|| *unsafe { alloc::boxed::Box::from_raw(p) })
    }
}
static HIDE_TEST: HideSlot = HideSlot(core::sync::atomic::AtomicPtr::new(core::ptr::null_mut()));
static VB_TEST_VCL: core::sync::atomic::AtomicPtr<(usize, [u32; 52])> = core::sync::atomic::AtomicPtr::new(core::ptr::null_mut());
static VB_TEST_BACKUP: core::sync::atomic::AtomicPtr<Vec<u8>> = core::sync::atomic::AtomicPtr::new(core::ptr::null_mut());

/// Test: re-encodes the positions of `ped`'s largest component in place with our quantizer
/// (header words 24..31 + channel 0), leaving every other channel as the game wrote it.
/// `stage >= 2` also rewrites weights (ch16 = dominant 255, ch17 = 0); `stage >= 3` also points all
/// four slot-8 indices at the vertex's first index. `stage = 0` restores.
pub fn vb_reencode_test(ped: &Ped<'_>, stage: u32) {
    if let Some((vbp, len, _)) = VB_TEST.take() {
        let b = VB_TEST_BACKUP.swap(core::ptr::null_mut(), core::sync::atomic::Ordering::Relaxed);
        if !b.is_null() {
            let backup = unsafe { alloc::boxed::Box::from_raw(b) };
            unsafe { core::ptr::copy_nonoverlapping(backup.as_ptr(), vbp as *mut u8, len.min(backup.len())) };
        }
        let v = VB_TEST_VCL.swap(core::ptr::null_mut(), core::sync::atomic::Ordering::Relaxed);
        if !v.is_null() {
            let b = unsafe { alloc::boxed::Box::from_raw(v) };
            for ch in 0..52 {
                unsafe { wr::<u32>(b.0 + nm::VCL_OFFSETS + ch * 4, b.1[ch]) };
            }
        }
        crate::log!("native_mesh: vb test restored");
    }
    if let Some(g) = HIDE_TEST.lock_take() {
        restore_ped_components(&g);
        crate::log!("native_mesh: hide test restored");
    }
    if stage == 0 {
        return;
    }
    if stage == 8 {
        // Hide every component except the largest one, without touching any data.
        let dh = ped_draw_handler(ped);
        let Some(&rd_ptr) = render_data_ptrs(dh).first() else { return };
        let entries = unsafe { rd::<usize>(rd_ptr + nm::RD_COMP_ENTRIES) };
        let cc = (unsafe { rd::<u32>(rd_ptr + nm::RD_COMP_COUNT) } as usize).min(MAX_PED_COMPONENTS);
        let mut best = (0usize, 0usize);
        for i in 0..cc {
            let drw = unsafe { rd::<usize>(entries + i * nm::COMP_ENTRY_STRIDE + nm::COMP_DRW_HD) };
            if !plausible(drw) { continue; }
            let lod0 = unsafe { rd::<usize>(drw + nm::DRAWABLE_LODS) };
            let models = if plausible(lod0) { unsafe { rd::<usize>(lod0 + nm::LOD_MODELS) } } else { 0 };
            let model = if plausible(models) { unsafe { rd::<usize>(models) } } else { 0 };
            let geoms = if plausible(model) { unsafe { rd::<usize>(model + nm::MODEL_GEOMS) } } else { 0 };
            if !plausible(geoms) { continue; }
            let Some(gd) = inspect_geometry(unsafe { rd::<usize>(geoms) }) else { continue };
            let vcl = if plausible(gd.vb) { unsafe { rd::<usize>(gd.vb + nm::VB_CHANNEL_LAYOUT) } } else { 0 };
            if !plausible(vcl) { continue; }
            let n = (unsafe { rd::<u32>(vcl + nm::VCL_VERT_COUNT) } >> 10) as usize;
            if n > best.1 { best = (i, n); }
        }
        if let Some(g) = hide_ped_components(ped, Some(best.0)) {
            crate::log!("native_mesh: hide test keeps comp[{}]", best.0);
            HIDE_TEST.put(g);
        }
        return;
    }
    let dh = ped_draw_handler(ped);
    let Some(&rd_ptr) = render_data_ptrs(dh).first() else { return };
    let entries = unsafe { rd::<usize>(rd_ptr + nm::RD_COMP_ENTRIES) };
    let comp_count = (unsafe { rd::<u32>(rd_ptr + nm::RD_COMP_COUNT) } as usize).min(MAX_PED_COMPONENTS);
    let mut best: Option<(usize, usize, GeometryDesc, usize)> = None;
    for i in 0..comp_count {
        let drw = unsafe { rd::<usize>(entries + i * nm::COMP_ENTRY_STRIDE + nm::COMP_DRW_HD) };
        if !plausible(drw) {
            continue;
        }
        let lod0 = unsafe { rd::<usize>(drw + nm::DRAWABLE_LODS) };
        let models = if plausible(lod0) { unsafe { rd::<usize>(lod0 + nm::LOD_MODELS) } } else { 0 };
        let model = if plausible(models) { unsafe { rd::<usize>(models) } } else { 0 };
        let geoms = if plausible(model) { unsafe { rd::<usize>(model + nm::MODEL_GEOMS) } } else { 0 };
        if !plausible(geoms) {
            continue;
        }
        let Some(gd) = inspect_geometry(unsafe { rd::<usize>(geoms) }) else { continue };
        let vcl = if plausible(gd.vb) { unsafe { rd::<usize>(gd.vb + nm::VB_CHANNEL_LAYOUT) } } else { 0 };
        if !plausible(vcl) || !plausible(gd.vb_gpu_addr) {
            continue;
        }
        let n = (unsafe { rd::<u32>(vcl + nm::VCL_VERT_COUNT) } >> 10) as usize;
        if best.as_ref().is_none_or(|b| n > b.3) {
            best = Some((i, vcl, gd, n));
        }
    }
    let Some((ci, vcl, gd, n)) = best else { return };
    let vb = gd.vb_gpu_addr;
    let off = |ch: usize| unsafe { rd::<u32>(vcl + nm::VCL_OFFSETS + ch * 4) } as usize;
    let st = |ch: usize| unsafe { rd::<u8>(vcl + nm::VCL_STRIDES + ch) } as usize;
    let mut len = 128usize;
    for ch in 0..52 {
        if (gd.attr_mask & (1u64 << ch)) != 0 {
            len = len.max(off(ch) + st(ch) * n);
        }
    }
    if stage == 7 {
        let md_cpu = unsafe { rd::<usize>(gd.meshlet_buf + nm::SGA_BUF_CPU_PTR) };
        let w0 = if plausible(md_cpu) { unsafe { rd::<u32>(md_cpu) } } else { 0 };
        let mut hand = [0u32; 256];
        let mut all = [0u32; 256];
        for i in 0..n {
            let p = decode_position(vb, off(0), i);
            let b = [p[2], p[1], p[0]];
            let f = unsafe { rd::<u8>(vb + off(20) + i * st(20)) } as usize;
            all[f] += 1;
            if b[0].abs() > 0.45 {
                hand[f] += 1;
            }
        }
        let mut hl = String::new();
        let mut al = String::new();
        for v in 0..256 {
            if hand[v] > 0 {
                let _ = core::fmt::Write::write_fmt(&mut hl, format_args!("{v}:{} ", hand[v]));
            }
            if all[v] > 0 {
                let _ = core::fmt::Write::write_fmt(&mut al, format_args!("{v}:{} ", all[v]));
            }
        }
        crate::log!("native_mesh: region probe comp[{ci}] md_w0={w0:#010x} hdr32={:#010x} hands[{hl}] all[{al}]", unsafe { rd::<u32>(vb + 32) });
        return;
    }
    let backup = unsafe { core::slice::from_raw_parts(vb as *const u8, len) }.to_vec();
    // Decode to bind space (shader order (C, B, A) after the selector), then re-encode with
    // selector 0: A = bind Z, B = bind Y, C = bind X.
    let bind: Vec<[f32; 3]> = (0..n)
        .map(|i| {
            let p = decode_position(vb, off(0), i); // [x, y, z] slots after our permutation helper
            let sel = unsafe { rd::<u32>(vb + 27 * 4) };
            // decode_position returns (A', B', C') permuted like the shader's (out0,out1,out2);
            // the bone transform consumes (out2, out1, out0).
            let _ = sel;
            [p[2], p[1], p[0]]
        })
        .collect();
    let lift = if stage == 9 { 0.5 } else { 0.0 };
    let vs: Vec<[f32; 3]> = bind.iter().map(|&b| bind_to_vertex_space([b[0], b[1], b[2] + lift])).collect();
    let mut lo = [f32::MAX; 3];
    let mut hi = [f32::MIN; 3];
    for p in &vs {
        for a in 0..3 {
            lo[a] = lo[a].min(p[a]);
            hi[a] = hi[a].max(p[a]);
        }
    }
    if stage == 4 {
        // Full encoder: own geometry through build_native_vb (new layout + header), in place.
        let Some(tpl) = (unsafe { SoaTemplate::from_live(gd.vdecl, gd.vb) }) else { return };
        let pidx: Vec<[u16; 4]> = (0..n)
            .map(|i| {
                let first = if st(20) == 4 {
                    (unsafe { rd::<u8>(vb + off(20) + i * 4) }) as u16
                } else {
                    (unsafe { rd::<u32>(vb + off(20) + i * 16) } & 0xFFFF) as u16
                };
                [first; 4]
            })
            .collect();
        let weights = alloc::vec![[1.0f32, 0.0, 0.0, 0.0]; n];
        let normals = alloc::vec![[0.0f32, 0.0, 1.0]; n];
        let Some(built) = build_native_vb(&tpl, &vs, &normals, &[], &[], &pidx, &weights) else { return };
        if built.bytes.len() > len {
            crate::log!("native_mesh: vb test 4: built {} > {len}", built.bytes.len());
            return;
        }
        let mut vcl_backup = [0u32; 52];
        unsafe {
            core::ptr::copy_nonoverlapping(built.bytes.as_ptr(), vb as *mut u8, built.bytes.len());
            for ch in 0..52 {
                vcl_backup[ch] = rd::<u32>(vcl + nm::VCL_OFFSETS + ch * 4);
                if built.channel_offsets[ch] != 0 {
                    wr::<u32>(vcl + nm::VCL_OFFSETS + ch * 4, built.channel_offsets[ch]);
                }
            }
        }
        let mut hdr = String::new();
        for w in 0..24usize {
            let _ = core::fmt::Write::write_fmt(&mut hdr, format_args!("{:08x}/{:08x} ", tpl.header_u32[w], u32::from_le_bytes(built.bytes[w * 4..w * 4 + 4].try_into().unwrap())));
        }
        crate::log!("native_mesh: vb test stage=4 comp[{ci}] verts={n} bytes={} of {len} hdr old/new: {hdr}", built.bytes.len());
        VB_TEST_VCL.store(alloc::boxed::Box::into_raw(alloc::boxed::Box::new((vcl, vcl_backup))), core::sync::atomic::Ordering::Relaxed);
        VB_TEST_BACKUP.store(alloc::boxed::Box::into_raw(alloc::boxed::Box::new(backup)), core::sync::atomic::Ordering::Relaxed);
        VB_TEST.set(vb, len, 0);
        return;
    }
    let max_q = [16_777_215.0f32, 16_777_215.0, 65_535.0];
    let scale = [0, 1, 2].map(|a| ((hi[a] - lo[a]) / max_q[a]).max(1e-12));
    unsafe {
        for (i, p) in vs.iter().enumerate() {
            let q = |a: usize| (((p[a] - lo[a]) / scale[a] + 0.5) as u32).min(max_q[a] as u32);
            let (a, b, c) = (q(0), q(1), q(2));
            wr::<u32>(vb + off(0) + i * 8, (a << 8) | (b & 0xFF));
            wr::<u32>(vb + off(0) + i * 8 + 4, ((b >> 8) & 0xFFFF) | (c << 16));
        }
        for a in 0..3 {
            wr::<f32>(vb + (24 + a) * 4, lo[a]);
            wr::<f32>(vb + (28 + a) * 4, scale[a]);
        }
        let old_sel = rd::<u32>(vb + 27 * 4);
        wr::<u32>(vb + 27 * 4, 0);
        if stage >= 2 && (gd.attr_mask & (1 << 16)) != 0 {
            for i in 0..n {
                wr::<u32>(vb + off(16) + i * 4, 255);
                if (gd.attr_mask & (1 << 17)) != 0 {
                    wr::<u32>(vb + off(17) + i * 4, 0);
                }
            }
        }
        if stage >= 3 && (gd.attr_mask & (1 << 20)) != 0 {
            for i in 0..n {
                if st(20) == 4 {
                    let b0 = rd::<u8>(vb + off(20) + i * 4) as u32;
                    wr::<u32>(vb + off(20) + i * 4, b0 * 0x0101_0101);
                } else {
                    let w0 = rd::<u32>(vb + off(20) + i * 16) & 0xFFFF;
                    for k in 0..4 {
                        wr::<u32>(vb + off(20) + i * 16 + k * 4, w0);
                    }
                }
            }
        }
        crate::log!(
            "native_mesh: vb test stage={stage} comp[{ci}] verts={n} old_sel={old_sel} lo=({:.3},{:.3},{:.3}) st20={} mask={:#x}",
            lo[0], lo[1], lo[2], st(20), gd.attr_mask
        );
    }
    VB_TEST_BACKUP.store(alloc::boxed::Box::into_raw(alloc::boxed::Box::new(backup)), core::sync::atomic::Ordering::Relaxed);
    VB_TEST.set(vb, len, 0);
}

/// Test: rebuilds the meshlet buffer of `ped`'s largest component from its own triangles with
/// [`build_rage_meshlet_buf`] and swaps only that (vertex buffer untouched). If the component
/// disappears, our meshlet encoding is wrong. `restore = true` undoes it.
pub fn meshlet_rebuild_test(ped: &Ped<'_>, restore: bool) {
    if let Some((md, buf, hdr)) = MESHLET_TEST.take() {
        unsafe {
            wr::<usize>(md + nm::MD_BUFFER, buf);
            wr::<u64>(md + nm::MD_HEADER, hdr);
        }
        crate::log!("native_mesh: meshlet test restored");
    }
    if restore {
        return;
    }
    let dh = ped_draw_handler(ped);
    let Some(&rd_ptr) = render_data_ptrs(dh).first() else { return };
    let comp_count = (unsafe { rd::<u32>(rd_ptr + nm::RD_COMP_COUNT) } as usize).min(MAX_PED_COMPONENTS);
    let entries = unsafe { rd::<usize>(rd_ptr + nm::RD_COMP_ENTRIES) };
    if !plausible(entries) {
        return;
    }
    let mut best: Option<(usize, usize, GeometryDesc, usize)> = None;
    for i in 0..comp_count {
        let drw = unsafe { rd::<usize>(entries + i * nm::COMP_ENTRY_STRIDE + nm::COMP_DRW_HD) };
        if !plausible(drw) {
            continue;
        }
        let lod0 = unsafe { rd::<usize>(drw + nm::DRAWABLE_LODS) };
        if !plausible(lod0) {
            continue;
        }
        let models = unsafe { rd::<usize>(lod0 + nm::LOD_MODELS) };
        if !plausible(models) {
            continue;
        }
        let model = unsafe { rd::<usize>(models) };
        let geoms = if plausible(model) { unsafe { rd::<usize>(model + nm::MODEL_GEOMS) } } else { 0 };
        if !plausible(geoms) {
            continue;
        }
        let Some(gd) = inspect_geometry(unsafe { rd::<usize>(geoms) }) else { continue };
        let vcl = if plausible(gd.vb) { unsafe { rd::<usize>(gd.vb + nm::VB_CHANNEL_LAYOUT) } } else { 0 };
        if !gd.has_meshlets() || !plausible(vcl) {
            continue;
        }
        let n = (unsafe { rd::<u32>(vcl + nm::VCL_VERT_COUNT) } >> 10) as usize;
        if best.as_ref().is_none_or(|b| n > b.3) {
            best = Some((i, vcl, gd, n));
        }
    }
    let Some((ci, vcl, gd, n)) = best else { return };
    let md_cpu = unsafe { rd::<usize>(gd.meshlet_buf + nm::SGA_BUF_CPU_PTR) };
    if !plausible(md_cpu) || !plausible(gd.vb_gpu_addr) {
        return;
    }
    let w = |k: usize| unsafe { rd::<u32>(md_cpu + k * 4) };
    let mc = (w(0) & 0x7FFF) as usize;
    let tp = w(1) as usize;
    let pbase = 3 + 4 * mc;
    let vbase = pbase + tp;
    let vidx = |k: usize| (w(vbase + k / 2) >> (16 * (k & 1))) & 0xFFFF;
    let mut indices = Vec::new();
    for m in 0..mc {
        let d0 = w(3 + 4 * m);
        let d1 = w(4 + 4 * m);
        let pc = (((d0 >> 7) & 0x7F) + 1) as usize;
        let po = (d1 >> 16) as usize;
        let vo = (d1 & 0xFFFF) as usize;
        for t in 0..pc {
            let p = w(pbase + po + t);
            for sh in [0, 7, 14] {
                indices.push(vidx(vo + ((p >> sh) & 0x7F) as usize));
            }
        }
    }
    let off0 = unsafe { rd::<u32>(vcl + nm::VCL_OFFSETS) } as usize;
    let positions: Vec<[f32; 3]> = (0..n).map(|i| decode_position(gd.vb_gpu_addr, off0, i)).collect();
    let asset = GlbAsset {
        positions,
        normals: Vec::new(),
        tangents: Vec::new(),
        uvs: Vec::new(),
        colors: Vec::new(),
        joints: Vec::new(),
        weights: Vec::new(),
        indices,
        triangle_materials: Vec::new(),
        joint_names: Vec::new(),
        inverse_bind_matrices: Vec::new(),
        materials: Vec::new(),
        coord_system: glb::CoordSystem::GltfYUp,
    };
    let pack = NativeMeshPack::from_glb(&asset, |_| 0);
    let Some((words, hdr)) = build_rage_meshlet_buf(&pack) else {
        crate::log!("native_mesh: meshlet test: build failed");
        return;
    };
    let bytes = unsafe { core::slice::from_raw_parts(words.as_ptr() as *const u8, words.len() * 4) };
    let Some(newbuf) = (unsafe { create_sga_buffer_from_template(gd.meshlet_buf, bytes, 4) }) else {
        return;
    };
    MESHLET_TEST.set(gd.meshlet_data, gd.meshlet_buf, gd.meshlet_header);
    unsafe {
        wr::<usize>(gd.meshlet_data + nm::MD_BUFFER, newbuf);
        wr::<u64>(gd.meshlet_data + nm::MD_HEADER, hdr);
    }
    crate::log!(
        "native_mesh: meshlet test comp[{ci}] verts={n} tris={} orig_meshlets={mc} new_meshlets={} hdr {:#x} -> {hdr:#x}",
        asset.indices.len() / 3,
        pack.meshlets.len(),
        gd.meshlet_header
    );
}

/// Finds the game's cached palette -> skeleton-index maps (`u16` arrays) for `model`, reached
/// from the render data as `*(*(rd + 0x90) + off) + 2`. They are built once from the model's bone
/// palette, so a swap that installs its own palette must rewrite them too.
pub fn find_cached_palette_maps(dh: usize, skel: usize, model: usize) -> Vec<usize> {
    let pal = model_palette(model);
    if pal.len() < 2 {
        return Vec::new();
    }
    let want: Vec<u16> = pal.iter().map(|&id| skeleton_bone_index(skel, id).unwrap_or(-1) as u16).collect();
    find_cached_palette_maps_for_want(dh, &want)
}

/// Same as [`find_cached_palette_maps`], using a precomputed `want` array of original skeleton
/// bone indices (so it still matches after `model`'s palette pointer has already been replaced).
pub fn find_cached_palette_maps_for_want(dh: usize, want: &[u16]) -> Vec<usize> {
    let mut out = Vec::new();
    if want.len() < 2 {
        return out;
    }
    let writable = |p: usize, len: usize| {
        plausible(p) && viper_rt::sys::query(p).is_some_and(|r| r.writable() && p + len <= r.base + r.size)
    };
    let need_bytes = 2 + want.len() * 2;
    for rd_ptr in render_data_ptrs(dh) {
        let x = unsafe { rd::<usize>(rd_ptr + 0x90) };
        if !plausible(x) {
            continue;
        }
        let Some(xr) = viper_rt::sys::query(x).filter(|r| r.readable()) else {
            continue;
        };
        let max_off = ((xr.base + xr.size).saturating_sub(x)).min(0x1000) & !7usize;
        for off in (0..max_off).step_by(8) {
            let y = unsafe { rd::<usize>(x + off) };
            if !writable(y, need_bytes) {
                continue;
            }
            let ok = want.iter().take(8).enumerate().all(|(k, &w)| {
                let got = unsafe { rd::<u16>(y + 2 + k * 2) };
                got == w || (w == u16::MAX && got == 0)
            });
            if ok && !out.contains(&(y + 2)) {
                out.push(y + 2);
            }
        }
    }
    out
}

/// Searches memory reachable from comp `ci`'s draw entry, the render data, the draw handler and
/// the model (fields and one pointer hop, 0x200 bytes each) for an array holding the skeleton
/// indices of the model's first palette entries (u16 or u32), i.e. a cached palette -> bone map.
#[allow(dead_code)]
fn find_palette_map(dh: usize, skel: usize, ci: usize) {
    let Some(&rd_ptr) = render_data_ptrs(dh).first() else { return };
    let entries = unsafe { rd::<usize>(rd_ptr + nm::RD_COMP_ENTRIES) };
    let entry = entries + ci * nm::COMP_ENTRY_STRIDE;
    let drw = unsafe { rd::<usize>(entry + nm::COMP_DRW_HD) };
    let lod0 = if plausible(drw) { unsafe { rd::<usize>(drw + nm::DRAWABLE_LODS) } } else { 0 };
    let models = if plausible(lod0) { unsafe { rd::<usize>(lod0 + nm::LOD_MODELS) } } else { 0 };
    let model = if plausible(models) { unsafe { rd::<usize>(models) } } else { 0 };
    let pal = model_palette(model);
    if pal.len() < 4 {
        return;
    }
    let want: Vec<u32> = pal.iter().take(4).map(|&id| skeleton_bone_index(skel, id).unwrap_or(-1) as u32).collect();
    crate::log!("native_mesh: palmap search comp[{ci}] want={want:?} entry={entry:#x} rd={rd_ptr:#x} dh={dh:#x} drw={drw:#x} model={model:#x}");
    let roots = [("entry", entry), ("rd", rd_ptr), ("dh", dh), ("drw", drw), ("model", model), ("skel", skel)];
    let scan = |tag: &str, base: usize, hop: usize| {
        if !plausible(base) || !viper_rt::sys::query(base).is_some_and(|r| r.readable() && base + 0x400 <= r.base + r.size) {
            return;
        }
        for off in (0..0x400usize).step_by(2) {
            let a = base + off;
            let u16s = [0, 1, 2, 3].map(|k| unsafe { rd::<u16>(a + k * 2) } as u32);
            let u32s = [0, 1, 2, 3].map(|k| unsafe { rd::<u32>(a + k * 4) });
            if u16s.as_slice() == want.as_slice() {
                crate::log!("native_mesh: palmap FOUND u16 at {tag}+hop{hop:#x}+{off:#x} = {a:#x}");
            }
            if off % 4 == 0 && u32s.as_slice() == want.as_slice() {
                crate::log!("native_mesh: palmap FOUND u32 at {tag}+hop{hop:#x}+{off:#x} = {a:#x}");
            }
        }
    };
    let ok = |p: usize| {
        plausible(p)
            && (p & 7) == 0
            && viper_rt::sys::query(p).is_some_and(|r| r.readable() && p + 0x400 <= r.base + r.size)
    };
    for (tag, root) in roots {
        if !plausible(root) {
            continue;
        }
        scan(tag, root, usize::MAX);
        for f in (0..0x400usize).step_by(8) {
            let p = unsafe { rd::<usize>(root + f) };
            if !ok(p) {
                continue;
            }
            scan(tag, p, f);
            for f2 in (0..0x200usize).step_by(8) {
                let p2 = unsafe { rd::<usize>(p + f2) };
                if ok(p2) {
                    scan(tag, p2, (f << 16) | f2);
                }
            }
        }
    }
    crate::log!("native_mesh: palmap search done");
}

/// Logs every drawable-looking pointer within the draw handler (`dh + 0..0x400`, one hop), with
/// its LOD0 model/geometry vertex counts, to find what else draws the ped (hair, props).
fn probe_handler_drawables(dh: usize) {
    let readable = |p: usize, len: usize| {
        plausible(p) && viper_rt::sys::query(p).is_some_and(|r| r.readable() && p + len <= r.base + r.size)
    };
    // Candidates: draw handler and render data fields, and one pointer hop from the render data.
    let mut cands: Vec<(String, usize)> = Vec::new();
    for off in (0..0x400usize).step_by(8) {
        cands.push((alloc::format!("dh+{off:#x}"), unsafe { rd::<usize>(dh + off) }));
    }
    for rdp in render_data_ptrs(dh) {
        if !readable(rdp, 0x400) {
            continue;
        }
        for off in (0..0x400usize).step_by(8) {
            let p = unsafe { rd::<usize>(rdp + off) };
            cands.push((alloc::format!("rd+{off:#x}"), p));
            if readable(p, 0x200) {
                for o2 in (0..0x200usize).step_by(8) {
                    cands.push((alloc::format!("rd+{off:#x}->+{o2:#x}"), unsafe { rd::<usize>(p + o2) }));
                }
            }
        }
    }
    let mut seen: Vec<usize> = Vec::new();
    crate::log!("native_mesh: drawable probe: {} candidate pointers", cands.len());
    for (tag, p) in cands {
        if seen.contains(&p) {
            continue;
        }
        let off = 0usize;
        let _ = off;
        if !readable(p, 0x100) || !looks_like_drawable(p) {
            continue;
        }
        let lod0 = unsafe { rd::<usize>(p + nm::DRAWABLE_LODS) };
        let models = if readable(lod0, 0x10) { unsafe { rd::<usize>(lod0 + nm::LOD_MODELS) } } else { 0 };
        let mcnt = if readable(lod0, 0x10) { unsafe { rd::<u16>(lod0 + nm::LOD_COUNT) } } else { 0 };
        let mut info = String::new();
        for mi in 0..(mcnt as usize).min(4) {
            let model = if readable(models, 0x20) { unsafe { rd::<usize>(models + mi * 8) } } else { 0 };
            if let Some(md) = inspect_model(model) {
                let geoms = unsafe { rd::<usize>(model + nm::MODEL_GEOMS) };
                let g0 = if readable(geoms, 8) { unsafe { rd::<usize>(geoms) } } else { 0 };
                let vc = inspect_geometry(g0).map_or(0, |g| g.vert_count);
                let _ = core::fmt::Write::write_fmt(&mut info, format_args!("m{mi}(geoms={} verts~{vc}) ", md.geom_count));
            }
        }
        let b = unsafe { rd::<[u32; 4]>(p + nm::DRAWABLE_BUCKET_MASKS) };
        seen.push(p);
        crate::log!("native_mesh: drawable {tag} = {p:#x} buckets={b:x?} {info}");
    }
}

/// Dumps the best host component's raw SoA vertex buffer, channel table, and meshlet buffer of
/// `ped` to `<game>\\viper_vbdump.bin` so the encodings can be studied offline.
///
/// Layout: `b"VBD1"`, `attr_mask: u64`, `vert_count: u32`, `formats: [u8; 52]`,
/// `offsets: [u32; 52]`, `strides: [u8; 52]`, `vb_len: u32`, `md_len: u32`, then the VB bytes
/// and the meshlet bytes.
pub fn dump_host_geometry(ped: &Ped<'_>) -> bool {
    let dh = ped_draw_handler(ped);
    if !plausible(dh) {
        return false;
    }
    SKEL_FOR_PROBE.store(ped_skeleton(ped), core::sync::atomic::Ordering::Relaxed);
    probe_handler_drawables(dh);
    let Some((comp, _drw, _model, geom, _)) = find_best_host_component(dh) else {
        return false;
    };
    let Some(gd) = inspect_geometry(geom) else {
        return false;
    };
    let vcl = unsafe { rd::<usize>(gd.vb + nm::VB_CHANNEL_LAYOUT) };
    if !plausible(vcl) || !plausible(gd.vb_gpu_addr) {
        return false;
    }
    let n = unsafe { rd::<u32>(vcl + nm::VCL_VERT_COUNT) } >> 10;
    let mut out = Vec::new();
    out.extend_from_slice(b"VBD1");
    out.extend_from_slice(&gd.attr_mask.to_le_bytes());
    out.extend_from_slice(&n.to_le_bytes());
    let mut vb_len = 128usize;
    let mut offs = [0u32; 52];
    let mut strides = [0u8; 52];
    for ch in 0..52usize {
        out.push(unsafe { rd::<u8>(gd.vdecl + nm::VDECL_FORMATS + ch) });
        offs[ch] = unsafe { rd::<u32>(vcl + nm::VCL_OFFSETS + ch * 4) };
        strides[ch] = unsafe { rd::<u8>(vcl + nm::VCL_STRIDES + ch) };
        if (gd.attr_mask & (1u64 << ch)) != 0 {
            vb_len = vb_len.max(offs[ch] as usize + strides[ch] as usize * n as usize);
        }
    }
    for o in offs {
        out.extend_from_slice(&o.to_le_bytes());
    }
    out.extend_from_slice(&strides);
    let md_cpu = if plausible(gd.meshlet_buf) {
        unsafe { rd::<usize>(gd.meshlet_buf + nm::SGA_BUF_CPU_PTR) }
    } else {
        0
    };
    let md_len = if plausible(md_cpu) {
        (unsafe { rd::<u32>(gd.meshlet_buf + nm::SGA_BUF_ELEM_COUNT) } as usize * 4).min(64 << 20)
    } else {
        0
    };
    let vb_len = vb_len.min(64 << 20);
    out.extend_from_slice(&(vb_len as u32).to_le_bytes());
    out.extend_from_slice(&(md_len as u32).to_le_bytes());
    out.extend_from_slice(unsafe { core::slice::from_raw_parts(gd.vb_gpu_addr as *const u8, vb_len) });
    if md_len > 0 {
        out.extend_from_slice(unsafe { core::slice::from_raw_parts(md_cpu as *const u8, md_len) });
    }
    let mut path = crate::files::game_folder();
    path.push_str("\\viper_vbdump.bin");
    let wide: Vec<u16> = path.encode_utf16().collect();
    let wp = viper_rt::sys::WidePath::join(&[&wide], "");
    let ok = viper_rt::sys::write_file_atomic(&wp, &out);
    crate::log!(
        "native_mesh: dumped comp[{comp}] geom={geom:#x} verts={n} vb_len={vb_len} md_len={md_len} mesh_hdr={:#x} -> {path} ok={ok}",
        gd.meshlet_header
    );
    ok
}

// --- Live Ped Probing / Diagnostics --------------------------------------------------------------

/// Logs the full native RAGE9 drawable, vertex buffer, index buffer, meshlet buffer, shader
/// texture locals, and skeleton (body + facial) bone indices of `ped` for verification.
pub fn probe_ped(_g: &Game<'_>, ped: &Ped<'_>) {
    let Ok(ped_ptr) = ped.entity().live() else {
        crate::log!("native_mesh: ped is not alive");
        return;
    };
    if !plausible(ped_ptr) {
        crate::log!("native_mesh: invalid ped ptr {ped_ptr:#x}");
        return;
    }

    let skel = ped_skeleton(ped);
    if plausible(skel) {
        let (prim, total, active) = unsafe {
            (
                rd::<i32>(skel + nm::SKEL_PRIMARY_BONES),
                rd::<u32>(skel + nm::SKEL_TOTAL_BONES),
                rd::<i32>(skel + nm::SKEL_ACTIVE_BONES),
            )
        };
        let pelvis = skeleton_bone_index(skel, nm::BONE_PELVIS);
        let spine3 = skeleton_bone_index(skel, nm::BONE_SPINE3);
        let head = skeleton_bone_index(skel, nm::BONE_HEAD);
        let l_arm = skeleton_bone_index(skel, nm::BONE_L_UPPER_ARM);
        let r_arm = skeleton_bone_index(skel, nm::BONE_R_UPPER_ARM);
        let l_thigh = skeleton_bone_index(skel, nm::BONE_L_THIGH);
        let r_thigh = skeleton_bone_index(skel, nm::BONE_R_THIGH);
        crate::log!(
            "native_mesh: ped={ped_ptr:#x} skel={skel:#x} bones=(prim={prim} total={total} active={active}) idx=(pelvis={pelvis:?} spine3={spine3:?} head={head:?} l_arm={l_arm:?} r_arm={r_arm:?} l_thigh={l_thigh:?} r_thigh={r_thigh:?})"
        );

        let f_root = skeleton_bone_index(skel, joaat_lower("FACIAL_C_FacialRoot"));
        let fb_root = skeleton_bone_index(skel, joaat_lower("FB_Root"));
        let f_jaw = skeleton_bone_index(skel, joaat_lower("FB_Jaw"));
        let f_rjaw = skeleton_bone_index(skel, joaat_lower("FB_Retargeting_Jaw"));
        let f_leye = skeleton_bone_index(skel, joaat_lower("FB_L_Eyeball"));
        let f_reye = skeleton_bone_index(skel, joaat_lower("FB_R_Eyeball"));
        let f_llid = skeleton_bone_index(skel, joaat_lower("FB_Retargeting_L_EyeLid"));
        let f_rlid = skeleton_bone_index(skel, joaat_lower("FB_Retargeting_R_EyeLid"));
        let f_lbrow = skeleton_bone_index(skel, joaat_lower("FB_Retargeting_L_EyebrowInner"));
        let f_llip = skeleton_bone_index(skel, joaat_lower("FB_Retargeting_L_LipUpper"));
        let f_rlip = skeleton_bone_index(skel, joaat_lower("FB_Retargeting_R_LipUpper"));
        let f_chin = skeleton_bone_index(skel, joaat_lower("FB_Retargeting_C_Chin"));
        let f_tongue = skeleton_bone_index(skel, joaat_lower("FB_Tongue00"));
        crate::log!(
            "native_mesh: facial idx=(root={f_root:?} fb_root={fb_root:?} jaw={f_jaw:?} rjaw={f_rjaw:?} chin={f_chin:?} l_eye={f_leye:?} r_eye={f_reye:?} l_lid={f_llid:?} r_lid={f_rlid:?} l_brow={f_lbrow:?} l_lip={f_llip:?} r_lip={f_rlip:?} tongue={f_tongue:?})"
        );
    } else {
        crate::log!("native_mesh: ped={ped_ptr:#x} skel=NULL");
    }

    let dh = unsafe { rd::<usize>(ped_ptr + g::ENTITY_DRAWABLE) };
    if !plausible(dh) {
        crate::log!("native_mesh: ped={ped_ptr:#x} draw_handler=NULL");
        return;
    }
    let direct_drw = unsafe { rd::<usize>(dh + nm::DH_DRAWABLE) };
    let rd_render = unsafe { rd::<usize>(dh + nm::DH_RENDER_DATA_RENDER) };
    let rd_main = unsafe { rd::<usize>(dh + nm::DH_RENDER_DATA_MAIN) };
    crate::log!(
        "native_mesh: draw_handler={dh:#x} direct_drw={direct_drw:#x} rd_render={rd_render:#x} rd_main={rd_main:#x}"
    );

    if plausible(direct_drw) {
        probe_drawable("direct", direct_drw, true);
    }

    if plausible(rd_render) {
        probe_render_data("render", rd_render, true);
    }
    if plausible(rd_main) && rd_main != rd_render {
        probe_render_data("main", rd_main, !plausible(rd_render));
    }
}

fn probe_render_data(tag: &str, rd_ptr: usize, inspect_drawables: bool) {
    let comp_count = unsafe { rd::<u32>(rd_ptr + nm::RD_COMP_COUNT) };
    let entries_ptr = unsafe { rd::<usize>(rd_ptr + nm::RD_COMP_ENTRIES) };
    let low_lod_count = unsafe { rd::<i32>(rd_ptr + nm::RD_LOW_LOD_COUNT) };
    let hidden_mask = unsafe { rd::<[u32; 2]>(rd_ptr + nm::RD_HIDDEN_MASK) };
    crate::log!(
        "native_mesh: render_data[{tag}]={rd_ptr:#x} comps={comp_count} entries={entries_ptr:#x} low_lod={low_lod_count} hidden=[{:#010x}, {:#010x}]",
        hidden_mask[0],
        hidden_mask[1]
    );

    if comp_count == 0 || comp_count as usize > MAX_PED_COMPONENTS || !plausible(entries_ptr) {
        return;
    }

    let mut detailed = 0usize;
    for i in 0..comp_count as usize {
        let entry = entries_ptr + i * nm::COMP_ENTRY_STRIDE;
        let drw_hd = unsafe { rd::<usize>(entry + nm::COMP_DRW_HD) };
        let sg_hd = unsafe { rd::<usize>(entry + nm::COMP_SG_HD) };
        let drw_mid = unsafe { rd::<usize>(entry + nm::COMP_DRW_MID) };
        let sg_mid = unsafe { rd::<usize>(entry + nm::COMP_SG_MID) };
        let drw_low = unsafe { rd::<usize>(entry + nm::COMP_DRW_LOW) };
        let sg_low = unsafe { rd::<usize>(entry + nm::COMP_SG_LOW) };
        let flags = unsafe { rd::<u8>(entry + nm::COMP_FLAGS) };
        crate::log!(
            "native_mesh:   comp[{i}] flags={flags:#04x} hd=(drw={drw_hd:#x} sg={sg_hd:#x}) mid=(drw={drw_mid:#x} sg={sg_mid:#x}) low=(drw={drw_low:#x} sg={sg_low:#x})"
        );

        if inspect_drawables {
            let drw = if plausible(drw_hd) {
                drw_hd
            } else if plausible(drw_mid) {
                drw_mid
            } else if plausible(drw_low) {
                drw_low
            } else {
                0
            };
            if drw != 0 {
                probe_drawable("comp", drw, detailed < 2);
                detailed += 1;
            }
        }
    }
}

fn probe_drawable(tag: &str, drw: usize, dump_bytes: bool) {
    let sg = unsafe { rd::<usize>(drw + nm::DRAWABLE_SHADER_GROUP) };
    let lod0 = unsafe { rd::<usize>(drw + nm::DRAWABLE_LODS) };
    let b0 = unsafe { rd::<u32>(drw + nm::DRAWABLE_BUCKET_MASKS) };
    let sg_cnt = if plausible(sg) { unsafe { rd::<u16>(sg + nm::SG_COUNT) } } else { 0 };
    crate::log!(
        "native_mesh:   {tag} drw={drw:#x} sg={sg:#x} (shaders={sg_cnt}) lod0={lod0:#x} bucket0={b0:#x}"
    );

    if dump_bytes && plausible(sg) && sg_cnt > 0 {
        let shaders = unsafe { rd::<usize>(sg + nm::SG_SHADERS) };
        if plausible(shaders) {
            let sh0 = unsafe { rd::<usize>(shaders) };
            if plausible(sh0) {
                let tpl = unsafe { rd::<usize>(sh0 + nm::SHADER_TEMPLATE) };
                let eff = if plausible(tpl) { unsafe { rd::<usize>(tpl) } } else { 0 };
                if plausible(eff) {
                    let lcnt = unsafe { rd::<u8>(eff + nm::EFFECT_LOCAL_COUNT) };
                    let locals = unsafe { rd::<usize>(eff + nm::EFFECT_LOCALS) };
                    crate::log!("native_mesh:     shader[0]={sh0:#x} eff={eff:#x} locals={lcnt}");
                    if plausible(locals) {
                        for li in 0..(lcnt.min(24) as usize) {
                            let lp = locals + li * 16;
                            let nh = unsafe { rd::<u32>(lp) };
                            let sh = unsafe { rd::<u32>(lp + 4) };
                            let slot = unsafe { rd::<u16>(lp + 8) };
                            let ty = unsafe { rd::<u8>(lp + 12) };
                            if ty == VAR_TYPE_TEXTURE {
                                crate::log!(
                                    "native_mesh:       tex local[{li}] name={nh:#010x} sem={sh:#010x} slot={slot}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    if !plausible(lod0) {
        return;
    }
    let models = unsafe { rd::<usize>(lod0 + nm::LOD_MODELS) };
    let mcnt = unsafe { rd::<u16>(lod0 + nm::LOD_COUNT) };
    if !plausible(models) || mcnt == 0 {
        return;
    }
    for mi in 0..(mcnt.min(4) as usize) {
        let model = unsafe { rd::<usize>(models + mi * 8) };
        let Some(mdesc) = inspect_model(model) else {
            continue;
        };
        crate::log!(
            "native_mesh:     model[{mi}]={model:#x} geoms={} mat_cnt={} mask={:#x} flags={:#x}",
            mdesc.geom_count,
            mdesc.matrix_count,
            mdesc.mask,
            mdesc.flags
        );
        let geoms = unsafe { rd::<usize>(model + nm::MODEL_GEOMS) };
        if !plausible(geoms) {
            continue;
        }
        for gi in 0..(mdesc.geom_count.min(3) as usize) {
            let geom = unsafe { rd::<usize>(geoms + gi * 8) };
            let Some(gd) = inspect_geometry(geom) else {
                continue;
            };
            crate::log!(
                "native_mesh:       geom[{gi}]={geom:#x} vb=(n={} stride={} gpu={:#x}) ib=(n={} stride={} gpu={:#x}) vdecl_mask={:#x} preskin={:#x} md=(cnt={} hdr={:#x} buf={:#x} gpu={:#x})",
                gd.vert_count,
                gd.vert_stride,
                gd.vb_gpu_addr,
                gd.index_count,
                gd.index_stride,
                gd.ib_gpu_addr,
                gd.attr_mask,
                gd.preskin,
                gd.meshlet_count,
                gd.meshlet_header,
                gd.meshlet_buf,
                gd.meshlet_gpu_addr
            );
            if dump_bytes && gi == 0 {
                if plausible(gd.vdecl) && plausible(gd.vb) {
                    let vcl = unsafe { rd::<usize>(gd.vb + nm::VB_CHANNEL_LAYOUT) };
                    let actual_vc = if plausible(vcl) {
                        unsafe { rd::<u32>(vcl + nm::VCL_VERT_COUNT) >> 10 }
                    } else {
                        0
                    };
                    let mut ch_info = String::new();
                    for ch in 0..52usize {
                        if (gd.attr_mask & (1u64 << ch)) != 0 {
                            let fmt = unsafe { rd::<u8>(gd.vdecl + nm::VDECL_FORMATS + ch) };
                            let (off, strd) = if plausible(vcl) {
                                unsafe {
                                    (
                                        rd::<u32>(vcl + nm::VCL_OFFSETS + ch * 4),
                                        rd::<u8>(vcl + nm::VCL_STRIDES + ch),
                                    )
                                }
                            } else {
                                (0, 0)
                            };
                            let _ = core::fmt::Write::write_fmt(
                                &mut ch_info,
                                format_args!("ch{ch}(fmt={fmt} off={off:#x} str={strd}) "),
                            );
                        }
                    }
                    crate::log!(
                        "native_mesh:         soa vcl={vcl:#x} actual_verts={actual_vc} channels=[{ch_info}]"
                    );
                }
                if plausible(gd.vb_gpu_addr) && gd.vert_count >= 4 {
                    let vb_flags = unsafe { rd::<u16>(gd.vb + nm::SGA_BUF_FLAGS) };
                    let vb_tf = unsafe { rd::<u16>(gd.vb + nm::SGA_BUF_TYPE_FMT) };
                    let mut vhex = String::new();
                    for wi in 0..32usize.min(gd.vert_count as usize) {
                        let val = unsafe { rd::<u32>(gd.vb_gpu_addr + wi * 4) };
                        let _ = core::fmt::Write::write_fmt(&mut vhex, format_args!("{val:08x} "));
                    }
                    crate::log!("native_mesh:         vb flags={vb_flags:#06x} tf={vb_tf:#06x} hdr[0..32]=[{vhex}]");
                    // Sample first 2 vertices of ch0 (pos), ch4 (nrm), ch28 (uv) for format verification.
                    let vcl = unsafe { rd::<usize>(gd.vb + nm::VB_CHANNEL_LAYOUT) };
                    if plausible(vcl) {
                        for ch in [0usize, 4, 28] {
                            if (gd.attr_mask & (1u64 << ch)) != 0 {
                                let off = unsafe { rd::<u32>(vcl + nm::VCL_OFFSETS + ch * 4) } as usize;
                                let strd = unsafe { rd::<u8>(vcl + nm::VCL_STRIDES + ch) } as usize;
                                if off >= 0x80 && strd >= 4 && off + strd * 2 <= (gd.vert_count as usize) * 4 {
                                    let w0 = unsafe { rd::<u32>(gd.vb_gpu_addr + off) };
                                    let w1 = unsafe { rd::<u32>(gd.vb_gpu_addr + off + 4) };
                                    let w2 = unsafe { rd::<u32>(gd.vb_gpu_addr + off + strd) };
                                    let w3 = unsafe { rd::<u32>(gd.vb_gpu_addr + off + strd + 4) };
                                    crate::log!(
                                        "native_mesh:         sample ch{ch} off={off:#x} str={strd}: v0=[{w0:08x} {w1:08x}] v1=[{w2:08x} {w3:08x}]"
                                    );
                                }
                            }
                        }
                    }
                }
                if plausible(gd.meshlet_buf) && gd.meshlet_count > 0 {
                    let md_elems = unsafe { rd::<u32>(gd.meshlet_buf + nm::SGA_BUF_ELEM_COUNT) };
                    let md_flags = unsafe { rd::<u16>(gd.meshlet_buf + nm::SGA_BUF_FLAGS) };
                    let md_tf = unsafe { rd::<u16>(gd.meshlet_buf + nm::SGA_BUF_TYPE_FMT) };
                    let md_cpu = unsafe { rd::<usize>(gd.meshlet_buf + nm::SGA_BUF_CPU_PTR) };
                    let md_gpu = gd.meshlet_gpu_addr;
                    let src = if plausible(md_cpu) { md_cpu } else { md_gpu };
                    crate::log!(
                        "native_mesh:         md_buf elems={md_elems} flags={md_flags:#06x} tf={md_tf:#06x} cpu={md_cpu:#x} gpu={md_gpu:#x}"
                    );
                    if plausible(src) {
                        let nwords = (md_elems as usize).min(64);
                        for row in (0..nwords).step_by(16) {
                            let mut mhex = String::new();
                            for wi in row..(row + 16).min(nwords) {
                                let val = unsafe { rd::<u32>(src + wi * 4) };
                                let _ = core::fmt::Write::write_fmt(&mut mhex, format_args!("{val:08x} "));
                            }
                            crate::log!("native_mesh:         md_u32[{row}..]=[{mhex}]");
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joaat_lower_hashes() {
        assert_eq!(joaat_lower(""), 0);
        assert_eq!(joaat_lower("WEAPON_PISTOL"), 0x1B06_D571);
        assert_eq!(joaat_lower("weapon_pistol"), 0x1B06_D571);

        for name in [
            "FACIAL_facialRoot",
            "FACIAL_jaw",
            "FACIAL_L_eye",
            "FACIAL_R_eye",
            "FACIAL_L_lipCorner",
            "FACIAL_R_lipCorner",
        ] {
            assert_eq!(joaat_lower(name), viper_rt::hash::joaat(name), "{name}");
            assert_eq!(
                joaat_lower(name),
                joaat_lower(&name.to_ascii_lowercase()),
                "case-insensitivity for {name}"
            );
        }

        // Verify sampler hashes match layout constants.
        assert_eq!(joaat_lower("DiffuseSampler"), joaat_lower("diffusesampler"));
        const COMPILE_TIME: u32 = joaat_lower("FACIAL_jaw");
        assert_eq!(COMPILE_TIME, joaat_lower("facial_jaw"));
    }

    #[test]
    fn hidden_mask_bit_calculations() {
        // Hide all 0 components -> unchanged
        assert_eq!(compute_hidden_mask([0, 0], 0, None), [0, 0]);

        // Hide all 12 components
        assert_eq!(compute_hidden_mask([0, 0], 12, None), [0x0000_0FFF, 0]);

        // Keep index 0 out of 4
        assert_eq!(compute_hidden_mask([0, 0], 4, Some(0)), [0b1110, 0]);

        // Keep index 31 out of 34 (crosses 32-bit word boundary)
        assert_eq!(
            compute_hidden_mask([0, 0], 34, Some(31)),
            [0x7FFF_FFFF, 0b11]
        );

        // Keep index 33 out of 34 (in second word)
        assert_eq!(
            compute_hidden_mask([0, 0], 34, Some(33)),
            [0xFFFF_FFFF, 0b01]
        );

        // Clamps above 64 without panicking
        assert_eq!(
            compute_hidden_mask([0, 0], 128, None),
            [0xFFFF_FFFF, 0xFFFF_FFFF]
        );

        // Preserves pre-existing bits outside comp_count
        assert_eq!(
            compute_hidden_mask([0x8000_0000, 0x0000_0004], 2, Some(1)),
            [0x8000_0001, 0x0000_0004]
        );
    }

    #[test]
    fn plausible_pointer_validation() {
        assert!(!plausible(0));
        assert!(!plausible(0xFFFF));
        assert!(plausible(0x1_0000));
        assert!(!plausible(0x1_0001));
        assert!(!plausible(0x1_0002));
        assert!(!plausible(0x1_0003));
        assert!(plausible(0x1_0004));
        assert!(plausible(0x0000_7FF7_1234_5678));
        assert!(plausible(0x0000_7FFF_FFFE_FFFC));
        assert!(!plausible(0x0000_7FFF_FFFF_0000));
        assert!(!plausible(usize::MAX));
    }

    #[test]
    fn geometry_desc_flag_helpers() {
        let empty = GeometryDesc::default();
        assert!(!empty.has_meshlets());
        assert!(!empty.has_vertex_buffer());
        assert!(!empty.has_index_buffer());
        assert!(!empty.is_skinned());
        assert!(!empty.has_attr(0));
        assert!(!empty.has_attr(64));
        assert_eq!(empty.attr_count(), 0);

        let raw_hdr = 0xDEAD_BEEF_0000_8000u64 | 42;
        assert_eq!(GeometryDesc::meshlet_count_from_header(raw_hdr), 42);
        let patched_hdr = GeometryDesc::meshlet_header_with_count(raw_hdr, 128);
        assert_eq!(patched_hdr & !0x7FFF_u64, 0xDEAD_BEEF_0000_8000u64);
        assert_eq!(GeometryDesc::meshlet_count_from_header(patched_hdr), 128);

        let desc = GeometryDesc {
            geom: 0x2000_0000,
            vb: 0x2000_1000,
            vert_count: 1024,
            vert_stride: 32,
            vb_gpu_addr: 0x3000_0000,
            ib: 0x2000_2000,
            index_count: 3072,
            index_stride: 2,
            ib_gpu_addr: 0x3001_0000,
            vdecl: 0x2000_3000,
            attr_mask: (1u64 << 0) | (1u64 << 3) | (1u64 << 63),
            preskin: 0x2000_4000,
            meshlet_data: 0x2000_5000,
            meshlet_buf: 0x2000_6000,
            meshlet_header: patched_hdr,
            meshlet_count: GeometryDesc::meshlet_count_from_header(patched_hdr),
            meshlet_gpu_addr: 0x3002_0000,
        };
        assert!(desc.has_meshlets());
        assert!(desc.has_vertex_buffer());
        assert!(desc.has_index_buffer());
        assert!(desc.is_skinned());
        assert!(desc.has_attr(0));
        assert!(!desc.has_attr(1));
        assert!(desc.has_attr(3));
        assert!(desc.has_attr(63));
        assert!(!desc.has_attr(64));
        assert_eq!(desc.attr_count(), 3);
    }

    #[test]
    fn f32_to_f16_conversions() {
        assert_eq!(f32_to_f16(0.0), 0x0000);
        assert_eq!(f32_to_f16(-0.0), 0x8000);
        assert_eq!(f32_to_f16(1.0), 0x3C00);
        assert_eq!(f32_to_f16(-1.0), 0xBC00);
        assert_eq!(f32_to_f16(2.0), 0x4000);
        assert_eq!(f32_to_f16(0.5), 0x3800);
        assert_eq!(f32_to_f16(100_000.0), 0x7BFF); // clamped finite max
    }

    #[test]
    fn rage_soa_vb_and_meshlet_buf_for_ballerina() {
        let path = alloc::format!(
            "{}/../../assets/brainrot/ballerina_cappuccina.glb",
            env!("CARGO_MANIFEST_DIR")
        );
        let Ok(bytes) = std::fs::read(&path) else { return };
        let asset = GlbAsset::from_bytes(&bytes).expect("parse ballerina_cappuccina.glb");

        // Build a template matching live comp[1] (vdecl_mask=0x237330011).
        let mut formats = [0u8; 52];
        let mut old_offsets = [0u32; 52];
        let mut strides = [0u8; 52];
        let chans: &[(usize, u8, u32, u8)] = &[
            (0, 16, 0x80, 8),
            (4, 41, 0x7E0, 4),
            (16, 28, 0xB90, 4),
            (17, 28, 0xF40, 4),
            (20, 3, 0x12F0, 16),
            (21, 3, 0x21B0, 16),
            (24, 28, 0x3070, 4),
            (25, 28, 0x3420, 4),
            (26, 28, 0x37D0, 4),
            (28, 38, 0x3B80, 4),
            (29, 38, 0x3F30, 4),
            (33, 2, 0x42E0, 16),
        ];
        for &(ch, f, o, s) in chans {
            formats[ch] = f;
            old_offsets[ch] = o;
            strides[ch] = s;
        }
        let mut header_u32 = [0u32; 32];
        header_u32[0] = 0x0000_4042; // ch0 off=0x80
        header_u32[1] = 0x0018_3826; // ch24 off=0x3070
        header_u32[2] = 0x0003_F021; // ch4 off=0x7e0
        header_u32[3] = 0x001D_C028; // ch28 off=0x3b80
        header_u32[6] = 0x0005_C826; // ch16 off=0xb90
        header_u32[8] = 0x0009_788C; // ch20 off=0x12f0

        let tpl = SoaTemplate {
            attr_mask: 0x237330011,
            formats,
            old_offsets,
            strides,
            header_u32,
            vert_count: 0,
        };
        let palette: Vec<u32> = (0..asset.joint_names.len() as u32).map(|i| i + 10).collect();
        let built = build_rage_soa_vb_from_template(&asset, &palette, 1, &tpl, 1.0, -1.0)
            .expect("build_rage_soa_vb_from_template");

        assert_eq!(built.vert_count as usize, asset.positions.len());
        assert_eq!(built.bytes.len() % 4, 0);
        // Verify ch0 header dword still points to 0x80 with low byte 0x42.
        let h0 = u32::from_le_bytes(built.bytes[0..4].try_into().unwrap());
        assert_eq!(h0, 0x0000_4042);
        // Verify ch20 header dword points to new ch20 offset with low byte 0x8C.
        let h8 = u32::from_le_bytes(built.bytes[32..36].try_into().unwrap());
        assert_eq!(h8 & 0xFF, 0x8C);
        assert_eq!((h8 >> 8) * 2, built.channel_offsets[20]);

        // Verify meshlet buffer matches exact RAGE9 layout.
        let pack = NativeMeshPack::from_glb(&asset, |id| (id & 0x3F) as u8);
        let (md_words, md_hdr) = build_rage_meshlet_buf(&pack).expect("build_rage_meshlet_buf");
        let mcnt = pack.meshlets.len() as u32;
        assert_eq!(md_words[0], 0x8000_0000 | mcnt);
        let total_prims = md_words[1];
        let total_verts = md_words[2];
        assert_eq!(
            md_words.len(),
            3 + (mcnt as usize) * 4 + (total_prims as usize) + (total_verts as usize + 1) / 2
        );
        assert_eq!((md_hdr & 0x7FFF) as u32, mcnt);
        assert_eq!(((md_hdr >> 16) & 0x7F_FFFF) as u32, total_prims);
        assert_eq!(((md_hdr >> 40) & 0x7F_FFFF) as u32, total_verts);
    }

    #[test]
    fn build_object_soa_vb_quantized_roundtrip() {
        let mut formats = [0u8; 52];
        let mut old_offsets = [0u32; 52];
        let mut strides = [0u8; 52];
        formats[0] = 16; old_offsets[0] = 0x80; strides[0] = 8;
        formats[4] = 41; old_offsets[4] = 0x200; strides[4] = 4;
        formats[24] = 28; old_offsets[24] = 0x300; strides[24] = 4;
        formats[28] = 38; old_offsets[28] = 0x400; strides[28] = 4;
        let mut header_u32 = [0u32; 32];
        header_u32[0] = ((0x80u32 >> 1) << 8) | 0x42;
        header_u32[1] = ((0x300u32 >> 1) << 8) | 0x26;
        header_u32[2] = ((0x200u32 >> 1) << 8) | 0x21;
        header_u32[3] = ((0x400u32 >> 1) << 8) | 0x28;
        header_u32[23] = 0x200;
        header_u32[31] = 4.0f32.to_bits();
        let tpl = SoaTemplate {
            attr_mask: (1u64 << 0) | (1u64 << 4) | (1u64 << 24) | (1u64 << 28),
            formats,
            old_offsets,
            strides,
            header_u32,
            vert_count: 10,
        };
        // Asymmetric box (narrowest on Y = 1.58m, matching Gary 3.26 x 1.58 x 2.76m).
        let pos = [
            [-1.63f32, -0.79, 0.0],
            [1.63, 0.79, 2.76],
            [0.25, -0.10, 1.38],
        ];
        let norms = [[0.0, 0.0, 1.0]; 3];
        let uvs = [[0.25, 0.75], [0.5, 0.5], [0.9, 0.1]];
        let cols = [[255, 255, 255, 255]; 3];
        let built = build_object_soa_vb(&tpl, &pos, &norms, &uvs, &cols).expect("object VB");
        assert_eq!(built.vert_count, 3);
        assert_eq!(built.bytes.len() % 4, 0);

        let rd_u32 = |off: usize| u32::from_le_bytes(built.bytes[off..off + 4].try_into().unwrap());
        let rd_f32 = |off: usize| f32::from_bits(rd_u32(off));
        let axis = rd_u32(27 * 4) as usize;
        assert!(axis < 3, "axis word must be 0..=2, got {axis}");
        // Narrowest extent is axis 1 (Y = 1.58m), so lane C should carry Y (axis == 1).
        assert_eq!(axis, 1);
        let origin = [rd_f32(24 * 4), rd_f32(25 * 4), rd_f32(26 * 4)];
        let step = [rd_f32(28 * 4), rd_f32(29 * 4), rd_f32(30 * 4)];
        let axes = OBJECT_LANE_AXES[axis];
        let ch0 = built.channel_offsets[0] as usize;
        for (i, want) in pos.iter().enumerate() {
            let lo = rd_u32(ch0 + i * 8);
            let hi = rd_u32(ch0 + i * 8 + 4);
            let q = [lo >> 8, (lo & 0xFF) | ((hi & 0xFFFF) << 8), hi >> 16];
            let mut got = [0.0f32; 3];
            for l in 0..3 {
                got[axes[l]] = origin[l] + q[l] as f32 * step[l];
            }
            for a in 0..3 {
                assert!((got[a] - want[a]).abs() < 1e-3, "v[{i}][{a}]: got {} want {}", got[a], want[a]);
            }
        }
    }

    #[test]
    fn build_object_soa_vb_float3_positions() {
        let mut formats = [0u8; 52];
        let mut old_offsets = [0u32; 52];
        let mut strides = [0u8; 52];
        formats[0] = 6; old_offsets[0] = 0x80; strides[0] = 12;
        formats[4] = 6; old_offsets[4] = 0x100; strides[4] = 12;
        formats[28] = 16; old_offsets[28] = 0x200; strides[28] = 8;
        let mut header_u32 = [0u32; 32];
        header_u32[0] = ((0x80u32 >> 1) << 8) | 0x63;
        header_u32[23] = 0x200;
        let tpl = SoaTemplate {
            attr_mask: (1u64 << 0) | (1u64 << 4) | (1u64 << 28),
            formats,
            old_offsets,
            strides,
            header_u32,
            vert_count: 1,
        };
        let pos = [[1.5f32, -2.25, 3.75], [-0.5, 0.25, 0.0]];
        let norms = [[0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        let uvs = [[0.25, 0.75], [1.0, 0.0]];
        let built = build_object_soa_vb(&tpl, &pos, &norms, &uvs, &[]).expect("float3 VB");
        let ch0 = built.channel_offsets[0] as usize;
        for (i, want) in pos.iter().enumerate() {
            for a in 0..3 {
                let o = ch0 + i * 12 + a * 4;
                let v = f32::from_le_bytes(built.bytes[o..o + 4].try_into().unwrap());
                assert_eq!(v, want[a]);
            }
        }
    }

    #[test]
    fn build_object_meshlet_buf_origin_radius_covers_large_object() {
        let asset = GlbAsset {
            positions: alloc::vec![
                [0.0, 0.0, 0.0],
                [10.0, 0.0, 0.0],
                [10.0, 10.0, 10.0],
            ],
            normals: alloc::vec![[0.0, 0.0, 1.0]; 3],
            tangents: Vec::new(),
            uvs: alloc::vec![[0.0, 0.0]; 3],
            colors: Vec::new(),
            joints: Vec::new(),
            weights: Vec::new(),
            indices: alloc::vec![0, 1, 2],
            triangle_materials: alloc::vec![0],
            joint_names: Vec::new(),
            inverse_bind_matrices: Vec::new(),
            materials: Vec::new(),
            coord_system: glb::CoordSystem::GtaZUp,
        };
        let pack = NativeMeshPack::from_glb(&asset, |_| 0);
        let (words, hdr) = build_object_meshlet_buf(&pack, &asset.positions).expect("meshlets");
        assert_eq!(words[0], 0x8000_0001);
        assert_eq!(hdr & 0x7FFF, 1);
        // Meshlet 0's w0 high 16 bits hold the f16 radius covering sqrt(10^2+10^2+10^2) ~= 17.32m.
        let r = f16_bits_to_f32((words[3] >> 16) as u16);
        let (w2, w3) = (words[5], words[6]);
        assert_eq!(w3 >> 12, 0, "cone bits must be clear");
        let e = (w2 >> 28) as i32;
        let unit = if e >= 4 { (1u32 << (e - 4)) as f32 } else { 1.0 / (1u32 << (4 - e)) as f32 };
        let c = [((w2 & 0xFFF) as f32 - 2048.0) * unit, (((w2 >> 12) & 0xFFF) as f32 - 2048.0) * unit, ((w3 & 0xFFF) as f32 - 2048.0) * unit];
        for p in &asset.positions {
            let d = glb::sqrt_f32((p[0] - c[0]) * (p[0] - c[0]) + (p[1] - c[1]) * (p[1] - c[1]) + (p[2] - c[2]) * (p[2] - c[2]));
            assert!(d <= r, "vertex {p:?} outside sphere {c:?} r={r}");
        }
        assert!(r < 10.0, "sphere about the box centre, not the origin: r={r}");
        // triangle words carry the meshlet index
        assert_eq!(words[7] >> 21, 0);
    }
}

/// Like [`bind_shader_group_textures`], for any sampler variables: binds `tex` to each of
/// `hashes` on every shader of the group that has it, saving the previous views.
pub fn bind_shader_group_texture_hashes(sg: usize, hashes: &[u32], tex: usize, backup: &mut ShaderTextureBackup) -> usize {
    if !plausible(sg) || !plausible(tex) {
        return 0;
    }
    let sh_arr = unsafe { rd::<usize>(sg + nm::SG_SHADERS) };
    let sh_cnt = (unsafe { rd::<u16>(sg + nm::SG_COUNT) } as usize).min(MAX_GROUP_SHADERS);
    let mut n = 0;
    if plausible(sh_arr) {
        for si in 0..sh_cnt {
            let shader = unsafe { rd::<usize>(sh_arr + si * 8) };
            if !plausible(shader) {
                continue;
            }
            let data = unsafe { rd::<usize>(shader + nm::SHADER_DATA) };
            if !plausible(data) {
                continue;
            }
            for &var_hash in hashes {
                let Some(slot) = shader_var_slot(shader, var_hash, VAR_TYPE_TEXTURE) else { continue };
                if backup.push_capture(shader, slot, var_hash, data) {
                    n += 1;
                }
            }
        }
    }
    for &h in hashes {
        set_shader_texture_by_hash(sg, h, tex);
    }
    if plausible(sh_arr) {
        for si in 0..sh_cnt {
            let shader = unsafe { rd::<usize>(sh_arr + si * 8) };
            let data = if plausible(shader) { unsafe { rd::<usize>(shader + nm::SHADER_DATA) } } else { 0 };
            if !plausible(data) {
                continue;
            }
            for &h in hashes {
                if let Some(slot) = shader_var_slot(shader, h, VAR_TYPE_TEXTURE) {
                    OUR_VIEWS.add(instance_get_texture_view(data, slot));
                }
            }
        }
    }
    n
}

/// The HD drawable of each of `ped`'s outfit components (render data entries), in component
/// order; zero where a component has none. Peds showing the same set share these drawables.
pub fn ped_component_drawables(ped: &Ped<'_>) -> Vec<usize> {
    ped_component_drawables_at(ped, nm::COMP_DRW_HD)
}

/// Like [`ped_component_drawables`], for the drawable at `slot` of each component entry
/// (`COMP_DRW_HD`, `COMP_DRW_MID` or `COMP_DRW_LOW`).
pub fn ped_component_drawables_at(ped: &Ped<'_>, slot: usize) -> Vec<usize> {
    let dh = ped_draw_handler(ped);
    let Some(&rd_ptr) = render_data_ptrs(dh).first() else { return Vec::new() };
    let comp_count = (unsafe { rd::<u32>(rd_ptr + nm::RD_COMP_COUNT) } as usize).min(MAX_PED_COMPONENTS);
    let entries = unsafe { rd::<usize>(rd_ptr + nm::RD_COMP_ENTRIES) };
    if !plausible(entries) || !safe_readable(entries, comp_count.max(1) * nm::COMP_ENTRY_STRIDE) {
        return Vec::new();
    }
    (0..comp_count)
        .map(|i| {
            let d = unsafe { rd::<usize>(entries + i * nm::COMP_ENTRY_STRIDE + slot) };
            if plausible(d) { d } else { 0 }
        })
        .collect()
}

/// One-line description of a ped's draw handler (direct drawable, render data, components).
pub fn describe_ped_drawables(ped: &Ped<'_>) -> alloc::string::String {
    let dh = ped_draw_handler(ped);
    if !plausible(dh) {
        return alloc::format!("dh={dh:#x} (none)");
    }
    let direct = unsafe { rd::<usize>(dh + nm::DH_DRAWABLE) };
    let rds = render_data_ptrs(dh);
    let comps: Vec<(u32, usize)> = rds
        .iter()
        .map(|&r| (unsafe { rd::<u32>(r + nm::RD_COMP_COUNT) }, unsafe { rd::<usize>(r + nm::RD_COMP_ENTRIES) }))
        .collect();
    let dverts = if plausible(direct) { drawable_lod0_verts(direct) } else { 0 };
    let dok = plausible(direct) && looks_like_drawable(direct);
    alloc::format!("dh={dh:#x} direct={direct:#x} (drawable={dok}, lod0 verts={dverts}) render_data={rds:#x?} comps={comps:x?}")
}

/// Dumps the first 0x300 bytes of a ped's first render data as pointers, marking drawables and
/// one level of pointers to drawables (to find where NPC outfits live).
pub fn dump_ped_render_data(ped: &Ped<'_>) {
    let dh = ped_draw_handler(ped);
    let Some(&r) = render_data_ptrs(dh).first() else { return };
    let mut line = alloc::string::String::new();
    for o in (0..0x300usize).step_by(8) {
        let v = unsafe { rd::<usize>(r + o) };
        if !plausible(v) || !safe_readable(v, 0x100) {
            continue;
        }
        let mut tag = "";
        if looks_like_drawable(v) {
            tag = "DRW";
        } else {
            for k in 0..8 {
                let w = unsafe { rd::<usize>(v + k * 8) };
                if plausible(w) && safe_readable(w, 0x100) && looks_like_drawable(w) {
                    tag = "->DRW";
                    break;
                }
            }
        }
        if !tag.is_empty() {
            let _ = core::fmt::Write::write_fmt(&mut line, format_args!("+{o:#x}={v:#x}{tag}({}) ", drawable_lod0_verts(v)));
        }
    }
    let cnt = (unsafe { rd::<u32>(r + nm::RD_COMP_COUNT) } as usize).min(MAX_PED_COMPONENTS);
    let entries = unsafe { rd::<usize>(r + nm::RD_COMP_ENTRIES) };
    let _ = core::fmt::Write::write_fmt(&mut line, format_args!("| count={cnt} entries={entries:#x}: "));
    if plausible(entries) {
        for i in 0..cnt {
            let e = entries + i * nm::COMP_ENTRY_STRIDE;
            let d = unsafe { rd::<usize>(e + nm::COMP_DRW_HD) };
            let ok = plausible(d) && looks_like_drawable(d);
            let _ = core::fmt::Write::write_fmt(
                &mut line,
                format_args!("[{i}] {d:#x} ok={ok} v={} ", if ok { drawable_lod0_verts(d) } else { 0 }),
            );
        }
    }
    crate::log!("native_mesh: npc rd {r:#x}: {line}");
}

/// Per component of `ped`: (LOW, MID, HD) LOD0 vertex counts (0 when the slot is empty).
pub fn ped_component_lod_verts(ped: &Ped<'_>) -> Vec<(u32, u32, u32)> {
    let dh = ped_draw_handler(ped);
    let Some(&r) = render_data_ptrs(dh).first() else { return Vec::new() };
    let cnt = (unsafe { rd::<u32>(r + nm::RD_COMP_COUNT) } as usize).min(MAX_PED_COMPONENTS);
    let entries = unsafe { rd::<usize>(r + nm::RD_COMP_ENTRIES) };
    if !plausible(entries) || !safe_readable(entries, cnt.max(1) * nm::COMP_ENTRY_STRIDE) {
        return Vec::new();
    }
    let v = |d: usize| if plausible(d) { drawable_lod0_verts(d) } else { 0 };
    (0..cnt)
        .map(|i| {
            let e = entries + i * nm::COMP_ENTRY_STRIDE;
            unsafe { (v(rd::<usize>(e + nm::COMP_DRW_LOW)), v(rd::<usize>(e + nm::COMP_DRW_MID)), v(rd::<usize>(e + nm::COMP_DRW_HD))) }
        })
        .collect()
}

/// Texture views this generation bound into game shaders (fixed capacity, lock-free).
pub struct ViewSet([core::sync::atomic::AtomicUsize; 256]);

impl ViewSet {
    pub const fn new() -> Self {
        Self([const { core::sync::atomic::AtomicUsize::new(0) }; 256])
    }
    pub fn contains(&self, v: usize) -> bool {
        v != 0 && self.0.iter().any(|a| a.load(core::sync::atomic::Ordering::Relaxed) == v)
    }
    pub fn add(&self, v: usize) {
        if v == 0 || self.contains(v) {
            return;
        }
        for a in &self.0 {
            if a.compare_exchange(0, v, core::sync::atomic::Ordering::Relaxed, core::sync::atomic::Ordering::Relaxed).is_ok() {
                return;
            }
        }
    }
}

pub static OUR_VIEWS: ViewSet = ViewSet::new();

/// One line per shader of `sg`: its texture samplers (name hash) and the view each holds,
/// marking ours.
pub fn describe_shader_group(sg: usize) -> alloc::string::String {
    let mut out = alloc::string::String::new();
    let (Some(arr), Some(cnt)) = (rd_chk::<usize>(sg + nm::SG_SHADERS), rd_chk::<u16>(sg + nm::SG_COUNT)) else { return out };
    for si in 0..(cnt as usize).min(16) {
        let Some(sh) = rd_chk::<usize>(arr + si * 8) else { continue };
        let Some(tpl) = rd_chk::<usize>(sh + nm::SHADER_TEMPLATE) else { continue };
        let (Some(eff), Some(data)) = (rd_chk::<usize>(tpl), rd_chk::<usize>(sh + nm::SHADER_DATA)) else { continue };
        let (Some(n), Some(locals)) = (rd_chk::<u8>(eff + nm::EFFECT_LOCAL_COUNT), rd_chk::<usize>(eff + nm::EFFECT_LOCALS)) else { continue };
        let n = (n as usize).min(24);
        if !safe_readable(locals, n.max(1) * 16) || !safe_readable(data, 0x10) {
            continue;
        }
        let _ = core::fmt::Write::write_fmt(&mut out, format_args!("[sh{si} eff {eff:#x}:"));
        for li in 0..n {
            let lp = locals + li * 16;
            let (name, ty) = unsafe { (rd::<u32>(lp), rd::<u8>(lp + 12)) };
            if ty != 0 {
                continue;
            }
            let slot = unsafe { rd::<u16>(lp + 8) };
            let view = instance_get_texture_view(data, slot);
            let ours = if OUR_VIEWS.contains(view) { "*" } else { "" };
            let _ = core::fmt::Write::write_fmt(&mut out, format_args!(" {name:08x}{ours}"));
        }
        out.push_str("] ");
    }
    out
}

/// Logs the `TintPaletteTex` each shader of `sg` holds: view, and the texture's width, height and format byte where
/// the view reads as a `grcTexture` (+0x38 / +0x3A / +0x3F, `viper-layout` game.rs).
fn log_tint_palettes(sg: usize) {
    let (Some(arr), Some(cnt)) = (rd_chk::<usize>(sg + nm::SG_SHADERS), rd_chk::<u16>(sg + nm::SG_COUNT)) else { return };
    for si in 0..(cnt as usize).min(16) {
        let Some(sh) = rd_chk::<usize>(arr + si * 8) else { continue };
        let Some(data) = rd_chk::<usize>(sh + nm::SHADER_DATA) else { continue };
        let Some(slot) = shader_var_slot(sh, HASH_TINT_PALETTE, VAR_TYPE_TEXTURE) else { continue };
        let view = instance_get_texture_view(data, slot);
        let (w, h, f) = if plausible(view) && safe_readable(view + 0x38, 8) {
            unsafe { (rd::<u16>(view + 0x38), rd::<u16>(view + 0x3A), rd::<u8>(view + 0x3F)) }
        } else {
            (0, 0, 0)
        };
        crate::log!("native_mesh: tint palette sg={sg:#x} sh{si} slot={slot} view={view:#x} {w}x{h} fmt={f}");
    }
}

/// The colour sampler of ped shaders that have no `DiffuseTex`.
pub const HASH_ALT_DIFFUSE: u32 = 0x0149_D3C3;
/// `TintPaletteTex`: a prop's colour is mixed towards an entry of this palette (column = vertex colour blue, row = the
/// entity's tint) by the entry's alpha. Each stock prop carries its own palette, so a borrowed one tinted custom objects
/// pink/blue; objects bind a palette of alpha 0.
pub const HASH_TINT_PALETTE: u32 = 0x2C8D_7182;
/// Samplers an object host's drawing shader may have: diffuse, alternate diffuse, tint palette, specular, bump, and
/// three unnamed slots of the proven host 0x1b6999af2b8ce912. A shader with any other sampler (an emissive layer, as
/// on host 0xfdc969d852bca253, 2026-12-19) shows its own pictures through the custom object.
const OBJECT_HOST_SAMPLERS: [u32; 8] = [
    0xC8E8_C282, 0x0149_D3C3, 0x2C8D_7182, 0x0CD2_7763, 0xC1C0_1CC4, 0xD7C3_8241, 0xE5B0_43D3, 0xAD65_ABA5,
];

/// Reads a `T` at `addr` only if that memory is committed and readable.
fn rd_chk<T: Copy>(addr: usize) -> Option<T> {
    (plausible(addr) && safe_readable(addr, core::mem::size_of::<T>()))
        .then(|| unsafe { rd::<T>(addr) })
}

/// Address of component `comp`'s entry in each of `ped`'s render data (main and render copies).
pub fn ped_entry_addrs(ped: &Ped<'_>, comp: usize) -> Vec<usize> {
    let dh = ped_draw_handler(ped);
    render_data_ptrs(dh)
        .into_iter()
        .filter_map(|r| {
            let cnt = rd_chk::<u32>(r + nm::RD_COMP_COUNT)? as usize;
            let entries = rd_chk::<usize>(r + nm::RD_COMP_ENTRIES)?;
            let e = entries + comp * nm::COMP_ENTRY_STRIDE;
            (comp < cnt.min(MAX_PED_COMPONENTS) && safe_readable(e, nm::COMP_ENTRY_STRIDE))
                .then_some(e)
        })
        .collect()
}

/// Whether `shader` and the template/effect it points at are readable.
fn shader_readable(sh: usize) -> bool {
    let Some(tpl) = rd_chk::<usize>(sh + nm::SHADER_TEMPLATE) else { return false };
    let Some(eff) = rd_chk::<usize>(tpl) else { return false };
    safe_readable(eff, 0x100)
}

/// Index of the first shader in `sg` that has a `DiffuseTex` sampler.
pub fn sg_diffuse_shader(sg: usize) -> Option<u16> {
    let arr = rd_chk::<usize>(sg + nm::SG_SHADERS)?;
    let cnt = (rd_chk::<u16>(sg + nm::SG_COUNT)? as usize).min(MAX_GROUP_SHADERS);
    if cnt == 0 || !safe_readable(arr, cnt * 8) {
        return None;
    }
    (0..cnt)
        .find(|&i| {
            let sh = unsafe { rd::<usize>(arr + i * 8) };
            shader_readable(sh) && shader_var_slot(sh, nm::HASH_DIFFUSE_TEX, VAR_TYPE_TEXTURE).is_some()
        })
        .map(|i| i as u16)
}

/// The HD shader groups (with a `DiffuseTex` shader) of `ped`'s components other than `skip`.
pub fn ped_spare_diffuse_groups(ped: &Ped<'_>, skip: &[usize]) -> Vec<(usize, u16)> {
    let mut out: Vec<(usize, u16)> = Vec::new();
    let dh = ped_draw_handler(ped);
    let Some(&r) = render_data_ptrs(dh).first() else { return out };
    let Some(cnt) = rd_chk::<u32>(r + nm::RD_COMP_COUNT) else { return out };
    let cnt = (cnt as usize).min(MAX_PED_COMPONENTS);
    let Some(entries) = rd_chk::<usize>(r + nm::RD_COMP_ENTRIES) else { return out };
    for i in 0..cnt {
        if skip.contains(&i) {
            continue;
        }
        let Some(sg) = rd_chk::<usize>(entries + i * nm::COMP_ENTRY_STRIDE + nm::COMP_SG_HD) else { continue };
        if let Some(idx) = sg_diffuse_shader(sg) {
            if !out.iter().any(|(s, _)| *s == sg) {
                out.push((sg, idx));
            }
        }
    }
    out
}

/// As [`ped_spare_diffuse_groups`], with the vertex channel mask of each group's HD drawable.
/// Every shader group the ped's components currently draw with: each entry's HD group and its
/// drawable's own group (`drawable + 0x10`). Cheap enough to call every frame.
pub fn ped_live_shader_groups(ped: &Ped<'_>) -> Vec<usize> {
    let mut out: Vec<usize> = Vec::new();
    let dh = ped_draw_handler(ped);
    for r in render_data_ptrs(dh) {
        let Some(cnt) = rd_chk::<u32>(r + nm::RD_COMP_COUNT) else { continue };
        let Some(entries) = rd_chk::<usize>(r + nm::RD_COMP_ENTRIES) else { continue };
        let cnt = (cnt as usize).min(MAX_PED_COMPONENTS);
        // One check for the whole entry array instead of one per field (runs every frame).
        if cnt == 0 || !plausible(entries) || !safe_readable(entries, cnt * nm::COMP_ENTRY_STRIDE) {
            continue;
        }
        for i in 0..cnt {
            let e = entries + i * nm::COMP_ENTRY_STRIDE;
            let sg = unsafe { rd::<usize>(e + nm::COMP_SG_HD) };
            if sg != 0 {
                out.push(sg);
            }
            let d = unsafe { rd::<usize>(e + 0x30) };
            if d != 0 {
                if let Some(sg) = rd_chk::<usize>(d + 0x10) {
                    out.push(sg);
                }
            }
        }
    }
    out
}

pub fn ped_spare_diffuse_groups_masked(ped: &Ped<'_>, skip: &[usize]) -> Vec<(usize, u16, u64)> {
    let mut out: Vec<(usize, u16, u64)> = Vec::new();
    let dh = ped_draw_handler(ped);
    let Some(&r) = render_data_ptrs(dh).first() else { return out };
    let Some(cnt) = rd_chk::<u32>(r + nm::RD_COMP_COUNT) else { return out };
    let cnt = (cnt as usize).min(MAX_PED_COMPONENTS);
    let Some(entries) = rd_chk::<usize>(r + nm::RD_COMP_ENTRIES) else { return out };
    for i in 0..cnt {
        if skip.contains(&i) {
            continue;
        }
        let e = entries + i * nm::COMP_ENTRY_STRIDE;
        let (Some(sg), Some(d)) = (rd_chk::<usize>(e + nm::COMP_SG_HD), rd_chk::<usize>(e + 0x30)) else { continue };
        if let Some(idx) = sg_diffuse_shader(sg) {
            let mask = drawable_attr_mask(d);
            if mask != 0 && !out.iter().any(|(s, _, _)| *s == sg) {
                out.push((sg, idx, mask));
            }
        }
        let _ = i;
    }
    out
}

/// Shader index used by the first LOD0 geometry of `drw`.
pub fn drawable_first_shader_index(drw: usize) -> Option<u16> {
    let lod0 = rd_chk::<usize>(drw + nm::DRAWABLE_LODS)?;
    let models = rd_chk::<usize>(lod0 + nm::LOD_MODELS)?;
    let m = rd_chk::<usize>(models)?;
    let arr = rd_chk::<usize>(m + nm::MODEL_SHADER_IDX)?;
    rd_chk::<u16>(arr)
}

/// The effect (`grcEffect*`) of shader `idx` in group `sg` (0 if unreadable).
pub fn sg_shader_effect(sg: usize, idx: u16) -> usize {
    let Some(arr) = rd_chk::<usize>(sg + nm::SG_SHADERS) else { return 0 };
    let Some(sh) = rd_chk::<usize>(arr + idx as usize * 8) else { return 0 };
    let Some(tpl) = rd_chk::<usize>(sh + nm::SHADER_TEMPLATE) else { return 0 };
    rd_chk::<usize>(tpl).unwrap_or(0)
}

/// Points every LOD0 geometry of `drw` at shader `idx`; returns (shader index array entry, old).
pub fn set_all_geometry_shaders(drw: usize, idx: u16) -> Vec<(usize, u16)> {
    let mut out = Vec::new();
    let Some(lod0) = rd_chk::<usize>(drw + nm::DRAWABLE_LODS) else { return out };
    let Some(models) = rd_chk::<usize>(lod0 + nm::LOD_MODELS) else { return out };
    let Some(mcnt) = rd_chk::<u16>(lod0 + nm::LOD_COUNT) else { return out };
    for mi in 0..(mcnt as usize).min(8) {
        let Some(m) = rd_chk::<usize>(models + mi * 8) else { continue };
        let Some(arr) = rd_chk::<usize>(m + nm::MODEL_SHADER_IDX) else { continue };
        let Some(gc) = rd_chk::<u16>(m + nm::MODEL_GEOM_COUNT) else { continue };
        let gc = (gc as usize).min(32);
        if gc == 0 || !safe_readable(arr, gc * 2) {
            continue;
        }
        for gi in 0..gc {
            let a = arr + gi * 2;
            let old = unsafe { rd::<u16>(a) };
            out.push((a, old));
            unsafe { wr::<u16>(a, idx) };
        }
    }
    out
}

// --- Native RAGE9 Static / Rigid Object Mesh Swapper --------------------------------------------

/// RAGE9 quantized position lane-to-axis mapping indexed by header word 27 (`0x6C`).
/// Verified against GTA VI RAGE9 mesh shaders and `openrage` `geometry_encode.rs`:
/// - `axis = 0`: lanes `(A, B, C)` decode to model axes `(Z, Y, X)` (`[2, 1, 0]`)
/// - `axis = 1`: lanes `(A, B, C)` decode to model axes `(Z, X, Y)` (`[2, 0, 1]`)
/// - `axis = 2`: lanes `(A, B, C)` decode to model axes `(X, Y, Z)` (`[0, 1, 2]`)
const OBJECT_LANE_AXES: [[usize; 3]; 3] = [[2, 1, 0], [2, 0, 1], [0, 1, 2]];
const OBJECT_LANE_MAX_Q: [f32; 3] = [16_777_215.0, 16_777_215.0, 65_535.0];

/// RAGE9 `rmcDrawable` AABB offsets (verified in `openrage/gta6/headerless/drawable.rs`).
const DRAWABLE_BOX_MIN: usize = 0x30;
const DRAWABLE_BOX_MAX: usize = 0x40;
/// `rmcDrawable` bounding sphere (centre xyz, radius) and a model's geometry-box array pointer
/// (`openrage` `write_geometry.rs` `rebox`, `drawable.rs`: boxes at model + 0x18, 32 bytes each, the union first when
/// the model has two or more geometries).
const DRAWABLE_SPHERE: usize = 0x20;
const MODEL_GEOM_BOXES: usize = 0x18;

/// Builds a RAGE9 SoA vertex buffer for a rigid/static object directly from GTA Z-up model-space
/// positions `positions_gta` (`+X` right, `+Y` forward, `+Z` up) and normals `normals_gta`.
///
/// Unlike [`build_native_vb`], this never reads ped-specific global diagnostic toggles
/// (`NATIVE_SWIZ`, `NATIVE_HOST_LAYOUT`, etc.), supports both 8-byte quantized positions (`fmt 16`)
/// and 12-byte float3 positions (`fmt 6`), and encodes normals/tangents/UVs/colors for every
/// measured GTA VI prop vertex format.
pub fn build_object_soa_vb(
    tpl: &SoaTemplate,
    positions_gta: &[[f32; 3]],
    normals_gta: &[[f32; 3]],
    uvs: &[[f32; 2]],
    colors: &[[u8; 4]],
) -> Option<BuiltSoaVb> {
    build_object_soa_vb_tangents(tpl, positions_gta, normals_gta, uvs, colors, &[])
}

fn build_object_soa_vb_tangents(
    tpl: &SoaTemplate,
    positions_gta: &[[f32; 3]],
    normals_gta: &[[f32; 3]],
    uvs: &[[f32; 2]],
    colors: &[[u8; 4]],
    tangents: &[[f32; 4]],
) -> Option<BuiltSoaVb> {
    let n = positions_gta.len();
    if n == 0 || n > u16::MAX as usize {
        return None;
    }
    if (tpl.attr_mask & 1) == 0 {
        return None;
    }
    let pos_stride = tpl.strides[0] as usize;
    let pos_fmt = tpl.formats[0];
    if !((pos_stride == 8) || (pos_fmt == 6 && pos_stride == 12)) {
        return None;
    }

    let mut lo = [f32::MAX; 3];
    let mut hi = [f32::MIN; 3];
    for p in positions_gta {
        for a in 0..3 {
            let v = if p[a].is_finite() { p[a] } else { 0.0 };
            lo[a] = lo[a].min(v);
            hi[a] = hi[a].max(v);
        }
    }
    let extent = [
        (hi[0] - lo[0]).max(1e-6),
        (hi[1] - lo[1]).max(1e-6),
        (hi[2] - lo[2]).max(1e-6),
    ];
    // Put the narrowest axis on the 16-bit lane C, matching RAGE9's own `Quantisation::of_box`.
    let mut axis = 0usize;
    if extent[1] < extent[axis] {
        axis = 1;
    }
    if extent[2] < extent[axis] {
        axis = 2;
    }
    let axes = OBJECT_LANE_AXES[axis];
    let origin = [lo[axes[0]], lo[axes[1]], lo[axes[2]]];
    let step = [
        (extent[axes[0]] / OBJECT_LANE_MAX_Q[0]).max(1e-12),
        (extent[axes[1]] / OBJECT_LANE_MAX_Q[1]).max(1e-12),
        (extent[axes[2]] / OBJECT_LANE_MAX_Q[2]).max(1e-12),
    ];

    let raw_uv_scale = f32::from_bits(tpl.header_u32[31]);
    let host_uv_scale = if raw_uv_scale.is_finite() && raw_uv_scale > 1e-4 && raw_uv_scale <= 1024.0 {
        raw_uv_scale
    } else { 4.0 };
    let uv_scale = uvs.iter().flatten().filter(|x| x.is_finite()).fold(host_uv_scale, |max, x| max.max(x.abs()));

    let stride_sum: usize = (0..52)
        .filter(|&ch| (tpl.attr_mask & (1u64 << ch)) != 0)
        .map(|ch| tpl.strides[ch] as usize)
        .sum();
    let mut bytes = Vec::with_capacity(128 + stride_sum * n + 52 * 16);
    bytes.resize(128, 0u8);
    let mut channel_offsets = [0u32; 52];

    for ch in 0..52usize {
        if (tpl.attr_mask & (1u64 << ch)) == 0 {
            continue;
        }
        let stride = tpl.strides[ch] as usize;
        if stride == 0 {
            continue;
        }
        let aligned = (bytes.len() + 15) & !15;
        bytes.resize(aligned, 0u8);
        channel_offsets[ch] = aligned as u32;
        let fmt = tpl.formats[ch];
        let start = bytes.len();
        match (ch, fmt, stride) {
            (0, 6, 12) => {
                for p in positions_gta {
                    for &c in p {
                        let v = if c.is_finite() { c } else { 0.0 };
                        bytes.extend_from_slice(&v.to_le_bytes());
                    }
                }
            }
            (0, _, 8) => {
                for p in positions_gta {
                    let q = |l: usize| -> u32 {
                        let c = p[axes[l]];
                        let v = if c.is_finite() { c } else { origin[l] };
                        (((v - origin[l]) / step[l]) + 0.5).clamp(0.0, OBJECT_LANE_MAX_Q[l]) as u32
                    };
                    let (a, b, c) = (q(0), q(1), q(2));
                    put_u32(&mut bytes, (a << 8) | (b & 0xFF));
                    put_u32(&mut bytes, ((b >> 8) & 0xFFFF) | (c << 16));
                }
            }
            (4, 6, 12) => {
                for i in 0..n {
                    let nn = normals_gta.get(i).copied().unwrap_or([0.0, 0.0, 1.0]);
                    for &c in &nn {
                        let v = if c.is_finite() { c } else { 0.0 };
                        bytes.extend_from_slice(&v.to_le_bytes());
                    }
                }
            }
            (4, 24, 4) => {
                for i in 0..n {
                    let nn = normals_gta.get(i).copied().unwrap_or([0.0, 0.0, 1.0]);
                    put_u32(&mut bytes, pack_norm_10_10_10_2(nn));
                }
            }
            (4, 41, 4) => {
                for i in 0..n {
                    let nn = normals_gta.get(i).copied().unwrap_or([0.0, 0.0, 1.0]);
                    let t = tangents.get(i).filter(|t| t[3] != 0.0);
                    put_u32(&mut bytes, pack_normal_frame(nn, t.map(|t| [t[0], t[1], t[2]]), t.map_or(1.0, |t| t[3])));
                }
            }
            (8 | 9 | 10 | 11, 24, 4) => {
                for i in 0..n {
                    let nn = normals_gta.get(i).copied().unwrap_or([0.0, 0.0, 1.0]);
                    if let Some(t) = tangents.get(i).filter(|t| t[3] != 0.0) {
                        put_u32(&mut bytes, pack_norm_10_10_10_2([t[0], t[1], t[2]]));
                        continue;
                    }
                    let up = if nn[2].abs() < 0.9 { [0.0, 0.0, 1.0] } else { [1.0, 0.0, 0.0] };
                    let tx = up[1] * nn[2] - up[2] * nn[1];
                    let ty = up[2] * nn[0] - up[0] * nn[2];
                    let tz = up[0] * nn[1] - up[1] * nn[0];
                    let tl = glb::sqrt_f32(tx * tx + ty * ty + tz * tz).max(1e-6);
                    put_u32(&mut bytes, pack_norm_10_10_10_2([tx / tl, ty / tl, tz / tl]));
                }
            }
            (8 | 9 | 10 | 11, 41, 4) => {
                for i in 0..n {
                    let nn = normals_gta.get(i).copied().unwrap_or([0.0, 0.0, 1.0]);
                    let t = tangents.get(i).filter(|t| t[3] != 0.0);
                    put_u32(&mut bytes, pack_normal_frame(nn, t.map(|t| [t[0], t[1], t[2]]), t.map_or(1.0, |t| t[3])));
                }
            }
            (28..=32, 38, 4) => {
                for i in 0..n {
                    let uv = uvs.get(i).copied().unwrap_or([0.0, 0.0]);
                    for c in uv {
                        let v = (if c.is_finite() { c } else { 0.0 } / uv_scale).clamp(-1.0, 1.0);
                        bytes.extend_from_slice(&((v * 32767.0) as i16).to_le_bytes());
                    }
                }
            }
            (28..=32, 16, 8) => {
                for i in 0..n {
                    let uv = uvs.get(i).copied().unwrap_or([0.0, 0.0]);
                    for c in uv {
                        let v = if c.is_finite() { c } else { 0.0 };
                        bytes.extend_from_slice(&v.to_le_bytes());
                    }
                }
            }
            (28..=32, _, 8) => {
                for i in 0..n {
                    let uv = uvs.get(i).copied().unwrap_or([0.0, 0.0]);
                    for _ in 0..2 {
                        for c in uv {
                            let v = (if c.is_finite() { c } else { 0.0 } / uv_scale).clamp(-1.0, 1.0);
                            bytes.extend_from_slice(&((v * 32767.0) as i16).to_le_bytes());
                        }
                    }
                }
            }
            (16, 28, 4) => {
                for _ in 0..n {
                    bytes.extend_from_slice(&[255, 0, 0, 0]);
                }
            }
            (24, 28, 4) => {
                for i in 0..n {
                    bytes.extend_from_slice(&colors.get(i).copied().unwrap_or([255, 255, 255, 255]));
                }
            }
            (25, 28, 4) => {
                for _ in 0..n {
                    bytes.extend_from_slice(&[255, 255, 255, 0]);
                }
            }
            (26, 28, 4) => bytes.resize(start + 4 * n, 0u8),
            _ => bytes.resize(start + stride * n, 0u8),
        }
        debug_assert_eq!(bytes.len(), start + stride * n);
    }

    let final_len = (bytes.len() + 3) & !3;
    bytes.resize(final_len, 0u8);

    // Rewrite channel table slots 0..23 to the new channel offsets.
    for slot in 0..23usize {
        let word = tpl.header_u32[slot];
        let mut patched = word;
        if word != 0 {
            let old_off = (word >> 8) * 2;
            let low_byte = word & 0xFF;
            for ch in 0..52usize {
                if (tpl.attr_mask & (1u64 << ch)) != 0 && tpl.old_offsets[ch] == old_off {
                    patched = ((channel_offsets[ch] >> 1) << 8) | low_byte;
                    break;
                }
            }
        }
        bytes[slot * 4..slot * 4 + 4].copy_from_slice(&patched.to_le_bytes());
    }
    bytes[23 * 4..24 * 4].copy_from_slice(&tpl.header_u32[23].to_le_bytes());
    for l in 0..3 {
        bytes[(24 + l) * 4..(25 + l) * 4].copy_from_slice(&origin[l].to_le_bytes());
        bytes[(28 + l) * 4..(29 + l) * 4].copy_from_slice(&step[l].to_le_bytes());
    }
    bytes[27 * 4..28 * 4].copy_from_slice(&(axis as u32).to_le_bytes());
    bytes[31 * 4..32 * 4].copy_from_slice(&uv_scale.to_le_bytes());

    Some(BuiltSoaVb { bytes, vert_count: n as u32, channel_offsets })
}

/// Calculates the tangent frame from the same mesh and UVs sent to the native draw.
fn object_tangents(positions: &[[f32; 3]], normals: &[[f32; 3]], uvs: &[[f32; 2]], indices: &[u32]) -> Vec<[f32; 4]> {
    use viper_rt::math::Vec3;
    let n = positions.len();
    let mut ts = alloc::vec![Vec3::ZERO; n];
    let mut bs = alloc::vec![Vec3::ZERO; n];
    let v3 = |x: [f32; 3]| Vec3::new(x[0], x[1], x[2]);
    if uvs.len() != n || normals.len() != n { return Vec::new(); }
    for tri in indices.chunks_exact(3) {
        let (a, b, c) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
        if a >= n || b >= n || c >= n { continue; }
        let edge1 = v3(positions[b]) - v3(positions[a]);
        let edge2 = v3(positions[c]) - v3(positions[a]);
        let (du1, dv1) = (uvs[b][0] - uvs[a][0], uvs[b][1] - uvs[a][1]);
        let (du2, dv2) = (uvs[c][0] - uvs[a][0], uvs[c][1] - uvs[a][1]);
        let det = du1 * dv2 - du2 * dv1;
        if !det.is_finite() || det.abs() < 1e-12 { continue; }
        let t = (edge1 * dv2 - edge2 * dv1) * (1.0 / det);
        let bvec = (edge2 * du1 - edge1 * du2) * (1.0 / det);
        for i in [a, b, c] { ts[i] = ts[i] + t; bs[i] = bs[i] + bvec; }
    }
    (0..n).map(|i| {
        let normal = v3(normals[i]);
        let tangent = ts[i] - normal * normal.dot(ts[i]);
        let length = tangent.length();
        if !length.is_finite() || length < 1e-8 { return [0.0; 4]; }
        let t = tangent * (1.0 / length);
        let b = Vec3::new(normal.y * t.z - normal.z * t.y, normal.z * t.x - normal.x * t.z, normal.x * t.y - normal.y * t.x);
        [t.x, t.y, t.z, if b.dot(bs[i]) < 0.0 { -1.0 } else { 1.0 }]
    }).collect()
}

/// Checks the actual packed reference count before a large custom draw is sent to the game.
pub fn object_meshlet_offsets_fit(positions: &[[f32; 3]], indices: &[u32]) -> bool {
    if positions.len() > u16::MAX as usize || indices.len() / 3 > u16::MAX as usize { return false; }
    if indices.len() <= u16::MAX as usize { return true; }
    let mut sorted = indices.to_vec();
    sort_triangles_spatially(positions, &mut sorted);
    let meshlets = glb::build_meshlets(positions, &sorted);
    meshlets.iter().map(|m| m.vertex_indices.len()).sum::<usize>() <= u16::MAX as usize
}

/// Builds a RAGE9 meshlet buffer for a static/rigid object whose origin-centered meshlet bounding
/// spheres always enclose every vertex (even for large multi-metre props).
/// A meshlet's bound words about `points` (`openrage` `geometry_encode::meshlet_bounds`): the f16 radius in the high
/// half of word 0, the centre of their box on the 1/16 m grid coarsened by the exponent until each 12-bit field fits
/// (word 2: x | y << 12 | e << 28; word 3: z). Word 3's upper bits are the facing cone; 0 culls from no direction (a
/// fixed stock cone there hid whole patches of custom objects from some angles, 2026-12-19).
fn object_meshlet_bounds(points: &[[f32; 3]]) -> Option<(u32, u32, u32)> {
    if points.is_empty() {
        return None;
    }
    let (mut lo, mut hi) = ([f64::MAX; 3], [f64::MIN; 3]);
    for p in points {
        for a in 0..3 {
            if !p[a].is_finite() {
                return None;
            }
            lo[a] = lo[a].min(p[a] as f64);
            hi[a] = hi[a].max(p[a] as f64);
        }
    }
    let centre: [f64; 3] = core::array::from_fn(|a| (lo[a] + hi[a]) / 2.0);
    let pow2 = |k: i32| -> f64 { if k >= 0 { (1u64 << k) as f64 } else { 1.0 / (1u64 << -k) as f64 } };
    let floor = |v: f64| -> f64 {
        let t = v as i64 as f64;
        if t > v { t - 1.0 } else { t }
    };
    let (e, fields) = (0..16).find_map(|e: i32| {
        let f = centre.map(|c| 2048.0 + floor(c * pow2(4 - e)));
        f.iter().all(|v| (0.0..=4095.0).contains(v)).then_some((e, f))
    })?;
    let stored = fields.map(|f| (f - 2048.0) * pow2(e - 4));
    let mut r2 = 0.0f64;
    for p in points {
        let d: [f64; 3] = core::array::from_fn(|a| p[a] as f64 - stored[a]);
        r2 = r2.max(d[0] * d[0] + d[1] * d[1] + d[2] * d[2]);
    }
    let radius = glb::sqrt_f32(r2 as f32) * 1.001 + 0.01;
    let mut half = f32_to_f16(radius);
    while f16_bits_to_f32(half) < radius && half < 0x7BFF {
        half += 1;
    }
    if half >= 0x7BFF {
        return None;
    }
    let [x, y, z] = fields.map(|f| f as u32);
    Some(((half as u32) << 16, x | (y << 12) | ((e as u32) << 28), z))
}

/// The value of the finite positive f16 bits `h`.
fn f16_bits_to_f32(h: u16) -> f32 {
    let exp = ((h >> 10) & 0x1F) as i32;
    let man = (h & 0x3FF) as f32 / 1024.0;
    if exp == 0 {
        man / 16384.0
    } else if exp >= 15 {
        (1.0 + man) * (1u32 << (exp - 15)) as f32
    } else {
        (1.0 + man) / (1u32 << (15 - exp)) as f32
    }
}

pub fn build_object_meshlet_buf(pack: &NativeMeshPack, positions: &[[f32; 3]]) -> Option<(Vec<u32>, u64)> {
    let mcnt = pack.meshlets.len();
    if mcnt == 0 || mcnt > 0x7FFF || pack.vertices.len() > u16::MAX as usize {
        return None;
    }

    let mut total_prims: u32 = 0;
    let mut total_verts: u32 = 0;
    for m in &pack.meshlets {
        let vc = m.vertex_indices.len();
        let pc = m.local_triangles.len();
        if vc == 0 || vc > 128 || pc == 0 || pc > 128 {
            return None;
        }
        total_prims = total_prims.checked_add(pc as u32)?;
        total_verts = total_verts.checked_add(vc as u32)?;
    }

    if total_prims > u16::MAX as u32 || total_verts > u16::MAX as u32 {
        return None;
    }

    let vert_dwords = (total_verts as usize + 1) / 2;
    let mut out = Vec::with_capacity(3 + mcnt * 4 + total_prims as usize + vert_dwords);

    out.push(0x8000_0000u32 | (mcnt as u32));
    out.push(total_prims);
    out.push(total_verts);

    let mut prim_off: u32 = 0;
    let mut vert_off: u32 = 0;
    for m in &pack.meshlets {
        let vc = m.vertex_indices.len() as u32;
        let pc = m.local_triangles.len() as u32;
        let mut max_r2 = 0.0f32;
        for &vi in &m.vertex_indices {
            if let Some(p) = positions.get(vi as usize) {
                let d2 = p[0] * p[0] + p[1] * p[1] + p[2] * p[2];
                if d2.is_finite() && d2 > max_r2 {
                    max_r2 = d2;
                }
            }
        }
        let pts: Vec<[f32; 3]> = m.vertex_indices.iter().filter_map(|&vi| positions.get(vi as usize).copied()).collect();
        let (r_word, w2, w3) = object_meshlet_bounds(&pts).unwrap_or_else(|| {
            // centre at the origin, radius over every vertex
            let radius = (glb::sqrt_f32(max_r2) + 0.5).max(m.bounding_sphere[3]).max(2.0).min(65_000.0);
            ((f32_to_f16(radius) as u32) << 16, 2048 | (2048 << 12), 2048)
        });
        let w0 = ((vc - 1) & 0x7F) | (((pc - 1) & 0x7F) << 7) | r_word;
        let w1 = (prim_off << 16) | (vert_off & 0xFFFF);
        out.push(w0);
        out.push(w1);
        out.push(w2);
        out.push(w3);
        prim_off += pc;
        vert_off += vc;
    }

    for (index, m) in pack.meshlets.iter().enumerate() {
        // each triangle word carries its meshlet's index (bits 21..31), as stock data and openrage write it
        let tag = ((index & 0x7FF) as u32) << 21;
        for tri in &m.local_triangles {
            let packed = (tri[0] as u32 & 0x7F)
                | ((tri[1] as u32 & 0x7F) << 7)
                | ((tri[2] as u32 & 0x7F) << 14)
                | tag;
            out.push(packed);
        }
    }

    let mut pending_lo: Option<u16> = None;
    for m in &pack.meshlets {
        for &vi in &m.vertex_indices {
            let v16 = vi as u16;
            if let Some(lo) = pending_lo.take() {
                out.push((lo as u32) | ((v16 as u32) << 16));
            } else {
                pending_lo = Some(v16);
            }
        }
    }
    if let Some(lo) = pending_lo {
        out.push(lo as u32);
    }

    let md_header: u64 = ((mcnt as u64) & 0x7FFF)
        | (((total_prims as u64) & 0x7F_FFFF) << 16)
        | (((total_verts as u64) & 0x7F_FFFF) << 40);

    Some((out, md_header))
}

/// A live world prop model suitable as a native mesh-swap host for a custom GLB object.
#[derive(Clone, Debug)]
pub struct ObjectHostCandidate {
    pub model_hash: u64,
    pub sample_ent: usize,
    pub drawable: usize,
    pub shader_group: usize,
    pub diffuse_shader_idx: Option<u16>,
    pub has_diffuse_tex: bool,
    pub instance_count: usize,
    pub min_dist: f32,
    pub model_count: usize,
    pub geom_count: u16,
    pub matrix_count: u16,
    pub attr_mask: u64,
    pub score: i32,
}

/// Finds the first shader in `sg` with either `DiffuseTex` or `HASH_ALT_DIFFUSE`.
fn sg_any_diffuse_shader(sg: usize) -> Option<(u16, bool)> {
    if let Some(idx) = sg_diffuse_shader(sg) {
        return Some((idx, true));
    }
    let arr = rd_chk::<usize>(sg + nm::SG_SHADERS)?;
    let cnt = (rd_chk::<u16>(sg + nm::SG_COUNT)? as usize).min(MAX_GROUP_SHADERS);
    if cnt == 0 || !safe_readable(arr, cnt * 8) {
        return None;
    }
    (0..cnt)
        .find(|&i| {
            let sh = unsafe { rd::<usize>(arr + i * 8) };
            shader_readable(sh) && shader_var_slot(sh, HASH_ALT_DIFFUSE, VAR_TYPE_TEXTURE).is_some()
        })
        .map(|i| (i as u16, false))
}

/// The result of a bounded host search step. Candidate discovery is deliberately polled on
/// separate game ticks: querying every drawable's virtual memory in a single tick can trigger
/// the title's watchdog before any custom geometry has even been installed.
pub enum ObjectHostPoll {
    Pending,
    Candidate(ObjectHostCandidate),
    Exhausted,
}

#[derive(Clone)]
struct HostGroup {
    model_hash: u64,
    instance_count: usize,
    min_dist: f32,
    sample_ent: usize,
    slot: u32,
}

/// One search over the live prop pool. Each vetted candidate is yielded once, so a multipart
/// custom object does not repeat the full scan for each of its draws.
pub struct ObjectHostSearch {
    player_pos: viper_rt::math::Vec3,
    live: Vec<usize>,
    scanned: usize,
    groups: alloc::collections::BTreeMap<u64, HostGroup>,
    ranked: Vec<HostGroup>,
    next: usize,
    grouped: bool,
    /// Hosts that pass every check but carry a non-empty `TintPaletteTex`: their palette tints the custom object
    /// (pink/purple shuttle, 2026-12-19) or shows its picture (a screen prop drew a billboard image over the
    /// shuttle's ground). Used only when no clean host turns up, so loading never stalls on them.
    tinted: Vec<HostGroup>,
    /// Hosts whose palette is a screen picture: a last resort for any piece.
    screen: Vec<HostGroup>,
    /// Clean hosts passed over while a flat-colour piece looked for a tinted one; handed to pictured pieces first.
    clean: Vec<HostGroup>,
    /// Models inspected since the last candidate was handed out.
    since_hit: usize,
}

impl ObjectHostSearch {
    pub fn new(player_pos: viper_rt::math::Vec3) -> Self {
        Self {
            player_pos,
            live: engine::Pool::Objects.live(),
            scanned: 0,
            groups: alloc::collections::BTreeMap::new(),
            ranked: Vec::new(),
            next: 0,
            grouped: false,
            tinted: Vec::new(),
            screen: Vec::new(),
            clean: Vec::new(),
            since_hit: 0,
        }
    }

    pub fn position(&self) -> viper_rt::math::Vec3 { self.player_pos }

    /// `flat`: the piece's picture is a small flat-colour atlas, which a tiny palette leaves looking right; it takes a
    /// tinted host first so clean hosts stay free for pictured pieces and objects (2026-12-19: the shuttle used all
    /// three clean hosts near the player, and Gary then came out neon on a tinted one).
    pub fn poll(&mut self, exclude_models: &[u64], flat: bool) -> ObjectHostPoll {
        use viper_rt::engine::Pool;
        if !self.grouped {
            let began = viper_rt::sys::now_ms();
            let end = (self.scanned + 2048).min(self.live.len());
            while self.scanned < end {
                if self.scanned % 32 == 0 && viper_rt::sys::now_ms().saturating_sub(began) >= 8 { break; }
                let ent = self.live[self.scanned];
                self.scanned += 1;
                let Some(slot) = Pool::Objects.slot_of(ent) else { continue };
                // The pool validated the entity itself. Defer potentially expensive OS memory
                // queries until after grouping, when only one representative is inspected.
                let hash = unsafe { engine::model_of(ent) };
                if hash == 0 || exclude_models.contains(&hash) { continue; }
                let dh = unsafe { rd::<usize>(ent + g::ENTITY_DRAWABLE) };
                if !plausible(dh) { continue; }
                let dist = unsafe { engine::position(ent) }.distance(self.player_pos);
                if !dist.is_finite() { continue; }
                let entry = self.groups.entry(hash).or_insert(HostGroup {
                    model_hash: hash, instance_count: 0, min_dist: dist, sample_ent: ent, slot,
                });
                entry.instance_count += 1;
                entry.min_dist = entry.min_dist.min(dist);
            }
            if self.scanned < self.live.len() { return ObjectHostPoll::Pending; }
            self.live.clear();
            self.ranked = core::mem::take(&mut self.groups).into_values().collect();
            self.ranked.sort_by_key(|h| host_group_score(h.instance_count, h.min_dist));
            self.grouped = true;
            crate::log!("native_mesh: grouped {} prop models for incremental host search", self.ranked.len());
            return ObjectHostPoll::Pending;
        }
        // Try a handful of fast rejections in the same tick, but yield after the first
        // successful drawable or when the OS memory queries consume the small time budget.
        // Stashed hosts of the preferred kind first (found while an earlier piece looked for the other kind).
        if let Some(c) = self.take(if flat { HostPalette::Small } else { HostPalette::Clean }, exclude_models, None) {
            return ObjectHostPoll::Candidate(c);
        }
        let began = viper_rt::sys::now_ms();
        for _ in 0..32 {
            let Some(group) = self.ranked.get(self.next) else { return self.fallback(exclude_models, flat) };
            self.next += 1;
            self.since_hit += 1;
            if self.next % 32 == 0 {
                crate::log!("native_mesh: inspected {} / {} candidate prop models", self.next, self.ranked.len());
            }
            if !exclude_models.contains(&group.model_hash) {
                match inspect_object_host(group) {
                    Some((candidate, HostPalette::Clean)) if !flat => {
                        self.since_hit = 0;
                        return ObjectHostPoll::Candidate(candidate);
                    }
                    Some((candidate, HostPalette::Small)) if flat => {
                        self.since_hit = 0;
                        crate::log!("native_mesh: flat-colour piece takes tinted host {:#x}, keeping clean hosts free", candidate.model_hash);
                        return ObjectHostPoll::Candidate(candidate);
                    }
                    Some((_, HostPalette::Clean)) => self.clean.push(group.clone()),
                    Some((_, HostPalette::Small)) => self.tinted.push(group.clone()),
                    Some((_, HostPalette::Screen)) => self.screen.push(group.clone()),
                    None => {}
                }
            }
            if viper_rt::sys::now_ms().saturating_sub(began) >= 25 { break; }
        }
        // a long run without the preferred kind: take the next best rather than run into the loading deadline
        if self.since_hit >= 96 {
            if let ObjectHostPoll::Candidate(c) = self.fallback(exclude_models, flat) {
                return ObjectHostPoll::Candidate(c);
            }
        }
        ObjectHostPoll::Pending
    }

    /// The best remaining stashed host of `kind`, re-checked now; `why` is logged when given.
    fn take(&mut self, kind: HostPalette, exclude_models: &[u64], why: Option<&str>) -> Option<ObjectHostCandidate> {
        let list = match kind { HostPalette::Clean => &mut self.clean, HostPalette::Small => &mut self.tinted, HostPalette::Screen => &mut self.screen };
        while !list.is_empty() {
            let group = list.remove(0);
            if exclude_models.contains(&group.model_hash) { continue; }
            if let Some((candidate, _)) = inspect_object_host(&group) {
                self.since_hit = 0;
                if let Some(why) = why {
                    crate::log!("native_mesh: {why}; using {kind:?}-palette host {:#x}", candidate.model_hash);
                }
                return Some(candidate);
            }
        }
        None
    }

    /// Next best host when the preferred kind ran out: a pictured piece takes a tiny palette, a flat piece a clean
    /// host; a screen-picture palette only when nothing else is left.
    fn fallback(&mut self, exclude_models: &[u64], flat: bool) -> ObjectHostPoll {
        let order = if flat {
            [HostPalette::Small, HostPalette::Clean, HostPalette::Screen]
        } else {
            [HostPalette::Clean, HostPalette::Small, HostPalette::Screen]
        };
        for kind in order {
            if let Some(c) = self.take(kind, exclude_models, Some("no host of the preferred kind found")) {
                return ObjectHostPoll::Candidate(c);
            }
        }
        ObjectHostPoll::Exhausted
    }
}

fn host_group_score(instance_count: usize, min_dist: f32) -> i32 {
    (instance_count.min(100) as i32) * 45 - min_dist.min(200.0) as i32
}

/// Read-only region reuse for a single live candidate inspection. The cache is discarded
/// before returning to the game and never carried across ticks or used to authorize writes.
#[derive(Default)]
struct HostReadScope {
    regions: Vec<viper_rt::sys::Region>,
}

impl HostReadScope {
    fn readable(&mut self, addr: usize, len: usize) -> bool {
        if addr < 0x10000 || len == 0 { return false; }
        let Some(end) = addr.checked_add(len) else { return false; };
        if end >= 0x0000_7fff_ffff_0000 { return false; }
        if self.regions.iter().any(|r| r.base <= addr && r.base.saturating_add(r.size) >= end) { return true; }
        let Some(region) = viper_rt::sys::query(addr) else { return false; };
        if !region.readable() || region.base > addr { return false; }
        if region.base.saturating_add(region.size) < end { return safe_readable(addr, len); }
        self.regions.push(region);
        true
    }
    fn read<T: Copy>(&mut self, addr: usize) -> Option<T> {
        self.readable(addr, core::mem::size_of::<T>()).then(|| unsafe { rd::<T>(addr) })
    }
    fn ptr(&mut self, addr: usize) -> Option<usize> {
        self.read::<usize>(addr).filter(|&p| plausible(p))
    }
}

/// What a host's drawing shader holds in `TintPaletteTex`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HostPalette {
    /// The empty view (0x0), as on the proven host 0x1b6999af2b8ce912: objects draw as made.
    Clean,
    /// A tiny palette (1x1): pictured objects came out dark and neon (Gary on 0x7497ebeeb443cc07, 2026-12-19), but
    /// flat-colour pieces (the shuttle's 16-32 px atlases) looked right.
    Small,
    /// A screen picture as palette (13771x25573): it showed through the shuttle's ground as a billboard wall.
    Screen,
}

/// -> (candidate, what its drawing shader holds in `TintPaletteTex`)
fn inspect_object_host(group: &HostGroup) -> Option<(ObjectHostCandidate, HostPalette)> {
    use viper_rt::engine::Pool;
    use viper_rt::layout::game::archetype::{TYPE_PED, TYPE_VEHICLE};
    let sample_ent = group.sample_ent;
    if Pool::Objects.slot_of(sample_ent) != Some(group.slot) || unsafe { engine::model_of(sample_ent) } != group.model_hash { return None; }
    if unsafe { engine::is_pickup(sample_ent) } { return None; }
    let info = engine::lookup_model(group.model_hash)?;
    if info.kind == TYPE_PED || info.kind == TYPE_VEHICLE { return None; }
    let mut scope = HostReadScope::default();
    let dh = scope.ptr(sample_ent + g::ENTITY_DRAWABLE)?;
    let drw = scope.ptr(dh + nm::DH_DRAWABLE)?;
    let sg = scope.ptr(drw + nm::DRAWABLE_SHADER_GROUP)?;
    let shader_count = scope.read::<u16>(sg + nm::SG_COUNT)? as usize;
    let bucket = scope.read::<u32>(drw + nm::DRAWABLE_BUCKET_MASKS)?;
    if bucket == 0 || shader_count == 0 || shader_count > 8 { return None; }
    let lod = scope.ptr(drw + nm::DRAWABLE_LODS)?;
    let model_count = scope.read::<u16>(lod + nm::LOD_COUNT)? as usize;
    if model_count == 0 || model_count > 8 { return None; }
    let models = scope.ptr(lod + nm::LOD_MODELS)?;
    let model = scope.ptr(models)?;
    let geom_count = scope.read::<u16>(model + nm::MODEL_GEOM_COUNT)?;
    let matrix_count = scope.read::<u16>(model + nm::MODEL_MATRIX_COUNT)?;
    if geom_count == 0 || geom_count > 8 || matrix_count > 1 { return None; }
    // 2026-12-20: the 3-geometry host 0x851eccfb6b0232c4 leaked a giant wall of the custom object's
    // atlas from a leftover sub-mesh; single-geometry hosts are plentiful, so take only those.
    if model_count != 1 || geom_count != 1 { return None; }
    let geoms = scope.ptr(model + nm::MODEL_GEOMS)?;
    let geom = scope.ptr(geoms)?;
    if scope.read::<usize>(geom + nm::GEOM_PRESKIN)? != 0 { return None; }
    let vb = scope.ptr(geom + nm::GEOM_VB)?;
    let vd = scope.ptr(geom + nm::GEOM_VDECL)?;
    let md = scope.ptr(geom + nm::GEOM_MESHLET)?;
    scope.ptr(md + nm::MD_BUFFER)?;
    let vcl = scope.ptr(vb + nm::VB_CHANNEL_LAYOUT)?;
    let cpu = scope.ptr(vb + nm::VB_GPU_ADDR)?;
    let attr = scope.read::<u64>(vd + nm::VDECL_ATTR_MASK)?;
    if attr & 1 == 0 || !scope.readable(vcl, nm::VCL_VERT_COUNT + 4)
        || !scope.readable(vd, nm::VDECL_FORMATS + 52) || !scope.readable(cpu, 128) { return None; }
    let stride = scope.read::<u8>(vcl + nm::VCL_STRIDES)?;
    let fmt = scope.read::<u8>(vd + nm::VDECL_FORMATS)?;
    if !(stride == 8 || (fmt == 6 && stride == 12)) { return None; }
    let has_uv = (28..=31usize).any(|ch| attr & (1u64 << ch) != 0 && scope.read::<u8>(vcl + nm::VCL_STRIDES + ch).is_some_and(|v| v != 0));
    if !has_uv { return None; }
    // Check shader pointers once, after the cheaper geometry filters, and reuse the queried
    // memory region for the rest of this candidate's fields.
    let shaders = scope.ptr(sg + nm::SG_SHADERS)?;
    let mut diffuse = None;
    let mut alternate = None;
    for i in 0..shader_count {
        let Some(shader) = scope.ptr(shaders + i * 8) else { continue; };
        let Some(template) = scope.ptr(shader + nm::SHADER_TEMPLATE) else { continue; };
        let Some(effect) = scope.ptr(template) else { continue; };
        if !scope.readable(effect, 0x100) { continue; }
        if effect_lookup_var(effect, nm::HASH_DIFFUSE_TEX, VAR_TYPE_TEXTURE).is_some() { diffuse = Some(i as u16); break; }
        if alternate.is_none() && effect_lookup_var(effect, HASH_ALT_DIFFUSE, VAR_TYPE_TEXTURE).is_some() { alternate = Some(i as u16); }
    }
    let sh_idx = diffuse.or(alternate)?;
    let has_diffuse = diffuse.is_some();
    {
        let shader = scope.ptr(shaders + sh_idx as usize * 8)?;
        let template = scope.ptr(shader + nm::SHADER_TEMPLATE)?;
        let effect = scope.ptr(template)?;
        let n = (scope.read::<u8>(effect + nm::EFFECT_LOCAL_COUNT)? as usize).min(32);
        let locals = scope.ptr(effect + nm::EFFECT_LOCALS)?;
        if !scope.readable(locals, n.max(1) * 16) { return None; }
        for li in 0..n {
            let (name, ty) = unsafe { (rd::<u32>(locals + li * 16), rd::<u8>(locals + li * 16 + 12)) };
            if ty == 0 && !OBJECT_HOST_SAMPLERS.contains(&name) { return None; }
        }
    }
    // The proven host 0x1b6999af2b8ce912 holds an empty palette view (0x0); hosts with a real palette (1x1, or a
    // screen picture) mixed it into every custom object they carried.
    let palette = {
        let shader = scope.ptr(shaders + sh_idx as usize * 8)?;
        match (scope.ptr(shader + nm::SHADER_DATA), shader_var_slot(shader, HASH_TINT_PALETTE, VAR_TYPE_TEXTURE)) {
            (Some(data), Some(slot)) => {
                let view = instance_get_texture_view(data, slot);
                if plausible(view) && scope.readable(view + 0x38, 4) {
                    let (w, h) = unsafe { (rd::<u16>(view + 0x38), rd::<u16>(view + 0x3A)) };
                    match w.max(h) { 0 => HostPalette::Clean, 1..=16 => HostPalette::Small, _ => HostPalette::Screen }
                } else { HostPalette::Clean }
            }
            _ => HostPalette::Clean,
        }
    };
    let score = host_group_score(group.instance_count, group.min_dist)
        + if has_diffuse { 0 } else { 400 }
        + if (attr & (1u64 << 28)) != 0 { 0 } else { 150 }
        + (model_count as i32 - 1) * 120 + (geom_count as i32 - 1) * 80;
    Some((ObjectHostCandidate {
        model_hash: group.model_hash, sample_ent, drawable: drw, shader_group: sg,
        diffuse_shader_idx: Some(sh_idx), has_diffuse_tex: has_diffuse,
        instance_count: group.instance_count, min_dist: group.min_dist,
        model_count, geom_count, matrix_count, attr_mask: attr, score,
    }, palette))
}

/// Tiny flat stand-in pictures shared by every object swap: white diffuse, flat normal, dark spec.
/// Owned by the trainer (`objects::State`), so a swap only ever binds them and never releases them.
#[derive(Clone, Copy, Debug, Default)]
pub struct ObjectFallbackTextures {
    pub diffuse: Option<RuntimeTexture>,
    pub normal: Option<RuntimeTexture>,
    pub spec: Option<RuntimeTexture>,
}

/// Queues the shared flat fallback pictures once (4x4, fixed names). Called at startup, so they are
/// ready long before any placement: a stalled object picture is then shown flat instead of failing.
pub fn prewarm_object_fallback(g: &Game<'_>) -> ObjectFallbackTextures {
    let solid = |name: &str, px: [u8; 4]| -> Option<RuntimeTexture> {
        let mut v = Vec::with_capacity(64);
        for _ in 0..16 {
            v.extend_from_slice(&px);
        }
        g.create_texture(name, 4, 4, &v).ok()
    };
    ObjectFallbackTextures {
        diffuse: solid("fvobj_flat_d", [255, 255, 255, 255]),
        normal: solid("fvobj_flat_n", [128, 128, 255, 255]),
        spec: solid("fvobj_flat_s", [40, 40, 40, 255]),
    }
}

/// Live native geometry + texture replacement on a RAGE9 `CObject`'s `rmcDrawable`.
///
/// Swaps LOD0 geometry[0] with freshly allocated GPU `sgaBuffer`s (vertex + meshlet), points
/// non-null LOD1..LOD3 slots at LOD0, hides extra models/geometries on LOD0, updates the drawable
/// AABB for frustum culling, and binds the custom GLB's albedo texture onto the shader group.
/// Call [`Self::restore`] when the last instance of this asset is removed.
pub struct NativeObjectMeshSwap {
    drw: usize,
    lod0: usize,
    model: usize,
    orig_model_geom_count: u16,
    saved_vb: SavedVbFull,
    meshlet_data: usize,
    orig_md_buf: usize,
    orig_md_header: u64,
    new_vb_sga_buf: usize,
    new_md_sga_buf: usize,
    new_md_hdr: u64,
    orig_lods: [usize; 3],
    orig_box: Option<([f32; 3], [f32; 3])>,
    /// Culling bounds rewritten around the custom mesh (drawable sphere, model geometry boxes): (address, original words).
    orig_bounds: Vec<(usize, [f32; 8])>,
    orig_shader_indices: Vec<(usize, u16)>,
    killed_models: Vec<(usize, u8)>,
    killed_meshlets: Vec<(usize, u64)>,
    host_sgs: Vec<usize>,
    pending_tex: Option<RuntimeTexture>,
    pending_aux: [Option<RuntimeTexture>; 2],
    /// White `TintPaletteTex` so the host's palette never tints the custom object.
    pending_tint: Option<RuntimeTexture>,
    tint_ptr: Option<usize>,
    tex_bound: bool,
    bound_tex: Option<TextureBindings>,
    tex_backup: ShaderTextureBackup,
    /// Shared flat stand-ins (owned by the trainer): a stalled picture is shown flat instead of failing.
    fallback: ObjectFallbackTextures,
    /// True while the flat fallback is bound and the real picture may still replace it.
    using_fallback: bool,
    /// Capped albedo pixels kept to re-request a failed picture (dropped once bound or exhausted).
    albedo: Option<(u32, u32, Vec<u8>)>,
    /// Base name of the albedo texture; a retry appends `_r{attempt}`.
    tex_name: String,
    /// When the current albedo request was queued (the retry grace window starts here).
    req_ms: u64,
    /// Albedo picture re-requests so far.
    albedo_attempt: u8,
    /// When the pictures were queued; past [`OBJECT_TEXTURE_DEADLINE_MS`] unready ones fall back to flat ones.
    created_ms: u64,
}

/// How long an object's pictures may take before unready ones fall back to flat ones, well inside the
/// trainer's 20 s loading deadline and its ~2.4 s per-draw wait (a picture the game starts and never
/// finishes stalled the shuttle, 2026-12-19). With the prewarmed fallback the piece is shown flat at the
/// deadline and upgraded when the picture arrives, so the placement preview no longer waits 20 s.
const OBJECT_TEXTURE_DEADLINE_MS: u64 = 2_000;

/// How long a failed albedo request must stay failed before it is replaced. The engine refuses some
/// requests transiently (state 6 showed up 64 ms after queueing in one case and 20 s later in another),
/// so `is_ready` is always checked first and a request is never released before this window.
const OBJECT_TEXTURE_RETRY_GRACE_MS: u64 = 1_200;

/// How many times a failed albedo picture is re-requested before the flat fallback stays.
const OBJECT_TEXTURE_MAX_RETRIES: u8 = 3;

/// `Some(true)` if the view has a size (a real palette), `Some(false)` if it is the empty one, `None` if unreadable.
fn palette_view_sized(view: usize) -> Option<bool> {
    (plausible(view) && safe_readable(view + 0x38, 4))
        .then(|| unsafe { rd::<u16>(view + 0x38) != 0 || rd::<u16>(view + 0x3A) != 0 })
}

/// Whether any shader of `sg` holds a sized `TintPaletteTex`.
fn sg_has_sized_palette(sg: usize) -> bool {
    let (Some(arr), Some(cnt)) = (rd_chk::<usize>(sg + nm::SG_SHADERS), rd_chk::<u16>(sg + nm::SG_COUNT)) else { return false };
    let mut sized = false;
    for si in 0..(cnt as usize).min(16) {
        let Some(sh) = rd_chk::<usize>(arr + si * 8) else { continue };
        let Some(data) = rd_chk::<usize>(sh + nm::SHADER_DATA) else { continue };
        let Some(slot) = shader_var_slot(sh, HASH_TINT_PALETTE, VAR_TYPE_TEXTURE) else { continue };
        let view = instance_get_texture_view(data, slot);
        sized |= palette_view_sized(view) == Some(true);
    }
    sized
}

impl NativeObjectMeshSwap {
    /// Installs a custom rigid mesh + RGBA8 albedo texture onto a live `rmcDrawable*`.
    #[allow(clippy::too_many_arguments)]
    pub fn install(
        g: &Game<'_>,
        drw: usize,
        positions_gta: &[[f32; 3]],
        normals_gta: &[[f32; 3]],
        uvs: &[[f32; 2]],
        colors: &[[u8; 4]],
        indices: &[u32],
        tex_name: &str,
        albedo_rgba: (u32, u32, &[u8]),
        normal_rgba: Option<(u32, u32, &[u8])>,
        fallback: ObjectFallbackTextures,
    ) -> Option<Self> {
        if !plausible(drw) || positions_gta.is_empty() || indices.len() < 3 {
            return None;
        }
        let dd = inspect_drawable(drw)?;
        let lod0 = rd_chk::<usize>(drw + nm::DRAWABLE_LODS)?;
        if !plausible(lod0) {
            return None;
        }
        let models = lod_models(lod0);
        let &model = models.first()?;
        let geoms = model_geoms(model);
        let &geom = geoms.first()?;
        let gd = inspect_geometry(geom)?;
        let vcl = rd_chk::<usize>(gd.vb + nm::VB_CHANNEL_LAYOUT)?;
        if !plausible(vcl) || !plausible(gd.meshlet_data) || !plausible(gd.meshlet_buf) {
            return None;
        }
        let tpl = unsafe { SoaTemplate::from_live(gd.vdecl, gd.vb)? };

        let tangents = object_tangents(positions_gta, normals_gta, uvs, indices);
        let built_vb = build_object_soa_vb_tangents(&tpl, positions_gta, normals_gta, uvs, colors, &tangents)?;

        // Spatially sort triangles and pack into RAGE9 meshlets.
        let mut sorted_indices = indices.to_vec();
        sort_triangles_spatially(positions_gta, &mut sorted_indices);
        let glb_proxy = GlbAsset {
            positions: positions_gta.to_vec(),
            normals: normals_gta.to_vec(),
            tangents: Vec::new(),
            uvs: uvs.to_vec(),
            colors: colors.to_vec(),
            joints: Vec::new(),
            weights: Vec::new(),
            indices: sorted_indices,
            triangle_materials: Vec::new(),
            joint_names: Vec::new(),
            inverse_bind_matrices: Vec::new(),
            materials: Vec::new(),
            coord_system: glb::CoordSystem::GtaZUp,
        };
        let pack = NativeMeshPack::from_glb(&glb_proxy, |_| 0);
        let (md_words, new_md_hdr) = build_object_meshlet_buf(&pack, positions_gta)?;
        let md_bytes = unsafe {
            core::slice::from_raw_parts(md_words.as_ptr() as *const u8, md_words.len() * 4)
        };

        // Allocate native GPU sgaBuffers via RAGE9's sgaBuffer::Create.
        let new_vb_sga_buf = unsafe { create_sga_buffer_from_template(gd.vb, &built_vb.bytes, 4)? };
        let new_md_sga_buf = unsafe { create_sga_buffer_from_template(gd.meshlet_buf, md_bytes, 4)? };

        // Capture originals before mutating any live game memory.
        let orig_model_geom_count = rd_chk::<u16>(model + nm::MODEL_GEOM_COUNT)?;
        let mut orig_vcl_offsets = [0u32; 52];
        for ch in 0..52 {
            orig_vcl_offsets[ch] = rd_chk::<u32>(vcl + nm::VCL_OFFSETS + ch * 4)?;
        }
        let orig_vcl_vert_count = rd_chk::<u32>(vcl + nm::VCL_VERT_COUNT)?;
        let saved_vb = SavedVbFull {
            vb: gd.vb,
            vcl,
            orig_elem_count: rd_chk::<u32>(gd.vb + nm::VB_VERT_COUNT)?,
            orig_cpu_ptr: rd_chk::<usize>(gd.vb + nm::VB_GPU_ADDR)?,
            orig_d3d_res: rd_chk::<usize>(gd.vb + nm::VB_D3D_RES)?,
            orig_view: rd_chk::<usize>(gd.vb + nm::VB_VIEW)?,
            orig_gpu_va: rd_chk::<usize>(gd.vb + nm::VB_GPU_VA)?,
            orig_vcl_offsets,
            orig_vcl_vert_count,
        };
        let orig_md_buf = gd.meshlet_buf;
        let orig_md_header = gd.meshlet_header;

        // Capture LOD1..LOD3 pointers.
        let mut orig_lods = [0usize; 3];
        for i in 0..3 {
            orig_lods[i] = rd_chk::<usize>(drw + nm::DRAWABLE_LODS + (i + 1) * 8).unwrap_or(0);
        }

        // Compute new model AABB for frustum culling.
        let (mut bmin, mut bmax) = ([f32::MAX; 3], [f32::MIN; 3]);
        for p in positions_gta {
            for a in 0..3 {
                if p[a].is_finite() {
                    bmin[a] = bmin[a].min(p[a]);
                    bmax[a] = bmax[a].max(p[a]);
                }
            }
        }
        let orig_box = if safe_readable(drw + DRAWABLE_BOX_MIN, 32) {
            let omin = unsafe { rd::<[f32; 3]>(drw + DRAWABLE_BOX_MIN) };
            let omax = unsafe { rd::<[f32; 3]>(drw + DRAWABLE_BOX_MAX) };
            let valid = (0..3).all(|a| {
                omin[a].is_finite() && omax[a].is_finite() && omin[a] <= omax[a] && omin[a].abs() < 1e5 && omax[a].abs() < 1e5
            });
            valid.then_some((omin, omax))
        } else {
            None
        };

        // Patch live VB, VCL, MeshletData, LODs, extra models/geoms, and AABB.
        let mut orig_bounds: Vec<(usize, [f32; 8])> = Vec::new();
        let mut killed_models = Vec::new();
        let mut killed_meshlets = Vec::new();
        let mut orig_shader_indices = Vec::new();
        unsafe {
            wr::<u32>(gd.vb + nm::VB_VERT_COUNT, rd::<u32>(new_vb_sga_buf + nm::SGA_BUF_ELEM_COUNT));
            wr::<usize>(gd.vb + nm::VB_GPU_ADDR, rd::<usize>(new_vb_sga_buf + nm::SGA_BUF_CPU_PTR));
            wr::<usize>(gd.vb + nm::VB_D3D_RES, rd::<usize>(new_vb_sga_buf + nm::SGA_BUF_D3D_RES));
            wr::<usize>(gd.vb + nm::VB_VIEW, rd::<usize>(new_vb_sga_buf + nm::SGA_BUF_VIEW));
            wr::<usize>(gd.vb + nm::VB_GPU_VA, rd::<usize>(new_vb_sga_buf + nm::SGA_BUF_GPU_ADDR));

            for ch in 0..52 {
                if built_vb.channel_offsets[ch] != 0 {
                    wr::<u32>(vcl + nm::VCL_OFFSETS + ch * 4, built_vb.channel_offsets[ch]);
                }
            }
            let vcl_low10 = orig_vcl_vert_count & 0x3FF;
            wr::<u32>(vcl + nm::VCL_VERT_COUNT, (built_vb.vert_count << 10) | vcl_low10);

            wr::<usize>(gd.meshlet_data + nm::MD_BUFFER, new_md_sga_buf);
            wr::<u64>(gd.meshlet_data + nm::MD_HEADER, new_md_hdr);

            if orig_model_geom_count > 1 {
                wr::<u16>(model + nm::MODEL_GEOM_COUNT, 1);
                // Leftover sub-meshes of model[0] still draw: a 3-geometry host painted a giant wall with
                // the custom object's atlas (2026-12-20). Clear their meshlet headers like extra models.
                let mut hidden_geoms = 0usize;
                for og in geoms.iter().skip(1) {
                    if let Some(ogd) = inspect_geometry(*og) {
                        if plausible(ogd.meshlet_data) && safe_readable(ogd.meshlet_data + nm::MD_HEADER, 8)
                            && !killed_meshlets.iter().any(|&(md, _)| md == ogd.meshlet_data)
                        {
                            killed_meshlets.push((ogd.meshlet_data, ogd.meshlet_header));
                            wr::<u64>(ogd.meshlet_data + nm::MD_HEADER, ogd.meshlet_header & !0x7FFF);
                            hidden_geoms += 1;
                        }
                    }
                }
                if hidden_geoms > 0 {
                    crate::log!("native_mesh: hid {hidden_geoms} extra host geometries on drw={drw:#x}");
                }
            }

            // Hide any extra models on LOD0 so leftover host sub-meshes never render.
            for &other_m in models.iter().skip(1) {
                if let Some(orig_mask) = rd_chk::<u8>(other_m + nm::MODEL_MASK) {
                    killed_models.push((other_m, orig_mask));
                    wr::<u8>(other_m + nm::MODEL_MASK, 0);
                }
                for og in model_geoms(other_m) {
                    if let Some(ogd) = inspect_geometry(og) {
                        if plausible(ogd.meshlet_data) && safe_readable(ogd.meshlet_data + nm::MD_HEADER, 8) {
                            killed_meshlets.push((ogd.meshlet_data, ogd.meshlet_header));
                            wr::<u64>(ogd.meshlet_data + nm::MD_HEADER, ogd.meshlet_header & !0x7FFF);
                        }
                    }
                }
            }

            // Point non-null LOD1..LOD3 at LOD0 so stepping away never reverts to the host mesh.
            for i in 0..3 {
                if orig_lods[i] != 0 && safe_readable(drw + nm::DRAWABLE_LODS + (i + 1) * 8, 8) {
                    wr::<usize>(drw + nm::DRAWABLE_LODS + (i + 1) * 8, lod0);
                }
            }

            // Expand drawable AABB so larger custom props never frustum-cull prematurely.
            if orig_box.is_some() {
                let pad_min = [bmin[0] - 0.25, bmin[1] - 0.25, bmin[2] - 0.25];
                let pad_max = [bmax[0] + 0.25, bmax[1] + 0.25, bmax[2] + 0.25];
                wr::<[f32; 3]>(drw + DRAWABLE_BOX_MIN, pad_min);
                wr::<[f32; 3]>(drw + DRAWABLE_BOX_MAX, pad_max);
                // The drawable's sphere and the model's geometry boxes cull too: left at the stock prop's size,
                // they dropped parts of big objects whenever that small volume was off screen (2026-12-19).
                if safe_readable(drw + DRAWABLE_SPHERE, 32) {
                    orig_bounds.push((drw + DRAWABLE_SPHERE, rd::<[f32; 8]>(drw + DRAWABLE_SPHERE)));
                    let c: [f32; 3] = core::array::from_fn(|a| (pad_min[a] + pad_max[a]) * 0.5);
                    let r = glb::sqrt_f32((0..3).map(|a| (pad_max[a] - pad_min[a]) * (pad_max[a] - pad_min[a])).sum::<f32>()) * 0.5;
                    wr::<[f32; 4]>(drw + DRAWABLE_SPHERE, [c[0], c[1], c[2], r]);
                }
                let n_boxes = orig_model_geom_count as usize + usize::from(orig_model_geom_count > 1);
                if let Some(boxes) = ptr(model + MODEL_GEOM_BOXES) {
                    if n_boxes <= MAX_GEOMS + 1 && safe_readable(boxes, 32 * n_boxes) {
                        for j in 0..n_boxes {
                            let at = boxes + 32 * j;
                            orig_bounds.push((at, rd::<[f32; 8]>(at)));
                            // as openrage writes a geometry box: each corner's fourth word is its x
                            wr::<[f32; 8]>(at, [pad_min[0], pad_min[1], pad_min[2], pad_min[0], pad_max[0], pad_max[1], pad_max[2], pad_max[0]]);
                        }
                    }
                }
            }

            // If shader 0 isn't the DiffuseTex shader, route geom[0] to the DiffuseTex shader.
            if let Some((sh_idx, _)) = sg_any_diffuse_shader(dd.shader_group) {
                if let Some(cur_idx) = drawable_first_shader_index(drw) {
                    if cur_idx != sh_idx {
                        orig_shader_indices = set_all_geometry_shaders(drw, sh_idx);
                    }
                }
            }
        }

        // Queue albedo + flat normal + neutral specular runtime textures.
        let solid = |name: &str, px: [u8; 4]| -> Option<RuntimeTexture> {
            let mut v = Vec::with_capacity(64);
            for _ in 0..16 {
                v.extend_from_slice(&px);
            }
            g.create_texture(name, 4, 4, &v).ok()
        };
        // Pictures over 2048 a side (uncompressed, 67 MB at 4095) were never made by the game and the object waited on
        // them until its loading deadline (shuttle, 2026-12-19): they are halved down to 2048 (normal maps to 1024: under the
        // emulator's texture budget a 2048 normal map never finished, 01:24), and a refused one falls
        // back to plain white instead of stalling.
        let capped = |w: u32, h: u32, px: &[u8], max: u32| -> (u32, u32, Vec<u8>) {
            let (mut w, mut h, mut v) = (w, h, px.to_vec());
            while w.max(h) > max {
                let (nw, nh) = ((w + 1) / 2, (h + 1) / 2);
                let mut o = alloc::vec![0u8; (nw * nh * 4) as usize];
                for y in 0..nh {
                    for x in 0..nw {
                        for c in 0..4usize {
                            let mut sum = 0u32;
                            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                                let (sx, sy) = ((2 * x + dx).min(w - 1), (2 * y + dy).min(h - 1));
                                sum += v[((sy * w + sx) * 4) as usize + c] as u32;
                            }
                            o[((y * nw + x) * 4) as usize + c] = ((sum + 2) / 4) as u8;
                        }
                    }
                }
                (w, h, v) = (nw, nh, o);
            }
            (w, h, v)
        };
        let (aw0, ah0, apx0) = albedo_rgba;
        let (aw, ah, apx) = if aw0 > 0 && ah0 > 0 && apx0.len() == (aw0 as usize) * (ah0 as usize) * 4 {
            capped(aw0, ah0, apx0, 2048)
        } else {
            (0, 0, Vec::new())
        };
        let pending_tex = if aw > 0 {
            g.create_texture(tex_name, aw, ah, &apx).ok().or_else(|| {
                crate::log!("native_mesh: the game refused the {aw}x{ah} object picture; drawing it plain white");
                solid(&alloc::format!("{tex_name}_w"), [255, 255, 255, 255])
            })
        } else {
            solid(tex_name, [255, 255, 255, 255])
        };
        let pending_aux = [
            normal_rgba.and_then(|(w, h, px)| { let (w, h, px) = capped(w, h, px, 1024); g.create_texture(&alloc::format!("{tex_name}_n"), w, h, &px).ok() })
                .or_else(|| solid(&alloc::format!("{tex_name}_n"), [128, 128, 255, 255])),
            solid(&alloc::format!("{tex_name}_s"), [40, 40, 40, 255]),
        ];
        // No palette of our own: any runtime texture in TintPaletteTex drew objects black (an opaque white one and a
        // white alpha-0 one alike, 2026-12-19), so the game reads that slot in a form ours does not match. Hosts keep
        // their own palette; its size and format are logged below for the pink/blue tint of some hosts.
        let pending_tint: Option<RuntimeTexture> = None;

        let mut host_sgs = Vec::new();
        if plausible(dd.shader_group) {
            host_sgs.push(dd.shader_group);
        }

        crate::log!(
            "native_mesh: OBJECT SWAP INSTALLED drw={drw:#x} sg={:#x} verts={} meshlets={} vb_bytes={} md_words={} tex={}x{} new_vb={new_vb_sga_buf:#x} new_md={new_md_sga_buf:#x}",
            dd.shader_group,
            built_vb.vert_count,
            pack.meshlets.len(),
            built_vb.bytes.len(),
            md_words.len(),
            aw,
            ah,
        );

        Some(Self {
            drw,
            lod0,
            model,
            orig_model_geom_count,
            saved_vb,
            meshlet_data: gd.meshlet_data,
            orig_md_buf,
            orig_md_header,
            new_vb_sga_buf,
            new_md_sga_buf,
            new_md_hdr,
            orig_lods,
            orig_box,
            orig_bounds,
            orig_shader_indices,
            killed_models,
            killed_meshlets,
            host_sgs,
            pending_tex,
            pending_aux,
            pending_tint,
            tint_ptr: None,
            tex_bound: false,
            bound_tex: None,
            tex_backup: ShaderTextureBackup::default(),
            fallback,
            using_fallback: false,
            albedo: (aw > 0).then(|| (aw, ah, apx)),
            tex_name: String::from(tex_name),
            req_ms: viper_rt::sys::now_ms(),
            albedo_attempt: 0,
            created_ms: viper_rt::sys::now_ms(),
        })
    }

    pub fn drawable(&self) -> usize {
        self.drw
    }

    pub fn is_texture_bound(&self) -> bool {
        self.tex_bound
    }

    /// Polls queued runtime textures and binds them onto every known shader group once ready.
    /// A picture that stalls is shown flat from the prewarmed fallback and upgraded when it arrives,
    /// instead of failing the whole placement (2026-12-20).
    pub fn tick_texture(&mut self, g: &Game<'_>) {
        if self.tex_bound {
            if self.using_fallback {
                self.upgrade_textures(g);
            }
            return;
        }
        // A fallback bind that reached no slot (empty host list) must never run the stall branch twice.
        if self.using_fallback {
            return;
        }
        let Some(rt) = self.pending_tex else { return };
        let states = |t: Option<RuntimeTexture>| t.and_then(|t| t.request_state(g));
        let deadline = viper_rt::sys::now_ms().saturating_sub(self.created_ms) > OBJECT_TEXTURE_DEADLINE_MS;
        if !deadline {
            // Ready is always checked first: a request that reports "failed" may still be in progress.
            if rt.is_ready(g)
                && self.pending_aux.iter().chain(core::iter::once(&self.pending_tint)).flatten().all(|t| t.is_ready(g))
            {
                self.bind_real_textures(g, rt);
            } else if rt.failed(g) && self.retry_due() {
                self.retry_albedo(g);
            }
            return;
        }
        // Past the deadline: never wait out the placement, show flat colours. A failed picture is kept
        // (not released): it may still become ready, or be retried, and the fallback is already bound.
        crate::log!(
            "native_mesh: object texture stalled (diffuse state={:?}, normal state={:?}, spec state={:?}) on drw={:#x}; using prewarmed flat fallback",
            states(self.pending_tex),
            states(self.pending_aux[0]),
            states(self.pending_aux[1]),
            self.drw
        );
        // Drop what is replaced, releasing the requests we own (unready ones used to be dropped without release).
        for t in self.pending_aux.iter_mut() {
            if t.is_some_and(|x| !x.is_ready(g)) {
                if let Some(x) = t.take() {
                    x.release(g);
                }
            }
        }
        if self.pending_tint.is_some_and(|x| !x.is_ready(g)) {
            if let Some(x) = self.pending_tint.take() {
                x.release(g);
            }
        }
        self.created_ms = u64::MAX / 2; // handle the stall once (now - created saturates to 0)
        let fallback_diffuse = self.fallback.diffuse.filter(|t| t.is_ready(g)).and_then(|t| resolve_runtime_texture_ptr(g, t));
        if let Some(tex_ptr) = fallback_diffuse {
            let aux = |t: Option<RuntimeTexture>| t.filter(|t| t.is_ready(g)).and_then(|t| resolve_runtime_texture_ptr(g, t));
            let bindings = TextureBindings {
                diffuse: Some(tex_ptr),
                bump: aux(self.pending_aux[0]).or_else(|| aux(self.fallback.normal)),
                spec: aux(self.pending_aux[1]).or_else(|| aux(self.fallback.spec)),
            };
            self.tint_ptr = aux(self.pending_tint);
            self.bound_tex = Some(bindings);
            let total = self.bind_host_textures(bindings, self.tint_ptr);
            self.tex_backup.snapshot_bound();
            self.tex_backup.resnapshot_bound();
            // `total` counts newly captured slots only (a rebind captures none): what matters is that
            // the bindings were written. Once bound, never go back to false (a deadline branch would
            // then release textures the shaders still hold).
            if !self.host_sgs.is_empty() {
                self.tex_bound = true;
            }
            self.using_fallback = true;
            crate::log!("native_mesh: object flat fallback bound on drw={:#x} ({total} new slot(s))", self.drw);
            return;
        }
        // No usable prewarmed fallback: the old last resort of a plain white picture. Never replace a
        // request that may still become ready (it may be retried); only fill an empty slot.
        if self.pending_tex.is_none() {
            let px = [255u8; 64];
            match g.create_texture(&alloc::format!("fvobj_w{:x}", self.drw), 4, 4, &px) {
                Ok(w) => {
                    self.pending_tex = Some(w);
                    self.req_ms = viper_rt::sys::now_ms();
                }
                Err(_) => crate::log!("native_mesh: the game refused the plain white fallback picture too"),
            }
        }
    }

    /// Binds the real picture (and whatever aux is ready) over the host shader groups.
    fn bind_real_textures(&mut self, g: &Game<'_>, rt: RuntimeTexture) {
        if let Some(tex_ptr) = resolve_runtime_texture_ptr(g, rt) {
            let aux = |t: Option<RuntimeTexture>| t.and_then(|t| resolve_runtime_texture_ptr(g, t));
            self.tint_ptr = aux(self.pending_tint);
            // Binding the engine's empty palette view over a tinted host's palette with SetTextureByHash crashed the
            // render thread (read at 0xffffffffffffffff, shuttle, 2026-12-19 01:24): never bind it. A tinted host
            // keeps its palette and may tint this piece.
            if self.host_sgs.iter().any(|&sg| sg_has_sized_palette(sg)) {
                crate::log!("native_mesh: tinted host kept its palette; this piece may show a colour cast");
            }
            let bindings = TextureBindings {
                diffuse: Some(tex_ptr),
                bump: aux(self.pending_aux[0]),
                spec: aux(self.pending_aux[1]),
            };
            self.bound_tex = Some(bindings);
            let total = self.bind_host_textures(bindings, self.tint_ptr);
            let snapped = self.tex_backup.snapshot_bound() + self.tex_backup.resnapshot_bound();
            // `total` counts newly captured slots only (a rebind captures none): what matters is that
            // the bindings were written. Once bound, never go back to false (a deadline branch would
            // then release textures the shaders still hold).
            if !self.host_sgs.is_empty() {
                self.tex_bound = true;
            }
            self.albedo = None;
            crate::log!(
                "native_mesh: object bound DiffuseTex={tex_ptr:#x} across {total} slot(s) (backed up {}, changed {snapped})",
                self.tex_backup.slots.len(),
            );
        }
    }

    /// While the flat fallback is bound: rebinds the real picture (and any ready aux) once it arrives,
    /// or re-requests it when the engine refused it and the grace window has passed.
    fn upgrade_textures(&mut self, g: &Game<'_>) {
        let Some(rt) = self.pending_tex else {
            if self.albedo.is_some() && self.albedo_attempt < OBJECT_TEXTURE_MAX_RETRIES && self.retry_due() {
                self.retry_albedo(g);
            }
            return;
        };
        // Ready first, always: state 6 is not reliably terminal, so only a request that stayed failed
        // past the grace window is replaced.
        if !rt.is_ready(g) {
            if rt.failed(g) && self.retry_due() {
                self.retry_albedo(g);
            }
            return;
        }
        let Some(tex_ptr) = resolve_runtime_texture_ptr(g, rt) else { return };
        let aux = |t: Option<RuntimeTexture>| t.filter(|t| t.is_ready(g)).and_then(|t| resolve_runtime_texture_ptr(g, t));
        let bindings = TextureBindings {
            diffuse: Some(tex_ptr),
            bump: aux(self.pending_aux[0]).or_else(|| aux(self.fallback.normal)),
            spec: aux(self.pending_aux[1]).or_else(|| aux(self.fallback.spec)),
        };
        self.tint_ptr = aux(self.pending_tint);
        self.bound_tex = Some(bindings);
        let total = self.bind_host_textures(bindings, self.tint_ptr);
        self.tex_backup.resnapshot_bound();
        self.using_fallback = false;
        self.albedo = None;
        crate::log!("native_mesh: object upgraded to real picture on drw={:#x} ({total} new slot(s))", self.drw);
    }

    /// Whether the current albedo request is past its grace window and may be retried.
    fn retry_due(&self) -> bool {
        self.req_ms == 0 || viper_rt::sys::now_ms().saturating_sub(self.req_ms) > OBJECT_TEXTURE_RETRY_GRACE_MS
    }

    /// Re-requests the albedo picture after its request failed past the grace window: the engine's
    /// texture queue refuses some requests transiently (state 6), so a failed one is replaced instead of
    /// being treated as permanent. Releases the old request first; the shared prewarmed fallback is
    /// never touched.
    fn retry_albedo(&mut self, g: &Game<'_>) {
        if let Some(t) = self.pending_tex.take() {
            t.release(g);
        }
        if self.albedo_attempt >= OBJECT_TEXTURE_MAX_RETRIES {
            self.albedo = None;
            return;
        }
        self.albedo_attempt += 1;
        let Some((w, h, px)) = self.albedo.take() else { return };
        if w == 0 || h == 0 || px.len() != (w as usize) * (h as usize) * 4 {
            return;
        }
        let name = alloc::format!("{}_r{}", self.tex_name, self.albedo_attempt);
        match g.create_texture(&name, w, h, &px) {
            Ok(new) => {
                self.req_ms = viper_rt::sys::now_ms();
                self.pending_tex = Some(new);
                crate::log!(
                    "native_mesh: object texture retry {}/{} on drw={:#x} state={:?}",
                    self.albedo_attempt,
                    OBJECT_TEXTURE_MAX_RETRIES,
                    self.drw,
                    new.request_state(g)
                );
            }
            Err(_) => {
                self.albedo = Some((w, h, px));
                crate::log!("native_mesh: the game refused the object texture retry on drw={:#x}", self.drw);
            }
        }
    }

    /// Binds `bindings` (plus the alternate-diffuse colour and `tint` when given) across every known
    /// host shader group, backing up the previous views. Returns the number of newly backed-up slots.
    fn bind_host_textures(&mut self, bindings: TextureBindings, tint: Option<usize>) -> usize {
        let mut total = 0usize;
        for &sg in &self.host_sgs {
            log_tint_palettes(sg);
            let before = describe_shader_group(sg);
            total += bind_shader_group_textures(sg, bindings, &mut self.tex_backup);
            if let Some(d) = bindings.diffuse {
                total += bind_shader_group_texture_hashes(sg, &[HASH_ALT_DIFFUSE], d, &mut self.tex_backup);
            }
            if let Some(p) = tint {
                total += bind_shader_group_texture_hashes(sg, &[HASH_TINT_PALETTE], p, &mut self.tex_backup);
            }
            let after = describe_shader_group(sg);
            crate::log!("native_mesh: object sg={sg:#x} before=[{before}] after=[{after}]");
        }
        total
    }

    /// Binds textures onto an additional per-instance shader group (if distinct from the archetype's).
    pub fn bind_extra_sg(&mut self, sg: usize) {
        if !plausible(sg) || self.host_sgs.contains(&sg) {
            return;
        }
        self.host_sgs.push(sg);
        if let Some(b) = self.bound_tex {
            let mut n = bind_shader_group_textures(sg, b, &mut self.tex_backup);
            if let Some(d) = b.diffuse {
                n += bind_shader_group_texture_hashes(sg, &[HASH_ALT_DIFFUSE], d, &mut self.tex_backup);
            }
            if let Some(p) = self.tint_ptr {
                n += bind_shader_group_texture_hashes(sg, &[HASH_TINT_PALETTE], p, &mut self.tex_backup);
            }
            self.tex_backup.snapshot_bound();
            self.tex_backup.resnapshot_bound();
            crate::log!("native_mesh: object bound extra sg={sg:#x} ({n} slots)");
        }
    }

    /// Re-checks the patched drawable on tick: binds textures when ready, adopts any extra
    /// per-instance shader group on `ent`, and re-asserts geometry/LOD pointers if refreshed.
    /// Returns `false` if the drawable is no longer readable (streamed out).
    pub fn resync(&mut self, g: &Game<'_>, ent: usize) -> bool {
        self.tick_texture(g);
        if !plausible(self.drw) || !safe_readable(self.drw + nm::DRAWABLE_LODS, 32) {
            return false;
        }
        if plausible(ent) {
            let dh = entity_draw_handler(ent);
            let cur_drw = draw_handler_drawable(dh);
            if plausible(cur_drw) {
                if let Some(sg) = rd_chk::<usize>(cur_drw + nm::DRAWABLE_SHADER_GROUP) {
                    self.bind_extra_sg(sg);
                }
            }
        }
        if !plausible(self.meshlet_data) || !safe_readable(self.meshlet_data + nm::MD_BUFFER, 16) {
            return false;
        }
        let md = unsafe { rd::<usize>(self.meshlet_data + nm::MD_BUFFER) };
        if md == self.orig_md_buf {
            unsafe {
                wr::<usize>(self.meshlet_data + nm::MD_BUFFER, self.new_md_sga_buf);
                wr::<u64>(self.meshlet_data + nm::MD_HEADER, self.new_md_hdr);
            }
            crate::log!("native_mesh: object re-applied meshlet buffer on drw={:#x}", self.drw);
        } else if md != self.new_md_sga_buf {
            return false;
        }
        if plausible(self.saved_vb.vb) && safe_readable(self.saved_vb.vb + nm::VB_GPU_ADDR, 8) {
            let new_cpu = rd_chk::<usize>(self.new_vb_sga_buf + nm::SGA_BUF_CPU_PTR).unwrap_or(0);
            let cur = unsafe { rd::<usize>(self.saved_vb.vb + nm::VB_GPU_ADDR) };
            if cur == self.saved_vb.orig_cpu_ptr && new_cpu != 0 {
                unsafe {
                    wr::<u32>(self.saved_vb.vb + nm::VB_VERT_COUNT, rd::<u32>(self.new_vb_sga_buf + nm::SGA_BUF_ELEM_COUNT));
                    wr::<usize>(self.saved_vb.vb + nm::VB_GPU_ADDR, new_cpu);
                    wr::<usize>(self.saved_vb.vb + nm::VB_D3D_RES, rd::<usize>(self.new_vb_sga_buf + nm::SGA_BUF_D3D_RES));
                    wr::<usize>(self.saved_vb.vb + nm::VB_VIEW, rd::<usize>(self.new_vb_sga_buf + nm::SGA_BUF_VIEW));
                    wr::<usize>(self.saved_vb.vb + nm::VB_GPU_VA, rd::<usize>(self.new_vb_sga_buf + nm::SGA_BUF_GPU_ADDR));
                }
                crate::log!("native_mesh: object re-applied vertex buffer on drw={:#x}", self.drw);
            }
        }
        for i in 0..3 {
            if self.orig_lods[i] != 0 {
                let slot = self.drw + nm::DRAWABLE_LODS + (i + 1) * 8;
                if rd_chk::<usize>(slot) == Some(self.orig_lods[i]) {
                    unsafe { wr::<usize>(slot, self.lod0) };
                }
            }
        }
        // The game may refresh the model: re-assert what install hid, as the ped path's reconcile does.
        if self.orig_model_geom_count > 1
            && plausible(self.model)
            && safe_readable(self.model + nm::MODEL_GEOM_COUNT, 2)
        {
            let cur = unsafe { rd::<u16>(self.model + nm::MODEL_GEOM_COUNT) };
            if cur == self.orig_model_geom_count {
                unsafe { wr::<u16>(self.model + nm::MODEL_GEOM_COUNT, 1) };
                crate::log!("native_mesh: object re-applied geom count=1 on drw={:#x}", self.drw);
            } else if cur != 1 {
                return false;
            }
        }
        for &(m, orig_mask) in &self.killed_models {
            if orig_mask != 0 && rd_chk::<u8>(m + nm::MODEL_MASK) == Some(orig_mask) {
                unsafe { wr::<u8>(m + nm::MODEL_MASK, 0) };
            }
        }
        for &(md, orig_hdr) in &self.killed_meshlets {
            if (orig_hdr & 0x7FFF) != 0 && rd_chk::<u64>(md + nm::MD_HEADER) == Some(orig_hdr) {
                unsafe { wr::<u64>(md + nm::MD_HEADER, orig_hdr & !0x7FFF) };
            }
        }
        true
    }

    /// Restores every patched field on the host `rmcDrawable` and releases our runtime textures.
    pub fn restore(&mut self, g: &Game<'_>) {
        if !self.tex_backup.slots.is_empty() {
            let restored = self.tex_backup.restore();
            crate::log!(
                "native_mesh: object restored {restored}/{} shader texture slots on drw={:#x}",
                self.tex_backup.slots.len(),
                self.drw
            );
        }
        if let Some(rt) = self.pending_tex.take() {
            rt.release(g);
        }
        for t in self.pending_aux.iter_mut() {
            if let Some(rt) = t.take() {
                rt.release(g);
            }
        }
        if let Some(rt) = self.pending_tint.take() {
            rt.release(g);
        }
        self.albedo = None;
        let still_ours = plausible(self.meshlet_data)
            && safe_readable(self.meshlet_data + nm::MD_BUFFER, 16)
            && unsafe { rd::<usize>(self.meshlet_data + nm::MD_BUFFER) } == self.new_md_sga_buf;
        if still_ours {
            unsafe {
                if plausible(self.saved_vb.vb) && safe_readable(self.saved_vb.vb + nm::VB_VERT_COUNT, 0x38) {
                    wr::<u32>(self.saved_vb.vb + nm::VB_VERT_COUNT, self.saved_vb.orig_elem_count);
                    wr::<usize>(self.saved_vb.vb + nm::VB_GPU_ADDR, self.saved_vb.orig_cpu_ptr);
                    wr::<usize>(self.saved_vb.vb + nm::VB_D3D_RES, self.saved_vb.orig_d3d_res);
                    wr::<usize>(self.saved_vb.vb + nm::VB_VIEW, self.saved_vb.orig_view);
                    wr::<usize>(self.saved_vb.vb + nm::VB_GPU_VA, self.saved_vb.orig_gpu_va);
                }
                if plausible(self.saved_vb.vcl) && safe_readable(self.saved_vb.vcl + nm::VCL_OFFSETS, 0x13C) {
                    for ch in 0..52 {
                        wr::<u32>(
                            self.saved_vb.vcl + nm::VCL_OFFSETS + ch * 4,
                            self.saved_vb.orig_vcl_offsets[ch],
                        );
                    }
                    wr::<u32>(self.saved_vb.vcl + nm::VCL_VERT_COUNT, self.saved_vb.orig_vcl_vert_count);
                }
                wr::<usize>(self.meshlet_data + nm::MD_BUFFER, self.orig_md_buf);
                wr::<u64>(self.meshlet_data + nm::MD_HEADER, self.orig_md_header);
                if plausible(self.model) && safe_readable(self.model + nm::MODEL_GEOM_COUNT, 2) {
                    wr::<u16>(self.model + nm::MODEL_GEOM_COUNT, self.orig_model_geom_count);
                }
                for &(addr, old) in &self.orig_shader_indices {
                    if safe_readable(addr, 2) {
                        wr::<u16>(addr, old);
                    }
                }
                for &(m, orig_mask) in &self.killed_models {
                    if safe_readable(m + nm::MODEL_MASK, 1) {
                        wr::<u8>(m + nm::MODEL_MASK, orig_mask);
                    }
                }
                for &(md, orig_hdr) in &self.killed_meshlets {
                    if safe_readable(md + nm::MD_HEADER, 8) {
                        wr::<u64>(md + nm::MD_HEADER, orig_hdr);
                    }
                }
                if plausible(self.drw) && safe_readable(self.drw + nm::DRAWABLE_LODS, 32) {
                    for i in 0..3 {
                        if self.orig_lods[i] != 0 {
                            wr::<usize>(self.drw + nm::DRAWABLE_LODS + (i + 1) * 8, self.orig_lods[i]);
                        }
                    }
                }
                if let Some((omin, omax)) = self.orig_box {
                    if plausible(self.drw) && safe_readable(self.drw + DRAWABLE_BOX_MIN, 32) {
                        wr::<[f32; 3]>(self.drw + DRAWABLE_BOX_MIN, omin);
                        wr::<[f32; 3]>(self.drw + DRAWABLE_BOX_MAX, omax);
                    }
                }
                for &(at, words) in self.orig_bounds.iter().rev() {
                    if safe_readable(at, 32) {
                        if at == self.drw + DRAWABLE_SPHERE {
                            wr::<[f32; 4]>(at, [words[0], words[1], words[2], words[3]]);
                        } else {
                            wr::<[f32; 8]>(at, words);
                        }
                    }
                }
            }
            crate::log!("native_mesh: OBJECT SWAP RESTORED drw={:#x}", self.drw);
        } else {
            crate::log!("native_mesh: object drw={:#x} no longer holds our mesh; skipped geometry restore", self.drw);
        }
    }
}
