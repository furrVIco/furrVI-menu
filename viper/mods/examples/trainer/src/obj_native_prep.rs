//! Pure `#![no_std]` GLB -> RAGE9 native static-object mesh & texture atlas preparer.
//!
//! Takes an Object Spawner `build\model.glb` (glTF 2.0 Y-up) and produces:
//! - GTA Z-up model-space positions & normals (`(-gx, gz, gy)`, proper rotation `det = +1`,
//!   matching `glb.py`, `FCOL1` collision shapes, and `meta.txt` bounds 1:1)
//! - Single-material or packed multi-material RGBA8 albedo texture + remapped UVs
//! - Geometry is partitioned into bounded native draws with local indices, retaining source triangles.

use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;

use viper::glb::{CoordSystem, GlbAsset, GlbError};
use viper::native_mesh::{build_color_palette, object_meshlet_offsets_fit};

use crate::obj_tex_decode::{decode_image_rgba8_max, DecodedTexture};

/// Safe vertex cap below RAGE9's `u16::MAX` (65,535) meshlet vertex index limit.
pub const MAX_NATIVE_VERTS: usize = 65_000;
/// Maximum resolution for a single-material native object albedo texture.
const MAX_SINGLE_TEX: u32 = 2048;
/// Maximum atlas dimension for multi-material objects.
const MAX_ATLAS_DIM: u32 = 4096;
/// Pictures per atlas draw: 16 is a 4x4 grid of 1024-pixel tiles in a 4096 atlas. Draws are the
/// scarce resource (each borrows a stock prop), so pictures share them before they get their own.
const MAX_ATLAS_MATERIALS: usize = 16;
const MAX_ATLAS_REPEAT: u32 = 4;
/// The meshlet descriptor's primitive offset is 16-bit. Actual vertex reference
/// counts are checked before finalizing each draw, including duplicated meshlet vertices.
const MAX_NATIVE_TRIS: usize = 64_000;

/// Prepared static-object geometry + RGBA8 albedo texture ready for `NativeObjectMeshSwap::install`.
#[derive(Clone, Debug)]
pub struct PreparedNativeObject {
    pub positions_gta: Vec<[f32; 3]>,
    pub normals_gta: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    pub colors: Vec<[u8; 4]>,
    pub indices: Vec<u32>,
    pub tex_width: u32,
    pub tex_height: u32,
    pub tex_rgba: Vec<u8>,
    pub normal_tex: Option<(u32, u32, Vec<u8>)>,
    pub material_count: usize,
    pub orig_verts: usize,
    pub orig_tris: usize,
}

#[inline]
fn gltf_to_gta_pos(p: [f32; 3]) -> [f32; 3] {
    let x = if p[0].is_finite() { -p[0] } else { 0.0 };
    let y = if p[2].is_finite() { p[2] } else { 0.0 };
    let z = if p[1].is_finite() { p[1] } else { 0.0 };
    [x, y, z]
}

#[inline]
fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let d2 = v[0] * v[0] + v[1] * v[1] + v[2] * v[2];
    if d2 > 1e-12 && d2.is_finite() {
        let inv = 1.0 / viper::glb::sqrt_f32(d2);
        [v[0] * inv, v[1] * inv, v[2] * inv]
    } else {
        [0.0, 0.0, 1.0]
    }
}

#[inline]
fn gltf_to_gta_normal(n: [f32; 3]) -> [f32; 3] {
    normalize3(gltf_to_gta_pos(n))
}

#[inline]
fn clamp01(v: f32) -> f32 {
    if !v.is_finite() || v < 0.0 {
        0.0
    } else if v > 1.0 {
        1.0
    } else {
        v
    }
}

#[inline]
fn floor_f32(x: f32) -> f32 {
    let i = x as i32 as f32;
    if x < i { i - 1.0 } else { i }
}

/// Integer texture periods covered by a material's UVs. The atlas bakes these periods so
/// coordinates crossing a repeat boundary interpolate continuously across that boundary.
#[derive(Clone, Copy)]
struct AtlasUv {
    origin: [f32; 2],
    repeat: [u32; 2],
}

impl Default for AtlasUv {
    fn default() -> Self { Self { origin: [0.0; 2], repeat: [1; 2] } }
}

fn atlas_uv_span(uvs: impl Iterator<Item = [f32; 2]>) -> Option<AtlasUv> {
    let mut lo = [f32::MAX; 2];
    let mut hi = [f32::MIN; 2];
    let mut found = false;
    for uv in uvs {
        if uv.iter().any(|x| !x.is_finite()) { continue; }
        found = true;
        for a in 0..2 { lo[a] = lo[a].min(uv[a]); hi[a] = hi[a].max(uv[a]); }
    }
    if !found { return Some(AtlasUv::default()); }
    let mut span = AtlasUv::default();
    for a in 0..2 {
        if lo[a].abs() > 100_000.0 || hi[a].abs() > 100_000.0 { return None; }
        span.origin[a] = floor_f32(lo[a] + 0.00001);
        let end = -floor_f32(-hi[a] + 0.00001);
        let periods = (end - span.origin[a]).max(1.0) as u32;
        if periods > MAX_ATLAS_REPEAT { return None; }
        span.repeat[a] = periods;
    }
    Some(span)
}

/// The larger side of a material's pictures, read from their headers (256 where unreadable).
fn picture_side(asset: &GlbAsset, mat: u16) -> u32 {
    let Some(m) = asset.materials.get(mat as usize) else { return 16 };
    [m.base_color_image.as_ref(), m.normal_image.as_ref()]
        .into_iter()
        .flatten()
        .map(|img| image_dims(&img.bytes).map_or(256, |(w, h)| w.max(h)))
        .max()
        .unwrap_or(16)
}

/// Width and height of a PNG or JPEG from its header.
fn image_dims(b: &[u8]) -> Option<(u32, u32)> {
    if b.len() >= 24 && b.starts_with(b"\x89PNG") {
        let be = |o: usize| u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
        return Some((be(16), be(20)));
    }
    if b.len() < 4 || b[0] != 0xFF || b[1] != 0xD8 { return None; }
    let mut i = 2;
    while i + 9 < b.len() {
        if b[i] != 0xFF { i += 1; continue; }
        let marker = b[i + 1];
        if marker == 0xFF { i += 1; continue; }
        let len = u16::from_be_bytes([b[i + 2], b[i + 3]]) as usize;
        if matches!(marker, 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF) {
            let h = u16::from_be_bytes([b[i + 5], b[i + 6]]) as u32;
            let w = u16::from_be_bytes([b[i + 7], b[i + 8]]) as u32;
            return Some((w, h));
        }
        i += 2 + len;
    }
    None
}

fn material_has_maps(asset: &GlbAsset, mat: u16) -> bool {
    asset.materials.get(mat as usize).is_some_and(|m| m.base_color_image.is_some() || m.normal_image.is_some())
}

#[inline]
fn factor_rgba(f: [f32; 4]) -> [u8; 4] {
    [
        (clamp01(f[0]) * 255.0 + 0.5) as u8,
        (clamp01(f[1]) * 255.0 + 0.5) as u8,
        (clamp01(f[2]) * 255.0 + 0.5) as u8,
        255,
    ]
}

#[inline]
fn mul_tint(px: [u8; 4], factor: [f32; 4], opaque: bool) -> [u8; 4] {
    let r = (px[0] as f32 * clamp01(factor[0]) + 0.5).clamp(0.0, 255.0) as u8;
    let g = (px[1] as f32 * clamp01(factor[1]) + 0.5).clamp(0.0, 255.0) as u8;
    let b = (px[2] as f32 * clamp01(factor[2]) + 0.5).clamp(0.0, 255.0) as u8;
    let a = if opaque {
        255
    } else {
        (px[3] as f32 * clamp01(factor[3]) + 0.5).clamp(0.0, 255.0) as u8
    };
    [r, g, b, a]
}

fn ensure_normals(positions: &[[f32; 3]], normals: &mut Vec<[f32; 3]>, indices: &[u32]) {
    let n = positions.len();
    let needs_recompute = normals.len() != n
        || normals.iter().all(|v| v[0] * v[0] + v[1] * v[1] + v[2] * v[2] < 1e-6);
    if !needs_recompute {
        return;
    }
    let mut accum = vec![[0.0f32; 3]; n];
    for tri in indices.chunks_exact(3) {
        let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
        if i0 >= n || i1 >= n || i2 >= n {
            continue;
        }
        let a = positions[i0];
        let b = positions[i1];
        let c = positions[i2];
        let e1 = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
        let e2 = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
        let fnrm = [
            e1[1] * e2[2] - e1[2] * e2[1],
            e1[2] * e2[0] - e1[0] * e2[2],
            e1[0] * e2[1] - e1[1] * e2[0],
        ];
        for &idx in &[i0, i1, i2] {
            accum[idx][0] += fnrm[0];
            accum[idx][1] += fnrm[1];
            accum[idx][2] += fnrm[2];
        }
    }
    *normals = accum.into_iter().map(normalize3).collect();
}

/// Blits `src` (bilinearly/nearest resampled) into an RGBA8 atlas buffer at `(ox, oy)` sized `tw x th`.
fn blit_tile(
    atlas: &mut [u8],
    atlas_w: u32,
    ox: u32,
    oy: u32,
    tw: u32,
    th: u32,
    src: Option<&DecodedTexture>,
    repeat: [u32; 2],
    factor: [f32; 4],
    opaque: bool,
) {
    let solid = factor_rgba(factor);
    let aw = atlas_w as usize;
    for y in 0..th {
        let ay = (oy + y) as usize;
        for x in 0..tw {
            let ax = (ox + x) as usize;
            let px = match src {
                Some(t) => {
                    let sx = ((x as u64 * t.width as u64 * repeat[0] as u64 / tw as u64) % t.width as u64) as usize;
                    let sy = ((y as u64 * t.height as u64 * repeat[1] as u64 / th as u64) % t.height as u64) as usize;
                    mul_tint(t.pixels[sy * t.width as usize + sx], factor, opaque)
                }
                None => solid,
            };
            let dst = (ay * aw + ax) * 4;
            atlas[dst..dst + 4].copy_from_slice(&px);
        }
    }
}

/// Parses a built `.glb` and prepares GTA Z-up geometry + a single packed RGBA8 texture.
#[derive(Debug)]
pub struct PreparedNativeAsset {
    pub parts: Vec<PreparedNativeObject>,
    pub orig_verts: usize,
    pub orig_tris: usize,
    pub material_count: usize,
    /// Triangles of backdrop floors left out (`drop_backdrop_floors`).
    pub floor_tris: usize,
}

pub fn prepare_glb_for_native(glb_bytes: &[u8]) -> Result<PreparedNativeAsset, GlbError> {
    let asset = GlbAsset::from_bytes_with_coords(glb_bytes, CoordSystem::GltfYUp)?;
    prepare_asset_parts(&asset)
}

/// Group by material and split large draws without collapsing positions, normals or UVs.
///
/// Every draw needs a stock prop of its own to borrow, and suitable props are scarce, so the draws
/// are packed as full as the game allows: textured materials share atlas draws (at most
/// `MAX_ATLAS_MATERIALS` pictures each), plain-coloured materials share draws of their own (an
/// 8-pixel tile each, so they never shrink a picture), and each draw is filled up to the vertex,
/// triangle and meshlet limits rather than cut in halves.
fn prepare_asset_parts(asset: &GlbAsset) -> Result<PreparedNativeAsset, GlbError> {
    let mut by_material: BTreeMap<u16, Vec<[u32; 3]>> = BTreeMap::new();
    for (i, tri) in asset.indices.chunks_exact(3).enumerate() {
        if tri.iter().any(|&v| v as usize >= asset.positions.len()) || tri[0] == tri[1] || tri[1] == tri[2] || tri[0] == tri[2] {
            continue;
        }
        let mat = asset.triangle_materials.get(i).copied().unwrap_or(u16::MAX);
        by_material.entry(mat).or_default().push([tri[0], tri[1], tri[2]]);
    }
    let material_count = by_material.len();
    let floor_tris = drop_backdrop_floors(asset, &mut by_material);
    // Textured materials whose UVs repeat too often for an atlas tile keep a texture of their own.
    let mut pictured = Vec::new();
    let mut plain = Vec::new();
    let mut isolated = Vec::new();
    for (mat, tris) in by_material {
        let maps = material_has_maps(asset, mat);
        let own = maps && atlas_uv_span(tris.iter().flatten().filter_map(|&i| asset.uvs.get(i as usize).copied())).is_none();
        let seq = if own { isolated.push(Vec::new()); isolated.last_mut().unwrap() } else if maps { &mut pictured } else { &mut plain };
        seq.extend(tris.into_iter().map(|t| (mat, t)));
    }
    let mut parts = Vec::new();
    for seq in core::iter::once(&pictured).chain(core::iter::once(&plain)).chain(isolated.iter()) {
        pack_sequence(asset, seq, &mut parts)?;
    }
    // Assemble the highest feature first so tall props immediately have a useful native preview.
    let top = |p: &PreparedNativeObject| p.positions_gta.iter().fold(f32::MIN, |z, v| z.max(v[2]));
    parts.sort_by(|a, b| top(b).total_cmp(&top(a)));
    if parts.is_empty() {
        return Err(GlbError::EmptyMesh);
    }
    Ok(PreparedNativeAsset { parts, orig_verts: asset.positions.len(), orig_tris: asset.indices.len() / 3, material_count, floor_tris })
}

/// Leaves out a model's backdrop floor: a material that is flat (glTF Y), lies at the model's base and reaches far
/// past everything else (the Kennedy diorama's 120 m `Ground_Material` under an 8 m crawler, 2026-12-19). In the game
/// it is a slab over the street many times the object's size, and drawn through a borrowed prop it showed as a wall.
fn drop_backdrop_floors(asset: &GlbAsset, by_material: &mut BTreeMap<u16, Vec<[u32; 3]>>) -> usize {
    let bounds = |tris: &[[u32; 3]]| {
        let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
        for p in tris.iter().flatten().filter_map(|&i| asset.positions.get(i as usize)) {
            for k in 0..3 { lo[k] = lo[k].min(p[k]); hi[k] = hi[k].max(p[k]); }
        }
        (lo, hi)
    };
    let all: Vec<(u16, ([f32; 3], [f32; 3]))> = by_material.iter().map(|(&m, t)| (m, bounds(t))).collect();
    let mut gone = Vec::new();
    for &(m, (lo, hi)) in &all {
        let (mut rlo, mut rhi) = ([f32::MAX; 3], [f32::MIN; 3]);
        for &(o, (l, h)) in &all {
            if o == m { continue; }
            for k in 0..3 { rlo[k] = rlo[k].min(l[k]); rhi[k] = rhi[k].max(h[k]); }
        }
        if rlo[0] > rhi[0] { continue; }
        let span = |lo: [f32; 3], hi: [f32; 3]| (hi[0] - lo[0]).max(hi[2] - lo[2]);
        let (own, rest) = (span(lo, hi), span(rlo, rhi).max(0.01));
        let height = (rhi[1] - rlo[1]).max(0.01);
        let flat = hi[1] - lo[1] <= 0.002 * own.max(1.0);
        let at_base = lo[1] <= rlo[1] + 0.05 * height;
        if flat && at_base && own >= 4.0 * rest {
            gone.push(m);
        }
    }
    let mut n = 0;
    for m in gone {
        if let Some(t) = by_material.remove(&m) {
            n += t.len();
        }
    }
    n
}

/// Cuts one run of triangles into as few draws as fit: each draw takes as many triangles as the
/// vertex/triangle caps allow, and gives back its tail (a fifth at a time) if the meshlet buffer
/// would overflow. Nothing is dropped.
fn pack_sequence(asset: &GlbAsset, seq: &[(u16, [u32; 3])], parts: &mut Vec<PreparedNativeObject>) -> Result<(), GlbError> {
    let mut start = 0;
    while start < seq.len() {
        let mut seen = alloc::collections::BTreeSet::new();
        let mut pictures = alloc::collections::BTreeSet::new();
        let mut end = start;
        while end < seq.len() && end - start < MAX_NATIVE_TRIS {
            let (mat, tri) = seq[end];
            let new_picture = material_has_maps(asset, mat) && !pictures.contains(&mat);
            if new_picture && pictures.len() >= MAX_ATLAS_MATERIALS { break; }
            let fresh = tri.iter().filter(|&&v| !seen.contains(&(v, mat))).count();
            if seen.len() + fresh > MAX_NATIVE_VERTS { break; }
            for v in tri { seen.insert((v, mat)); }
            if new_picture { pictures.insert(mat); }
            end += 1;
        }
        let mut n = (end - start).max(1);
        loop {
            if let Some(part) = prepare_batch(asset, &seq[start..start + n])? {
                parts.push(part);
                start += n;
                break;
            }
            if n == 1 { return Err(GlbError::InvalidAccessor); }
            n = (n * 4 / 5).max(1).min(n - 1);
        }
    }
    Ok(())
}

fn prepare_batch(asset: &GlbAsset, batch: &[(u16, [u32; 3])]) -> Result<Option<PreparedNativeObject>, GlbError> {
    let mut part = GlbAsset {
        positions: Vec::new(), normals: Vec::new(), tangents: Vec::new(), uvs: Vec::new(), colors: Vec::new(),
        joints: Vec::new(), weights: Vec::new(), indices: Vec::new(), triangle_materials: Vec::new(),
        joint_names: Vec::new(), inverse_bind_matrices: Vec::new(), materials: Vec::new(), coord_system: asset.coord_system,
    };
    let mut vertices = BTreeMap::new();
    let mut materials = BTreeMap::new();
    for &(material, tri) in batch {
        let mat = if let Some(&m) = materials.get(&material) { m } else {
            let m = part.materials.len() as u16;
            part.materials.push(asset.materials.get(material as usize).cloned().unwrap_or_default());
            materials.insert(material, m);
            m
        };
        part.triangle_materials.push(mat);
        for index in tri {
            let local = *vertices.entry((index, mat)).or_insert_with(|| {
                let i = index as usize;
                let local = part.positions.len() as u32;
                part.positions.push(asset.positions[i]);
                if !asset.normals.is_empty() { part.normals.push(asset.normals.get(i).copied().unwrap_or([0.0; 3])); }
                if !asset.uvs.is_empty() { part.uvs.push(asset.uvs.get(i).copied().unwrap_or([0.0; 2])); }
                if !asset.colors.is_empty() { part.colors.push(asset.colors.get(i).copied().unwrap_or([255; 4])); }
                local
            });
            part.indices.push(local);
        }
    }
    let positions: Vec<_> = part.positions.iter().copied().map(gltf_to_gta_pos).collect();
    if positions.len() > MAX_NATIVE_VERTS || !object_meshlet_offsets_fit(&positions, &part.indices) {
        return Ok(None);
    }
    prepare_asset_for_native(&part).map(Some)
}

/// Prepares an already-parsed Y-up [`GlbAsset`] for [`viper::native_mesh::NativeObjectMeshSwap`].
pub fn prepare_asset_for_native(asset: &GlbAsset) -> Result<PreparedNativeObject, GlbError> {
    if asset.positions.is_empty() || asset.indices.len() < 3 {
        return Err(GlbError::EmptyMesh);
    }
    let orig_verts = asset.positions.len();
    let orig_tris = asset.indices.len() / 3;

    // Collect distinct material indices referenced by triangles.
    let mut mat_slots: Vec<u16> = Vec::new();
    let tri_count = asset.indices.len() / 3;
    for t in 0..tri_count {
        let m = asset.triangle_materials.get(t).copied().unwrap_or(u16::MAX);
        if !mat_slots.contains(&m) {
            mat_slots.push(m);
        }
    }
    if mat_slots.is_empty() {
        mat_slots.push(u16::MAX);
    }

    // Transform geometry to GTA Z-up model space: (-gx, gz, gy).
    let mut positions: Vec<[f32; 3]> = asset.positions.iter().map(|&p| gltf_to_gta_pos(p)).collect();
    let mut normals: Vec<[f32; 3]> = asset.normals.iter().map(|&n| gltf_to_gta_normal(n)).collect();
    let mut uvs: Vec<[f32; 2]> = if asset.uvs.len() == orig_verts {
        asset.uvs.clone()
    } else {
        vec![[0.0, 0.0]; orig_verts]
    };
    let mut colors: Vec<[u8; 4]> = if asset.colors.len() == orig_verts {
        asset.colors.clone()
    } else {
        vec![[255, 255, 255, 255]; orig_verts]
    };
    let mut indices: Vec<u32> = Vec::with_capacity(asset.indices.len());
    let mut vert_mats: Vec<u16> = vec![mat_slots[0]; orig_verts];

    ensure_normals(&positions, &mut normals, &asset.indices);

    if mat_slots.len() == 1 {
        for tri in asset.indices.chunks_exact(3) {
            let (a, b, c) = (tri[0], tri[1], tri[2]);
            if (a as usize) < orig_verts && (b as usize) < orig_verts && (c as usize) < orig_verts && a != b && b != c && a != c {
                indices.push(a);
                indices.push(b);
                indices.push(c);
            }
        }
    } else {
        // Split vertices shared by triangles with different materials so each vertex maps to one atlas cell.
        let mut assigned: Vec<Option<u16>> = vec![None; orig_verts];
        let mut split_map: BTreeMap<(u32, u16), u32> = BTreeMap::new();
        for t in 0..tri_count {
            let a = asset.indices[t * 3];
            let b = asset.indices[t * 3 + 1];
            let c = asset.indices[t * 3 + 2];
            if (a as usize) >= orig_verts || (b as usize) >= orig_verts || (c as usize) >= orig_verts || a == b || b == c || a == c {
                continue;
            }
            let m = asset.triangle_materials.get(t).copied().unwrap_or(u16::MAX);
            for v in [a, b, c] {
                let vi = v as usize;
                let out_v = match assigned[vi] {
                    None => {
                        assigned[vi] = Some(m);
                        vert_mats[vi] = m;
                        v
                    }
                    Some(prev) if prev == m => v,
                    Some(_) => {
                        if let Some(&dup) = split_map.get(&(v, m)) {
                            dup
                        } else {
                            let dup = positions.len() as u32;
                            positions.push(positions[vi]);
                            normals.push(normals[vi]);
                            uvs.push(uvs[vi]);
                            colors.push(colors[vi]);
                            vert_mats.push(m);
                            split_map.insert((v, m), dup);
                            dup
                        }
                    }
                };
                indices.push(out_v);
            }
        }
    }

    if indices.len() < 3 {
        return Err(GlbError::EmptyMesh);
    }

    if positions.len() > MAX_NATIVE_VERTS || indices.len() / 3 > MAX_NATIVE_TRIS {
        return Err(GlbError::InvalidAccessor);
    }

    let spans: Vec<AtlasUv> = mat_slots.iter().map(|&mat| {
        if material_has_maps(asset, mat) && mat_slots.len() > 1 {
            atlas_uv_span(uvs.iter().zip(&vert_mats).filter_map(|(&uv, &m)| (m == mat).then_some(uv)))
                .ok_or(GlbError::InvalidAccessor)
        } else { Ok(AtlasUv::default()) }
    }).collect::<Result<_, _>>()?;

    // Build albedo texture (single texture directly, or grid atlas for multi-material GLBs).
    let (tex_width, tex_height, tex_rgba) = if mat_slots.len() == 1 {
        let mat = (mat_slots[0] != u16::MAX)
            .then(|| asset.materials.get(mat_slots[0] as usize))
            .flatten();
        let factor = mat.map_or([1.0, 1.0, 1.0, 1.0], |m| m.base_color_factor);
        let opaque = mat.map_or(true, |m| m.alpha_mode == viper::glb::AlphaMode::Opaque);
        let decoded = mat
            .and_then(|m| m.base_color_image.as_ref())
            .and_then(|img| decode_image_rgba8_max(&img.bytes, MAX_SINGLE_TEX));
        if let Some(t) = decoded {
            let mut rgba = Vec::with_capacity(t.pixels.len() * 4);
            for &px in &t.pixels {
                rgba.extend_from_slice(&mul_tint(px, factor, opaque));
            }
            (t.width, t.height, rgba)
        } else {
            let has_varied_vcol = !asset.colors.is_empty()
                && colors.iter().any(|&c| c != colors[0]);
            if has_varied_vcol {
                let (pal, slots) = build_color_palette(&colors);
                for (i, &k) in slots.iter().enumerate() {
                    if let Some(uv) = uvs.get_mut(i) {
                        *uv = [(k as f32 + 0.5) / 256.0, 0.5];
                    }
                }
                let mut rgba = Vec::with_capacity(256 * 2 * 4);
                for _row in 0..2 {
                    for k in 0..256 {
                        let px = pal.get(k).copied().unwrap_or(factor_rgba(factor));
                        rgba.extend_from_slice(&mul_tint(px, factor, true));
                    }
                }
                (256, 2, rgba)
            } else {
                let c = factor_rgba(factor);
                let mut rgba = Vec::with_capacity(4 * 4 * 4);
                for _ in 0..16 {
                    rgba.extend_from_slice(&c);
                }
                (4, 4, rgba)
            }
        }
    } else {
        let count = mat_slots.len();
        let mut grid = 1u32;
        while (grid * grid) as usize <= count - 1 {
            grid += 1;
        }
        let textured = mat_slots.iter().any(|&m| material_has_maps(asset, m));
        // As large as the largest picture needs (times its repeats), never more than the atlas allows.
        let wanted = mat_slots.iter().zip(&spans)
            .filter(|(&m, _)| material_has_maps(asset, m))
            .map(|(&m, span)| picture_side(asset, m).saturating_mul(span.repeat[0].max(span.repeat[1])))
            .max()
            .unwrap_or(16);
        let tile = if textured { (MAX_ATLAS_DIM / grid).min(wanted.next_power_of_two()).clamp(16, 2048) } else { 8 };
        let atlas_w = grid * tile;
        let atlas_h = grid * tile;
        let mut atlas = vec![255u8; (atlas_w as usize) * (atlas_h as usize) * 4];

        for (slot_idx, &mat_id) in mat_slots.iter().enumerate() {
            let col = (slot_idx as u32) % grid;
            let row = (slot_idx as u32) / grid;
            let mat = (mat_id != u16::MAX)
                .then(|| asset.materials.get(mat_id as usize))
                .flatten();
            let factor = mat.map_or([1.0, 1.0, 1.0, 1.0], |m| m.base_color_factor);
            let opaque = mat.map_or(true, |m| m.alpha_mode == viper::glb::AlphaMode::Opaque);
            let decoded = mat
                .and_then(|m| m.base_color_image.as_ref())
                .and_then(|img| decode_image_rgba8_max(&img.bytes, tile / spans[slot_idx].repeat[0].max(spans[slot_idx].repeat[1])));
            blit_tile(
                &mut atlas,
                atlas_w,
                col * tile,
                row * tile,
                tile,
                tile,
                decoded.as_ref(),
                spans[slot_idx].repeat,
                factor,
                opaque,
            );
        }

        // Remap each vertex's UV into its material's atlas tile with a 0.5-texel margin.
        let inv_grid = 1.0 / (grid as f32);
        let pad = 0.5 / (tile as f32);
        let inner = (1.0 - 2.0 * pad).max(0.0);
        for (vi, uv) in uvs.iter_mut().enumerate() {
            let mat_id = vert_mats.get(vi).copied().unwrap_or(mat_slots[0]);
            let slot_idx = mat_slots.iter().position(|&m| m == mat_id).unwrap_or(0);
            let col = (slot_idx as u32) % grid;
            let row = (slot_idx as u32) / grid;
            let span = spans[slot_idx];
            let u = clamp01((uv[0] - span.origin[0]) / span.repeat[0] as f32) * inner + pad;
            let v = clamp01((uv[1] - span.origin[1]) / span.repeat[1] as f32) * inner + pad;
            uv[0] = (col as f32 + u) * inv_grid;
            uv[1] = (row as f32 + v) * inv_grid;
        }

        (atlas_w, atlas_h, atlas)
    };

    let normal_tex = if mat_slots.len() == 1 {
        asset.materials.get(mat_slots[0] as usize).and_then(|m| m.normal_image.as_ref())
            .and_then(|img| decode_image_rgba8_max(&img.bytes, MAX_SINGLE_TEX))
            .map(|tex| (tex.width, tex.height, tex.pixels.into_iter().flatten().collect()))
    } else if mat_slots.iter().any(|&m| asset.materials.get(m as usize).is_some_and(|m| m.normal_image.is_some())) {
        let mut grid = 1u32;
        while ((grid * grid) as usize) < mat_slots.len() { grid += 1; }
        let tile = tex_width / grid;
        let mut atlas = vec![0u8; tex_rgba.len()];
        for (i, &m) in mat_slots.iter().enumerate() {
            let decoded = asset.materials.get(m as usize).and_then(|m| m.normal_image.as_ref())
                .and_then(|img| decode_image_rgba8_max(&img.bytes, tile / spans[i].repeat[0].max(spans[i].repeat[1])));
            let factor = if decoded.is_some() { [1.0; 4] } else { [0.5, 0.5, 1.0, 1.0] };
            blit_tile(&mut atlas, tex_width, (i as u32 % grid) * tile, (i as u32 / grid) * tile, tile, tile, decoded.as_ref(), spans[i].repeat, factor, true);
        }
        Some((tex_width, tex_height, atlas))
    } else { None };

    Ok(PreparedNativeObject {
        positions_gta: positions,
        normals_gta: normals,
        uvs,
        colors,
        indices,
        tex_width,
        tex_height,
        tex_rgba,
        normal_tex,
        material_count: mat_slots.len(),
        orig_verts,
        orig_tris,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use viper::glb::GlbMaterial;

    #[test]
    fn gltf_to_gta_preserves_right_handed_basis() {
        // glTF +Y (up) -> GTA +Z (up)
        assert_eq!(gltf_to_gta_pos([0.0, 2.0, 0.0]), [0.0, 0.0, 2.0]);
        // glTF +Z (forward) -> GTA +Y (forward)
        assert_eq!(gltf_to_gta_pos([0.0, 0.0, 3.0]), [0.0, 3.0, 0.0]);
        // glTF -X (right) -> GTA +X (right)
        assert_eq!(gltf_to_gta_pos([-1.5, 0.0, 0.0]), [1.5, 0.0, 0.0]);
    }

    #[test]
    fn multi_material_splits_shared_vertices_and_packs_atlas() {
        let asset = GlbAsset {
            positions: vec![
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [1.0, 1.0, 0.0],
            ],
            normals: vec![[0.0, 0.0, 1.0]; 4],
            tangents: Vec::new(),
            uvs: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]],
            colors: Vec::new(),
            joints: Vec::new(),
            weights: Vec::new(),
            // Two triangles sharing vertices 1 and 2, with different materials 0 and 1.
            indices: vec![0, 1, 2, 2, 1, 3],
            triangle_materials: vec![0, 1],
            joint_names: Vec::new(),
            inverse_bind_matrices: Vec::new(),
            materials: vec![
                GlbMaterial { base_color_factor: [1.0, 0.0, 0.0, 1.0], ..Default::default() },
                GlbMaterial { base_color_factor: [0.0, 0.0, 1.0, 1.0], ..Default::default() },
            ],
            coord_system: CoordSystem::GltfYUp,
        };
        let prep = prepare_asset_for_native(&asset).expect("prepare multi-mat");
        assert_eq!(prep.material_count, 2);
        // Shared vertices 1 & 2 must be duplicated so each triangle owns its atlas cell.
        assert_eq!(prep.positions_gta.len(), 6);
        assert_eq!(prep.indices.len(), 6);
        // 2x2 grid atlas -> red in top-left cell (0,0), blue in top-right cell (1,0).
        assert_eq!(prep.tex_width, prep.tex_height);
        assert_eq!(prep.tex_rgba.len(), (prep.tex_width * prep.tex_height * 4) as usize);
        assert_eq!(&prep.tex_rgba[0..4], &[255, 0, 0, 255]);
        let half_x = (prep.tex_width / 2) as usize;
        assert_eq!(&prep.tex_rgba[half_x * 4..half_x * 4 + 4], &[0, 0, 255, 255]);
        // Triangle 0 vertices stay in U in [0, 0.5], triangle 1 vertices land in U in [0.5, 1.0].
        for &vi in &prep.indices[0..3] {
            assert!(prep.uvs[vi as usize][0] < 0.5);
        }
        for &vi in &prep.indices[3..6] {
            assert!(prep.uvs[vi as usize][0] > 0.5);
        }
    }

    #[test]
    fn smoke_real_custom_objects_keep_their_triangles_if_present() {
        let Ok(appdata) = std::env::var("APPDATA") else { return };
        let objects_dir = std::path::PathBuf::from(appdata)
            .join("com.furrvi.launcher")
            .join("studio")
            .join("objects");
        let Ok(entries) = std::fs::read_dir(&objects_dir) else { return };
        for entry in entries.flatten() {
            // the game copy when the Studio made one, as the trainer reads it
            let build = entry.path().join("build");
            let Ok(bytes) = std::fs::read(build.join("native.glb")).or_else(|_| std::fs::read(build.join("model.glb"))) else { continue };
            let prep = prepare_glb_for_native(&bytes).expect("real built GLB must prep cleanly");
            assert!(!prep.parts.is_empty());
            let triangles = prep.parts.iter().map(|p| p.indices.len() / 3).sum::<usize>();
            assert_eq!(triangles + prep.floor_tris, prep.orig_tris);
            std::println!("{}: {} triangles in {} native draws", entry.file_name().to_string_lossy(), triangles, prep.parts.len());
            for part in &prep.parts {
                std::println!("  part: {} tris, {} verts, {} mat(s), {}x{} texture", part.indices.len() / 3, part.positions_gta.len(), part.material_count, part.tex_width, part.tex_height);
                assert!(part.positions_gta.len() <= MAX_NATIVE_VERTS);
                assert!(part.indices.len() / 3 <= MAX_NATIVE_TRIS);
                assert!(object_meshlet_offsets_fit(&part.positions_gta, &part.indices));
                assert!(part.tex_width >= 4 && part.tex_height >= 4);
                assert_eq!(part.tex_rgba.len(), (part.tex_width * part.tex_height * 4) as usize);
            }
        }
    }
}
