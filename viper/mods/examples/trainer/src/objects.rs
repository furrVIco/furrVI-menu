//! FurrVI Object Spawner — in-game runtime, native RAGE9 object entity swap, FCOL1 collision
//! engine, placement mode, and F4 -> Objects menu.
//!
//! Reads the launcher's built object store (`%APPDATA%\com.furrvi.launcher\studio\objects\`):
//! - `manifest.txt` (`FURROBJ1` header + `<id>\t<stamp>\t<physics>\t<name>` per built object)
//! - `<id>\build\meta.txt` (bounds, physics, collider metadata)
//! - `<id>\build\model.glb`
//! - `<id>\build\collision.bin` (`FCOL1` binary collision shapes: sphere, OBB box, capsule, convex, trimesh)
//!
//! Rendering modes:
//! - **Native entity (default):** spawns a real GTA VI `CObject` from a loaded rigid prop host and
//!   swaps its native `rmcDrawable` geometry (`sgaBuffer` VB + meshlets), LODs, AABB, and shader
//!   textures via [`viper::native_mesh::NativeObjectMeshSwap`]. Custom objects receive real game
//!   lighting, shadows, depth occlusion, and full camera orbit. Multiple instances of the same
//!   custom object share one host per bounded draw; deleting the last instance restores the host drawables.
//! - **D3D12 overlay / host scene3d (fallback or user toggle):** used when native mode is toggled
//!   off or if no suitable live prop host is loaded in the current area.
//!
//! Writes `<store>\runtime.txt` heartbeat so the launcher knows which built objects are loaded live.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::f32::consts::PI;

use viper::__private::rt::command::{self as raw, Args, Handle};
use viper::__private::rt::link::game_addr;
use viper::__private::rt::{engine, math, sys};
use viper::menu::{Menu, Page, Row};
use viper::native_mesh::{self, NativeObjectMeshSwap};
use viper::scene3d::{self, Instance, SceneCamera};
use viper::{Flow, Game, Model, Rotation, TaskId, Vec3};

use crate::cast_data::CAST;
use crate::character;
use crate::obj_fallback_d3d12 as fallback_d3d12;
use crate::obj_native_prep::{prepare_glb_for_native, PreparedNativeAsset, PreparedNativeObject};

pub const PAGE_ROOT: u32 = 860;
pub const PAGE_CUSTOM: u32 = 861;
pub const PAGE_ASSET: u32 = 862;
pub const PAGE_PLACE: u32 = 863;
pub const PAGE_SPAWNED: u32 = 864;
pub const PAGE_EDIT: u32 = 865;
pub const PAGE_STOCK: u32 = 866;
pub const PAGE_PED_SPAWN: u32 = 867;
pub const PAGE_PED_CAST: u32 = 868;

const STORE_REL: &str = "\\com.furrvi.launcher\\studio\\objects";
const MAX_PLACEMENTS_FILE: usize = 256 * 1024;
const MAX_MANIFEST: usize = 512 * 1024;
const MAX_GLB: usize = 64 * 1024 * 1024;
const MAX_COL: usize = 16 * 1024 * 1024;
const TICK_MS: u64 = 16;
const HEARTBEAT_MS: u64 = 4_000;
const GRAVITY: f32 = 9.81;
const PED_RADIUS: f32 = 0.38;
const PED_FEET_BELOW_CENTER: f32 = 0.95;
const PED_SPAWN_WAIT_MS: u64 = 25_000;
/// Wait up to ~2.4 s (150 ticks at 16 ms) for a freshly created `CObject` to attach its drawable.
const MAX_DRAWABLE_WAIT_TICKS: u16 = 150;
const MAX_HOST_WAIT_MS: u64 = 20_000;
/// Pieces whose picture is at most this many pixels a side are flat-colour atlases (the shuttle's are 16-32 px): they
/// take tiny-palette hosts first, keeping clean hosts for pictured pieces (Gary went neon on a tinted host, 2026-12-19).
const FLAT_PIECE_MAX_TEX: u32 = 128;
/// Loaded, one-geometry prop repeatedly verified with Gary and the Kennedy shuttle in this title build.
const PROVEN_OBJECT_HOST: u64 = 0x1b6999af2b8ce912;

// Corroborated GTA VI (1.0.2.1) entity native hashes resolved dynamically at runtime.
const HASH_FREEZE_ENTITY_POSITION: u64 = 0x294E_68AB_8261_0485;
const HASH_SET_ENTITY_COLLISION: u64 = 0xF6BA_C473_0990_7DF6;
const HASH_SET_ENTITY_COORDS_NO_OFFSET: u64 = 0x53E2_5C7A_DC65_CCAE;
const HASH_SET_ENTITY_ROTATION: u64 = 0x0121_BBE1_6337_CEB2;
const HASH_SET_ENTITY_AS_MISSION_ENTITY: u64 = 0xF7D1_A791_23E6_3D77;
const HASH_SET_ENTITY_LOD_DIST: u64 = 0x5837_8840_A04B_F80F;

#[derive(Default)]
struct EntityNatives {
    resolved: bool,
    freeze_pos: Option<usize>,
    set_collision: Option<usize>,
    set_coords_no_offset: Option<usize>,
    set_rotation: Option<usize>,
    set_mission_entity: Option<usize>,
    set_lod_dist: Option<usize>,
}

impl EntityNatives {
    fn ensure(&mut self) {
        if self.resolved {
            return;
        }
        self.resolved = true;
        // SAFETY: runs on VIper's home thread inside the verified game image.
        let idx = unsafe { raw::index_running_game() };
        let find = |hash: u64| {
            idx.binary_search_by_key(&hash, |e| e.0)
                .ok()
                .map(|i| game_addr(idx[i].1))
        };
        self.freeze_pos = find(HASH_FREEZE_ENTITY_POSITION);
        self.set_collision = find(HASH_SET_ENTITY_COLLISION);
        self.set_coords_no_offset = find(HASH_SET_ENTITY_COORDS_NO_OFFSET);
        self.set_rotation = find(HASH_SET_ENTITY_ROTATION);
        self.set_mission_entity = find(HASH_SET_ENTITY_AS_MISSION_ENTITY);
        self.set_lod_dist = find(HASH_SET_ENTITY_LOD_DIST);
        viper::log!(
            "objects: entity natives resolved freeze={} col={} coords={} rot={} mission={} lod={}",
            self.freeze_pos.is_some(),
            self.set_collision.is_some(),
            self.set_coords_no_offset.is_some(),
            self.set_rotation.is_some(),
            self.set_mission_entity.is_some(),
            self.set_lod_dist.is_some(),
        );
    }

    fn freeze(&mut self, h: Handle, toggle: bool) {
        self.ensure();
        if let Some(f) = self.freeze_pos {
            let mut a = Args::new();
            a.handle(h).bool(toggle);
            unsafe { raw::invoke(f, &a, 0) };
        }
    }

    fn set_collision(&mut self, h: Handle, enabled: bool) {
        self.ensure();
        if let Some(f) = self.set_collision {
            let mut a = Args::new();
            a.handle(h).bool(enabled).bool(false).bool(false);
            unsafe { raw::invoke(f, &a, 0) };
        }
    }

    fn set_coords_no_offset(&mut self, h: Handle, pos: Vec3) {
        self.ensure();
        if let Some(f) = self.set_coords_no_offset {
            let mut a = Args::new();
            a.handle(h).vec3(pos).bool(false).bool(false).bool(false).f32(-1.0);
            unsafe { raw::invoke(f, &a, 0) };
        }
    }

    fn set_rotation(&mut self, h: Handle, pitch_deg: f32, roll_deg: f32, yaw_deg: f32) {
        self.ensure();
        if let Some(f) = self.set_rotation {
            let mut a = Args::new();
            a.handle(h).vec3(Vec3::new(pitch_deg, roll_deg, yaw_deg)).i32(2).bool(true);
            unsafe { raw::invoke(f, &a, 0) };
        }
    }

    fn set_mission_entity(&mut self, h: Handle) {
        self.ensure();
        if let Some(f) = self.set_mission_entity {
            let mut a = Args::new();
            a.handle(h).bool(true).bool(true);
            unsafe { raw::invoke(f, &a, 0) };
        }
    }

    fn set_lod_dist(&mut self, h: Handle, dist: i32) {
        self.ensure();
        if let Some(f) = self.set_lod_dist {
            let mut a = Args::new();
            a.handle(h).i32(dist);
            unsafe { raw::invoke(f, &a, 0) };
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PhysicsMode {
    Static,
    Dynamic,
    Decorative,
    Frozen,
}

impl PhysicsMode {
    pub fn parse(s: &str) -> Self {
        match s.trim() {
            "dynamic" => Self::Dynamic,
            "decorative" => Self::Decorative,
            "frozen" => Self::Frozen,
            _ => Self::Static,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Static => "Static",
            Self::Dynamic => "Dynamic",
            Self::Decorative => "Decorative",
            Self::Frozen => "Frozen",
        }
    }
}

#[derive(Clone, Debug)]
pub enum ColShape {
    Sphere { center: Vec3, radius: f32 },
    Box { center: Vec3, half: Vec3, basis: [Vec3; 3] },
    Capsule { a: Vec3, b: Vec3, radius: f32 },
    Convex { planes: Vec<[f32; 4]> },
    Mesh { verts: Vec<Vec3>, tris: Vec<[u32; 3]> },
}

#[derive(Clone, Debug)]
pub struct Fcol {
    pub bounds_min: Vec3,
    pub bounds_max: Vec3,
    pub shapes: Vec<ColShape>,
}

#[derive(Clone, Debug)]
pub struct AssetEntry {
    pub id: String,
    pub stamp: String,
    pub name: String,
    pub physics: PhysicsMode,
    pub bounds_min: Vec3,
    pub bounds_max: Vec3,
    pub col_mode: String,
    pub collider_count: usize,
    pub slot: Option<u32>,
    pub col: Option<Fcol>,
    pub native_prep: Option<Rc<PreparedNativeAsset>>,
    pub load_error: Option<String>,
}

/// Live native `CObject` handle (`ptr`, `pool_slot`) + host model hash.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeEnt {
    pub ptr: usize,
    pub slot: u32,
    pub host_model: u64,
}

impl NativeEnt {
    fn is_alive(self) -> bool {
        self.ptr != 0 && engine::Pool::Objects.slot_of(self.ptr) == Some(self.slot)
    }

    fn handle(self) -> Option<Handle> {
        if !self.is_alive() {
            return None;
        }
        let h = unsafe { engine::script_handle(self.ptr) };
        (h[0] != 0).then_some(Handle(h))
    }

    fn delete(self) {
        if self.is_alive() {
            unsafe { engine::delete_object(self.ptr) };
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativePart {
    ent: NativeEnt,
    wait_ticks: u16,
    attached: bool,
    texture_ready: bool,
}

#[derive(Clone, Debug, Default)]
pub enum NativeState {
    #[default]
    Overlay,
    /// One game entity per bounded draw, sharing the custom object's transform and lifecycle.
    Parts { parts: Vec<NativePart>, count: usize, maintenance: usize, last_progress_ms: u64 },
}

impl NativeState {
    fn new_parts(count: usize) -> Self {
        Self::Parts { parts: Vec::new(), count, maintenance: 0, last_progress_ms: 0 }
    }

    fn needs_preview(&self) -> bool {
        matches!(self, Self::Overlay) || !self.ready()
    }

    fn progress(&self) -> Option<(usize, usize)> {
        match self {
            Self::Parts { parts, count, .. } if !self.ready() => Some((parts.iter().filter(|p| p.texture_ready).count(), *count)),
            _ => None,
        }
    }

    fn delete(&self) {
        if let Self::Parts { parts, .. } = self {
            for p in parts { p.ent.delete(); }
        }
    }

    fn ready(&self) -> bool {
        match self {
            Self::Overlay => true,
            Self::Parts { parts, count, .. } => parts.len() == *count && parts.iter().all(|p| p.attached && p.texture_ready),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Spawned {
    pub placement_id: Option<String>,
    pub uid: u32,
    pub asset_idx: usize,
    pub asset_id: String,
    pub pos: Vec3,
    pub yaw_deg: f32,
    pub pitch_deg: f32,
    pub roll_deg: f32,
    pub scale: f32,
    pub vel: Vec3,
    pub physics: PhysicsMode,
    pub frozen: bool,
    pub collision_on: bool,
    pub native: NativeState,
    pub dirty_transform: bool,
    /// put down before the ground here was loaded, at this position: set onto it when it is
    pub settle: Option<Vec3>,
}

impl Spawned {
    fn uses_overlay(&self) -> bool {
        self.native.needs_preview()
    }


}

#[derive(Clone, Debug)]
pub struct Placement {
    pub asset_idx: usize,
    pub asset_id: String,
    pub distance: f32,
    pub scale: f32,
    pub yaw_deg: f32,
    pub pitch_deg: f32,
    pub roll_deg: f32,
    pub z_offset: f32,
    pub snap_ground: bool,
    pub valid: bool,
    pub pos: Vec3,
    pub native: NativeState,
    pub dirty_transform: bool,
}

/// Shared native drawable swap for one custom object asset (`asset_id` -> one host prop archetype).
struct NativeAssetSwap {
    asset_id: String,
    host_model: u64,
    swaps: Vec<NativeObjectMeshSwap>,
}

/// Which overlay 3D backend draws fallback/overlay mesh slots.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Renderer {
    #[default]
    None,
    HostScene3d,
    FallbackD3d12,
}

impl Renderer {
    pub fn ready(self) -> bool {
        self != Self::None
    }
}

#[derive(Clone, Debug)]
pub struct PlacementRecord {
    pub id: String, pub asset_id: String, pub enabled: bool, pub pos: Vec3,
    pub yaw_deg: f32, pub pitch_deg: f32, pub roll_deg: f32, pub scale: f32,
    pub snap: bool, pub rev: u64,
}

#[derive(Clone, Copy)]
enum AutoPhase { Pending, Spawned { uid: u32, fails: u8 }, Retry { at_ms: u64, fails: u8 }, Done }

#[derive(Default)]
struct AutoSpawn {
    records: Vec<PlacementRecord>,
    raw: Vec<u8>,
    phases: BTreeMap<String, AutoPhase>,
    next_check_ms: u64,
    next_pump_ms: u64,
    missing_assets: BTreeSet<String>,
}

pub fn parse_placements(text: &str) -> Vec<PlacementRecord> {
    let mut rows = text.trim_start_matches('\u{feff}').lines();
    if rows.next() != Some("FURRPLC1") { return Vec::new(); }
    let mut placements: BTreeMap<String, PlacementRecord> = BTreeMap::new();
    for line in rows {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() != 10 { continue; }
        let valid_id = |id: &str, prefix: &str, min: usize, max: usize| id.starts_with(prefix) &&
            id.len() >= min && id.len() <= max && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_');
        if !valid_id(f[0], "pl_", 4, 64) || !valid_id(f[1], "obj_", 10, 28) ||
            !f[1][4..].bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()) ||
            !matches!(f[2], "0" | "1") || !matches!(f[8], "0" | "1") { continue; }
        let xyz: Vec<&str> = f[3].split(',').collect();
        if xyz.len() != 3 { continue; }
        let finite = |v: &str| v.parse::<f32>().ok().filter(|n| n.is_finite());
        let (Some(x), Some(y), Some(z), Some(yaw), Some(pitch), Some(roll), Some(scale), Ok(rev)) =
            (finite(xyz[0]), finite(xyz[1]), finite(xyz[2]), finite(f[4]), finite(f[5]), finite(f[6]), finite(f[7]), f[9].parse::<u64>()) else { continue; };
        if placements.get(f[0]).is_some_and(|r| r.rev >= rev) { continue; }
        let rec = PlacementRecord { id: String::from(f[0]), asset_id: String::from(f[1]), enabled: f[2] == "1",
            pos: Vec3::new(x,y,z), yaw_deg: wrap_deg(yaw.clamp(-36000.0, 36000.0)), pitch_deg: pitch.clamp(-360.0, 360.0), roll_deg: roll.clamp(-360.0, 360.0), scale: scale.clamp(0.05,25.0), snap: f[8] == "1", rev };
        placements.insert(rec.id.clone(), rec);
    }
    placements.into_values().collect()
}

/// Studio placements are single-player only: a FasterMP game never spawns them, whichever build runs it. Known by
/// the launcher's join marker (SIXM_LAUNCH_JOIN, set for that game process only) or by FasterMP's DLLs in the
/// process (a game started outside the launcher). The launcher keeps the menu out of FasterMP games anyway; this is
/// the second guard.
fn placements_allowed() -> bool {
    // the runtime's own module walk: a VIper mod imports nothing from the OS (viper patch refuses it)
    #[cfg(not(test))]
    if ["sixm.dll", "sixm_host.dll"].iter().any(|n| unsafe { viper::__private::rt::win32::find_module(n) }.is_some()) {
        return false;
    }
    sys::env_var("SIXM_LAUNCH_JOIN").is_none()
}

fn autospawn_reload(g: &Game<'_>, s: &mut State, now: u64) {
    if now < s.autospawn.next_check_ms { return; }
    if !placements_allowed() {
        if s.autospawn.next_check_ms == 0 { viper::log!("objects: placements off in a FasterMP game"); }
        s.autospawn.next_check_ms = u64::MAX;
        s.autospawn.records.clear();
        return;
    }
    s.autospawn.next_check_ms = now.saturating_add(HEARTBEAT_MS);
    let bytes = store_path("placements.txt").and_then(|p| sys::read_file(&p, MAX_PLACEMENTS_FILE)).unwrap_or_default();
    if bytes == s.autospawn.raw { return; }
    let records = parse_placements(&String::from_utf8_lossy(&bytes));
    let mut phases = BTreeMap::new();
    let mut removed = false;
    s.spawned.retain(|sp| {
        let Some(id) = &sp.placement_id else { return true; };
        let old = s.autospawn.records.iter().find(|r| &r.id == id);
        let new = records.iter().find(|r| &r.id == id);
        let keep = matches!((old,new), (Some(a), Some(b)) if a.rev == b.rev && b.enabled);
        if !keep { sp.native.delete(); removed = true; }
        keep
    });
    for rec in &records {
        let same = s.autospawn.records.iter().any(|r| r.id == rec.id && r.rev == rec.rev);
        let phase = if !rec.enabled { AutoPhase::Done } else if same {
            s.autospawn.phases.get(&rec.id).copied().unwrap_or(AutoPhase::Pending)
        } else { AutoPhase::Pending };
        phases.insert(rec.id.clone(), phase);
    }
    if removed { gc_unused_native_swaps(g,s); s.version = s.version.wrapping_add(1); }
    viper::log!("objects: placements loaded {} ({} enabled)", records.len(), records.iter().filter(|r| r.enabled).count());
    s.autospawn.raw = bytes;
    s.autospawn.next_pump_ms = 0;
    s.autospawn.missing_assets.clear();
    s.autospawn.records = records;
    s.autospawn.phases = phases;
}

fn auto_placement_position(
    rec: &PlacementRecord, player: Vec3, bounds_min: Vec3, bounds_max: Vec3,
    ground: impl FnOnce(Vec3) -> Option<(f32, bool)>,
) -> Option<(Vec3, bool)> {
    let mut pos = rec.pos;
    let mut unsettled = false;
    if rec.snap {
        // A remote placement's height hint, not the player's height, belongs to this terrain.
        (pos.z, unsettled) = placement_ground(rec, ground(pos))?;
    }
    let local = world_to_local(player, pos, basis_from_euler(rec.yaw_deg, rec.pitch_deg, rec.roll_deg), rec.scale);
    let margin = 1.2 / rec.scale;
    let overlaps_player = local.x >= bounds_min.x-margin && local.x <= bounds_max.x+margin &&
        local.y >= bounds_min.y-margin && local.y <= bounds_max.y+margin &&
        local.z >= bounds_min.z-margin && local.z <= bounds_max.z+margin;
    if overlaps_player { None } else { Some((pos, unsettled)) }
}

fn autospawn_tick(g: &Game<'_>, s: &mut State, now: u64) {
    if now < s.autospawn.next_pump_ms || s.autospawn.records.is_empty() { return; }
    s.autospawn.next_pump_ms = now.saturating_add(250);
    settle_placements(s);
    let Ok(player) = g.player().and_then(|p| p.position()) else { return; };
    let mut candidates: Vec<(f32, usize)> = s.autospawn.records.iter().enumerate().filter(|(_,r)| r.enabled)
        .map(|(i,r)| { let d = r.pos - player; (d.x*d.x + d.y*d.y, i) }).collect();
    candidates.sort_by(|a,b| a.0.total_cmp(&b.0));
    let active = s.spawned.iter().filter(|sp| sp.native.progress().is_some()).count();
    let mut removed = false;
    // Nearby placements get priority, but distance never blocks a saved placement.
    for (_, i) in candidates {
        let rec = &s.autospawn.records[i];
        let phase = s.autospawn.phases.get(&rec.id).copied().unwrap_or(AutoPhase::Pending);
        let rec = rec.clone();
        let asset_idx = s.assets.iter().position(|a| a.id == rec.asset_id);
        let fails = match phase {
            AutoPhase::Done => continue,
            AutoPhase::Spawned { uid, fails } => {
                if let Some(idx) = s.spawned.iter().position(|sp| sp.uid == uid) {
                    if matches!(s.spawned[idx].native, NativeState::Overlay) && asset_idx.is_some_and(|n| s.assets[n].native_prep.is_some()) {
                        let sp = s.spawned.remove(idx);
                        sp.native.delete();
                        removed = true;
                        let next = fails.saturating_add(1);
                        viper::log!("objects: autospawn retry id={} fails={next}", rec.id);
                        s.autospawn.phases.insert(rec.id, if next >= 3 { AutoPhase::Done } else { AutoPhase::Retry { at_ms: now+1000, fails: next } });
                    }
                } else {
                    s.autospawn.phases.insert(rec.id, if asset_idx.is_some() { AutoPhase::Done } else { AutoPhase::Pending });
                }
                continue;
            }
            AutoPhase::Retry { at_ms, fails } if now >= at_ms => fails,
            AutoPhase::Retry { .. } => continue,
            AutoPhase::Pending => 0,
        };
        if active >= 2 || s.spawned.len() >= 64 { continue; }
        let Some(idx) = asset_idx else {
            if s.autospawn.missing_assets.insert(rec.id.clone()) {
                viper::log!("objects: autospawn skip id={} reason=missing-asset", rec.id);
            }
            continue;
        };
        s.autospawn.missing_assets.remove(&rec.id);
        let asset = &s.assets[idx];
        if asset.native_prep.is_none() || s.spawned.iter().any(|sp| sp.asset_id == rec.asset_id && sp.native.progress().is_some()) { continue; }
        let rot = [rec.yaw_deg, rec.pitch_deg, rec.roll_deg];
        let level = (rec.pos.z != 0.0).then(|| rec.pos.z + lowest_offset(asset, rot[0], rot[1], rot[2], rec.scale));
        let Some((pos, unsettled)) = auto_placement_position(&rec, player, asset.bounds_min, asset.bounds_max,
            |at| ground_for_asset(asset, at, level, rot, rec.scale)) else { continue; };
        match spawn_instance_locked(s, idx, pos, rec.yaw_deg, rec.pitch_deg, rec.roll_deg, rec.scale, false, None, Some(rec.id.clone())) {
            Ok(uid) => {
                viper::log!("objects: autospawn id={} uid={uid} queued at ({:.2}, {:.2}, {:.2})", rec.id, pos.x, pos.y, pos.z);
                if unsettled { if let Some(sp) = s.spawned.iter_mut().find(|sp| sp.uid == uid) { sp.settle = Some(sp.pos); } }
                s.autospawn.phases.insert(rec.id, AutoPhase::Spawned { uid, fails });
                break; // at most one new assembly per tick
            }
            Err(msg) => {
                let next = fails.saturating_add(1);
                viper::log!("objects: autospawn retry id={} fails={next}: {msg}", rec.id);
                s.autospawn.phases.insert(rec.id, if next >= 3 { AutoPhase::Done } else { AutoPhase::Retry { at_ms: now+1000, fails: next } });
            }
        }
    }
    if removed { gc_unused_native_swaps(g,s); s.version = s.version.wrapping_add(1); }
}

pub struct State {
    autospawn: AutoSpawn,
    pub assets: Vec<AssetEntry>,
    pub spawned: Vec<Spawned>,
    pub next_uid: u32,
    pub selected_asset: Option<usize>,
    pub selected_spawned: Option<u32>,
    pub placement: Option<Placement>,
    pub status: String,
    pub version: u32,
    pub shown_version: u32,
    pub shown_place_valid: Option<bool>,
    pub manifest_raw: Vec<u8>,
    pub renderer: Renderer,
    pub renderer_error: Option<String>,
    pub tex_gen: u32,
    /// Shared flat stand-in pictures for native object swaps (prewarmed once at startup).
    pub object_fallback: viper::native_mesh::ObjectFallbackTextures,
    native_swaps: BTreeMap<String, NativeAssetSwap>,
    host_search: Option<native_mesh::ObjectHostSearch>,
    stock_spawned: Vec<NativeEnt>,
    natives: EntityNatives,
    /// Shared character model table (same source as Player -> Set model).
    character: character::Shared,
    /// Currently filtered `CAST` indices shown on `PAGE_PED_CAST`.
    ped_cast_shown: Vec<usize>,
    /// Current search filter on `PAGE_PED_CAST`.
    ped_cast_filter: String,
    /// Ped addresses spawned from `Ped Spawner` (for `Delete spawned peds`).
    spawned_peds: Vec<usize>,
    /// Active ped spawn request name & polling task, if any.
    ped_spawning: Option<&'static str>,
    ped_spawn_task: Option<TaskId>,
    /// Previous resolved positions for swept trimesh side disambiguation.
    prev_ped_pos: Option<Vec3>,
    prev_veh_pos: Option<Vec3>,
    last_col_log_ms: u64,
    pub started: bool,
    pub last_tick_ms: u64,
    pub last_heartbeat_ms: u64,
}

impl Default for State {
    fn default() -> Self {
        Self {
            autospawn: AutoSpawn::default(),
            assets: Vec::new(),
            spawned: Vec::new(),
            next_uid: 0,
            selected_asset: None,
            selected_spawned: None,
            placement: None,
            status: String::new(),
            version: 0,
            shown_version: 0,
            shown_place_valid: None,
            manifest_raw: Vec::new(),
            renderer: Renderer::None,
            renderer_error: None,
            tex_gen: 0,
            object_fallback: viper::native_mesh::ObjectFallbackTextures::default(),
            native_swaps: BTreeMap::new(),
            host_search: None,
            stock_spawned: Vec::new(),
            natives: EntityNatives::default(),
            character: character::Shared::default(),
            ped_cast_shown: Vec::new(),
            ped_cast_filter: String::new(),
            spawned_peds: Vec::new(),
            ped_spawning: None,
            ped_spawn_task: None,
            prev_ped_pos: None,
            prev_veh_pos: None,
            last_col_log_ms: 0,
            started: false,
            last_tick_ms: 0,
            last_heartbeat_ms: 0,
        }
    }
}

pub type Shared = Rc<RefCell<State>>;

/// Attaches the trainer's shared character model lookup table so the Ped Spawner lists the exact
/// same models as `Player -> Set model`.
pub fn attach_character(st: &Shared, ch: character::Shared) {
    st.borrow_mut().character = ch;
}

// -- small no_std math helpers -------------------------------------------------------------

fn sqrt_f32(x: f32) -> f32 {
    if x <= 0.0 || !x.is_finite() {
        return 0.0;
    }
    let mut g = if x > 1.0 { x * 0.5 } else { 1.0 };
    let mut i = 0;
    while i < 10 {
        g = 0.5 * (g + x / g);
        i += 1;
    }
    g
}

fn wrap_deg(mut a: f32) -> f32 {
    if !a.is_finite() {
        return 0.0;
    }
    while a >= 360.0 {
        a -= 360.0;
    }
    while a < 0.0 {
        a += 360.0;
    }
    a
}

fn deg2rad(d: f32) -> f32 {
    d * (PI / 180.0)
}

fn basis_from_euler(yaw_deg: f32, pitch_deg: f32, roll_deg: f32) -> [Vec3; 3] {
    math::basis_of(Rotation {
        pitch: deg2rad(pitch_deg),
        roll: deg2rad(roll_deg),
        yaw: deg2rad(yaw_deg),
    })
}

fn world_to_local(p: Vec3, origin: Vec3, basis: [Vec3; 3], scale: f32) -> Vec3 {
    let d = p - origin;
    let inv = if scale.abs() > 1e-4 { 1.0 / scale } else { 1.0 };
    Vec3::new(d.dot(basis[0]) * inv, d.dot(basis[1]) * inv, d.dot(basis[2]) * inv)
}

fn local_dir_to_world(v: Vec3, basis: [Vec3; 3]) -> Vec3 {
    basis[0] * v.x + basis[1] * v.y + basis[2] * v.z
}

fn cross(a: Vec3, b: Vec3) -> Vec3 {
    Vec3::new(a.y * b.z - a.z * b.y, a.z * b.x - a.x * b.z, a.x * b.y - a.y * b.x)
}

fn normalize(v: Vec3) -> Vec3 {
    let l = v.length();
    if l > 1e-6 { v * (1.0 / l) } else { Vec3::UP }
}

/// Smooth scale stepping for both Placement Mode preview and Spawned Object editing.
fn step_scale(current: f32, delta: i32) -> f32 {
    if delta == 0 {
        return current.clamp(0.10, 10.0);
    }
    let step = if current < 0.50 || (current <= 0.501 && delta < 0) {
        0.05
    } else if current < 2.00 || (current <= 2.001 && delta < 0) {
        0.10
    } else {
        0.25
    };
    let raw = (current + delta as f32 * step).clamp(0.10, 10.0);
    // Round to 2 decimal places so repeated adjustments stay crisp (e.g. 1.00x).
    ((raw * 100.0 + 0.5) as i32 as f32) * 0.01
}

/// Synthesizes a bounding-box collider when `collision.bin` is absent or empty for a solid object.
fn fallback_box_fcol(bounds_min: Vec3, bounds_max: Vec3) -> Fcol {
    let center = (bounds_min + bounds_max) * 0.5;
    let half = Vec3::new(
        ((bounds_max.x - bounds_min.x) * 0.5).max(0.05),
        ((bounds_max.y - bounds_min.y) * 0.5).max(0.05),
        ((bounds_max.z - bounds_min.z) * 0.5).max(0.05),
    );
    Fcol {
        bounds_min,
        bounds_max,
        shapes: vec![ColShape::Box {
            center,
            half,
            basis: [Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 1.0, 0.0), Vec3::UP],
        }],
    }
}

// -- FCOL1 binary parser -------------------------------------------------------------------

fn rd_u32(b: &[u8], o: usize) -> Option<u32> {
    let s = b.get(o..o + 4)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn rd_f32(b: &[u8], o: usize) -> Option<f32> {
    Some(f32::from_bits(rd_u32(b, o)?))
}

fn rd_vec3(b: &[u8], o: usize) -> Option<Vec3> {
    let v = Vec3::new(rd_f32(b, o)?, rd_f32(b, o + 4)?, rd_f32(b, o + 8)?);
    v.is_finite().then_some(v)
}

pub fn parse_fcol1(bytes: &[u8]) -> Option<Fcol> {
    if bytes.len() < 36 || &bytes[0..8] != b"FCOL1\0\0\0" {
        return None;
    }
    let count = rd_u32(bytes, 8)? as usize;
    if count > 512 {
        return None;
    }
    let bounds_min = rd_vec3(bytes, 12)?;
    let bounds_max = rd_vec3(bytes, 24)?;
    let mut shapes = Vec::with_capacity(count);
    for i in 0..count {
        let off = rd_u32(bytes, 36 + i * 4)? as usize;
        if off + 8 > bytes.len() {
            continue;
        }
        let kind = bytes[off];
        let plen = rd_u32(bytes, off + 4)? as usize;
        let p = off + 8;
        if p + plen > bytes.len() {
            continue;
        }
        let body = &bytes[p..p + plen];
        match kind {
            0 => {
                if let (Some(center), Some(radius)) = (rd_vec3(body, 0), rd_f32(body, 12)) {
                    if radius.is_finite() && radius > 0.0 {
                        shapes.push(ColShape::Sphere { center, radius });
                    }
                }
            }
            1 => {
                if let (Some(center), Some(half), Some(rx), Some(ry), Some(rz)) = (
                    rd_vec3(body, 0),
                    rd_vec3(body, 12),
                    rd_vec3(body, 24),
                    rd_vec3(body, 36),
                    rd_vec3(body, 48),
                ) {
                    shapes.push(ColShape::Box { center, half, basis: [rx, ry, rz] });
                }
            }
            2 => {
                if let (Some(a), Some(b), Some(radius)) = (rd_vec3(body, 0), rd_vec3(body, 12), rd_f32(body, 24)) {
                    if radius.is_finite() && radius > 0.0 {
                        shapes.push(ColShape::Capsule { a, b, radius });
                    }
                }
            }
            3 => {
                let (Some(nv), Some(nt), Some(np)) = (rd_u32(body, 0), rd_u32(body, 4), rd_u32(body, 8)) else { continue };
                let plane_off = 12usize + (nv as usize) * 12 + (nt as usize) * 12;
                let mut planes = Vec::with_capacity(np as usize);
                for k in 0..(np as usize) {
                    let o = plane_off + k * 16;
                    if let (Some(x), Some(y), Some(z), Some(d)) = (rd_f32(body, o), rd_f32(body, o + 4), rd_f32(body, o + 8), rd_f32(body, o + 12)) {
                        if x.is_finite() && y.is_finite() && z.is_finite() && d.is_finite() {
                            planes.push([x, y, z, d]);
                        }
                    }
                }
                if !planes.is_empty() {
                    shapes.push(ColShape::Convex { planes });
                }
            }
            4 => {
                let (Some(nv), Some(nt)) = (rd_u32(body, 0), rd_u32(body, 4)) else { continue };
                let (nv, nt) = (nv as usize, nt as usize);
                if nt > 30000 || nv > (body.len().saturating_sub(8)) / 12 || 8 + nv * 12 + nt * 12 > body.len() {
                    continue;
                }
                let mut verts = Vec::with_capacity(nv);
                for k in 0..nv {
                    let Some(v) = rd_vec3(body, 8 + k * 12) else { break };
                    verts.push(v);
                }
                let tri_off = 8 + nv * 12;
                let mut tris = Vec::with_capacity(nt);
                for k in 0..nt {
                    let o = tri_off + k * 12;
                    let (Some(a), Some(b), Some(c)) = (rd_u32(body, o), rd_u32(body, o + 4), rd_u32(body, o + 8)) else { break };
                    if (a as usize) < verts.len() && (b as usize) < verts.len() && (c as usize) < verts.len() {
                        tris.push([a, b, c]);
                    }
                }
                if !tris.is_empty() {
                    shapes.push(ColShape::Mesh { verts, tris });
                }
            }
            _ => {}
        }
    }
    Some(Fcol { bounds_min, bounds_max, shapes })
}

// -- FCOL1 collision math (closest point / push-out vector in object local frame) ----------

fn closest_point_tri(p: Vec3, a: Vec3, b: Vec3, c: Vec3) -> Vec3 {
    let ab = b - a;
    let ac = c - a;
    let ap = p - a;
    let d1 = ab.dot(ap);
    let d2 = ac.dot(ap);
    if d1 <= 0.0 && d2 <= 0.0 {
        return a;
    }
    let bp = p - b;
    let d3 = ab.dot(bp);
    let d4 = ac.dot(bp);
    if d3 >= 0.0 && d4 <= d3 {
        return b;
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        let v = d1 / (d1 - d3);
        return a + ab * v;
    }
    let cp = p - c;
    let d5 = ab.dot(cp);
    let d6 = ac.dot(cp);
    if d6 >= 0.0 && d5 <= d6 {
        return c;
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        let w = d2 / (d2 - d6);
        return a + ac * w;
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
        return b + (c - b) * w;
    }
    let denom = 1.0 / (va + vb + vc);
    let v = vb * denom;
    let w = vc * denom;
    a + ab * v + ac * w
}

/// Returns push-out vector `(normal, depth)` in object local space when sphere `(p, r)` intersects shape.
/// `prev_p` is the sphere's previous local position (used to keep hollow trimesh normals pushing back
/// toward the side the body approached from if it stepped past a triangle face).
fn sphere_vs_shape(p: Vec3, prev_p: Vec3, r: f32, sh: &ColShape) -> Option<(Vec3, f32)> {
    match sh {
        ColShape::Sphere { center, radius } => {
            let d = p - *center;
            let dist = d.length();
            let sum = r + *radius;
            if dist < sum {
                let n = if dist > 1e-5 { d * (1.0 / dist) } else { Vec3::UP };
                Some((n, sum - dist))
            } else {
                None
            }
        }
        ColShape::Box { center, half, basis } => {
            let rel = p - *center;
            let lx = rel.dot(basis[0]);
            let ly = rel.dot(basis[1]);
            let lz = rel.dot(basis[2]);
            let cx = lx.clamp(-half.x, half.x);
            let cy = ly.clamp(-half.y, half.y);
            let cz = lz.clamp(-half.z, half.z);
            let dx = lx - cx;
            let dy = ly - cy;
            let dz = lz - cz;
            let d2 = dx * dx + dy * dy + dz * dz;
            if d2 >= r * r {
                return None;
            }
            if d2 > 1e-10 {
                let dist = sqrt_f32(d2);
                let nl = Vec3::new(dx / dist, dy / dist, dz / dist);
                let nw = basis[0] * nl.x + basis[1] * nl.y + basis[2] * nl.z;
                Some((normalize(nw), r - dist))
            } else {
                let px = half.x - lx.abs();
                let py = half.y - ly.abs();
                let pz = half.z - lz.abs();
                if pz <= px && pz <= py {
                    let s = if lz >= 0.0 { 1.0 } else { -1.0 };
                    Some((basis[2] * s, pz + r))
                } else if px <= py {
                    let s = if lx >= 0.0 { 1.0 } else { -1.0 };
                    Some((basis[0] * s, px + r))
                } else {
                    let s = if ly >= 0.0 { 1.0 } else { -1.0 };
                    Some((basis[1] * s, py + r))
                }
            }
        }
        ColShape::Capsule { a, b, radius } => {
            let ab = *b - *a;
            let len2 = ab.dot(ab);
            let t = if len2 > 1e-6 { ((p - *a).dot(ab) / len2).clamp(0.0, 1.0) } else { 0.0 };
            let q = *a + ab * t;
            let d = p - q;
            let dist = d.length();
            let sum = r + *radius;
            if dist < sum {
                let n = if dist > 1e-5 { d * (1.0 / dist) } else { Vec3::UP };
                Some((n, sum - dist))
            } else {
                None
            }
        }
        ColShape::Convex { planes } => {
            let mut max_sd = f32::NEG_INFINITY;
            let mut best_n = Vec3::UP;
            for pl in planes {
                let n = Vec3::new(pl[0], pl[1], pl[2]);
                let sd = n.dot(p) - pl[3];
                if sd > r {
                    return None;
                }
                if sd > max_sd {
                    max_sd = sd;
                    best_n = n;
                }
            }
            Some((normalize(best_n), r - max_sd))
        }
        ColShape::Mesh { verts, tris } => {
            let mut best: Option<(Vec3, f32)> = None;
            let r2 = r * r;
            for tri in tris {
                let a = verts[tri[0] as usize];
                let b = verts[tri[1] as usize];
                let c = verts[tri[2] as usize];
                let q = closest_point_tri(p, a, b, c);
                let d = p - q;
                let d2 = d.dot(d);
                if d2 < r2 {
                    let dist = sqrt_f32(d2);
                    let prev_d = prev_p - q;
                    let has_prev = prev_d.dot(prev_d) > 1e-8;
                    let (n, depth) = if dist > 1e-5 {
                        if has_prev && d.dot(prev_d) < 0.0 {
                            // Crossed to the back side of the triangle since last tick: push back out.
                            (normalize(prev_d), (r + dist).min(r * 1.8))
                        } else {
                            (d * (1.0 / dist), r - dist)
                        }
                    } else if has_prev {
                        (normalize(prev_d), r)
                    } else {
                        (normalize(cross(b - a, c - a)), r)
                    };
                    if best.map_or(true, |(_, bd)| depth > bd) {
                        best = Some((n, depth));
                    }
                }
            }
            best
        }
    }
}

// -- manifest & meta parsing ---------------------------------------------------------------

pub fn parse_manifest(text: &str) -> Vec<(String, String, PhysicsMode, String)> {
    let mut lines = text.trim_start_matches('\u{feff}').lines();
    if lines.next().map(str::trim) != Some("FURROBJ1") {
        return Vec::new();
    }
    let mut out = Vec::new();
    for ln in lines {
        let mut parts = ln.split('\t');
        let (Some(id), Some(stamp), Some(phys), Some(name)) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        if id.starts_with("obj_") && !stamp.is_empty() {
            out.push((String::from(id), String::from(stamp), PhysicsMode::parse(phys), String::from(name)));
        }
    }
    out
}

fn parse_vec3_csv(s: &str) -> Option<Vec3> {
    let mut it = s.split(',');
    let x = it.next()?.trim().parse::<f32>().ok()?;
    let y = it.next()?.trim().parse::<f32>().ok()?;
    let z = it.next()?.trim().parse::<f32>().ok()?;
    (x.is_finite() && y.is_finite() && z.is_finite()).then_some(Vec3::new(x, y, z))
}

fn store_path(rel: &str) -> Option<sys::WidePath> {
    let appdata = sys::env_var("APPDATA")?;
    let tail = if rel.is_empty() {
        String::from(STORE_REL)
    } else {
        format!("{STORE_REL}\\{rel}")
    };
    Some(sys::WidePath::join(&[&appdata], &tail))
}

fn write_heartbeat(st: &State) {
    let Some(path) = store_path("runtime.txt") else { return };
    let mut txt = format!("trainer=1\nupdated_ms={}\n", sys::now_ms());
    for a in &st.assets {
        if a.slot.is_some() || a.native_prep.is_some() {
            txt.push_str(&format!("loaded={}|{}|{}\n", a.id, a.stamp, a.name));
        }
    }
    let _ = sys::write_file_atomic(&path, txt.as_bytes());
}

fn select_renderer() -> (Renderer, Option<String>) {
    if scene3d::is_available() {
        return (Renderer::HostScene3d, None);
    }
    match fallback_d3d12::install_hooks() {
        Ok(()) => (Renderer::FallbackD3d12, None),
        Err(e) => (
            Renderer::None,
            Some(format!("runner lacks scene3d and the built-in D3D12 fallback failed to install: {e}")),
        ),
    }
}

fn register_mesh(renderer: &mut Renderer, slot: u32, gb: &[u8]) -> Result<(), String> {
    match *renderer {
        Renderer::HostScene3d => match scene3d::register_glb(slot, gb) {
            Ok(()) => Ok(()),
            Err(viper::Error::Unsupported(_)) => match fallback_d3d12::install_hooks() {
                Ok(()) => {
                    *renderer = Renderer::FallbackD3d12;
                    fallback_d3d12::register_glb_bytes(slot, gb)
                        .map(|_| ())
                        .map_err(|e| format!("D3D12 fallback rejected GLB: {e}"))
                }
                Err(e) => Err(format!("scene3d has no GLB registration and the D3D12 fallback failed: {e}")),
            },
            Err(e) => Err(format!("scene3d rejected GLB: {e}")),
        },
        Renderer::FallbackD3d12 => fallback_d3d12::register_glb_bytes(slot, gb)
            .map(|_| ())
            .map_err(|e| format!("D3D12 fallback rejected GLB: {e}")),
        Renderer::None => Err(String::from("No overlay renderer available")),
    }
}

fn clear_overlay_scene(s: &State) {
    match s.renderer {
        Renderer::HostScene3d => scene3d::clear(),
        Renderer::FallbackD3d12 => fallback_d3d12::clear(),
        Renderer::None => {}
    }
}

/// Reloads only if `manifest.txt` changed since the last load (avoids stalling the game thread
/// every time the player navigates into `F4 -> Objects` or `Custom Objects`).
pub fn reload_if_changed(st: &Shared) {
    let Some(mpath) = store_path("manifest.txt") else { return };
    let bytes = sys::read_file(&mpath, MAX_MANIFEST).unwrap_or_default();
    let unchanged = {
        let s = st.borrow();
        !s.assets.is_empty() && s.manifest_raw == bytes
    };
    if !unchanged {
        reload(st);
    }
}

/// Reloads from disk and hot-reinstalls any native swapped custom object whose `stamp` changed.
pub fn reload_with_game(g: &Game<'_>, st: &Shared) {
    let old_stamps: Vec<(String, String)> = st
        .borrow()
        .assets
        .iter()
        .map(|a| (a.id.clone(), a.stamp.clone()))
        .collect();
    reload(st);
    let mut s = st.borrow_mut();
    let changed_ids: Vec<String> = s
        .assets
        .iter()
        .filter(|a| old_stamps.iter().find(|(id, _)| id == &a.id).map(|(_, stp)| stp != &a.stamp).unwrap_or(false))
        .map(|a| a.id.clone())
        .collect();
    for id in &changed_ids {
        let keys: Vec<String> = s.native_swaps.iter().filter(|(_, e)| e.asset_id == *id).map(|(key, _)| key.clone()).collect();
        for key in keys {
            if let Some(mut entry) = s.native_swaps.remove(&key) {
                for sw in &mut entry.swaps { sw.restore(g); }
            }
        }
        let count = s.assets.iter().find(|a| a.id == *id).and_then(|a| a.native_prep.as_ref()).map(|p| p.parts.len());
        for sp in &mut s.spawned {
            if sp.asset_id == *id {
                sp.native.delete();
                sp.native = count.map_or(NativeState::Overlay, NativeState::new_parts);
            }
        }
        if let Some(pl) = s.placement.as_mut().filter(|p| p.asset_id == *id) {
            pl.native.delete();
            pl.native = count.map_or(NativeState::Overlay, NativeState::new_parts);
        }
    }
    gc_unused_native_swaps(g, &mut s);
}

/// Reloads `manifest.txt`, reads each object's `meta.txt`, `collision.bin`, prepares native mesh +
/// texture atlas data, and registers fallback GLB slots.
pub fn reload(st: &Shared) {
    let mut s = st.borrow_mut();
    s.autospawn.next_check_ms = 0;
    let (mut renderer, renderer_error) = select_renderer();
    s.renderer = renderer;
    s.renderer_error = renderer_error.clone();
    let Some(mpath) = store_path("manifest.txt") else {
        s.status = String::from("Cannot locate %APPDATA% object store.");
        return;
    };
    let Some(bytes) = sys::read_file(&mpath, MAX_MANIFEST) else {
        s.manifest_raw.clear();
        for sp in s.spawned.drain(..) { sp.native.delete(); }
        if let Some(pl) = s.placement.take() { pl.native.delete(); }
        s.assets.clear();
        s.status = String::from("No custom objects built yet. Build one in Studio -> Asset Workshop -> Object Spawner.");
        s.version = s.version.wrapping_add(1);
        write_heartbeat(&s);
        return;
    };
    s.manifest_raw = bytes.clone();
    let rows = parse_manifest(&String::from_utf8_lossy(&bytes));
    let mut next_assets = Vec::with_capacity(rows.len());
    let mut next_slot: u32 = 0;

    for (id, stamp, phys, name) in rows {
        let mut bounds_min = Vec3::new(-0.5, -0.5, 0.0);
        let mut bounds_max = Vec3::new(0.5, 0.5, 1.0);
        let mut col_mode = String::from("auto");
        let mut collider_count = 0usize;
        let mut has_col = false;

        if let Some(mp) = store_path(&format!("{id}\\build\\meta.txt")) {
            if let Some(mb) = sys::read_file(&mp, 64 * 1024) {
                for ln in String::from_utf8_lossy(&mb).lines() {
                    if let Some((k, v)) = ln.split_once('=') {
                        match k.trim() {
                            "bounds_min" => if let Some(b) = parse_vec3_csv(v) { bounds_min = b; },
                            "bounds_max" => if let Some(b) = parse_vec3_csv(v) { bounds_max = b; },
                            "collisionMode" => col_mode = String::from(v.trim()),
                            "colliderCount" => collider_count = v.trim().parse().unwrap_or(0),
                            "collision" => has_col = !v.trim().is_empty(),
                            _ => {}
                        }
                    }
                }
            }
        }

        let parsed_col = if has_col {
            store_path(&format!("{id}\\build\\collision.bin"))
                .and_then(|p| sys::read_file(&p, MAX_COL))
                .and_then(|b| parse_fcol1(&b))
        } else {
            None
        };
        let col = match parsed_col {
            Some(c) if !c.shapes.is_empty() => Some(c),
            _ if phys != PhysicsMode::Decorative && col_mode != "none" && col_mode != "trimesh" => {
                Some(fallback_box_fcol(bounds_min, bounds_max))
            }
            _ => {
                if has_col && col_mode == "trimesh" { viper::log!("objects: rejected invalid trimesh for {id}; collision disabled until rebuilt"); }
                None
            },
        };
        if let Some(c) = &col {
            let tri_cnt: usize = c
                .shapes
                .iter()
                .map(|sh| match sh {
                    ColShape::Mesh { tris, .. } => tris.len(),
                    _ => 0,
                })
                .sum();
            viper::log!(
                "objects: collision ready for {id}: {} shape(s), {} tris (mode={col_mode})",
                c.shapes.len(),
                tri_cnt
            );
        }

        let mut slot = None;
        let mut native_prep = None;
        let mut load_error = None;

        // The Studio's game copy (fewer triangles, packed to need few stock props) when it made one: every native draw
        // borrows a distinct stock prop, and only a handful are found near the player.
        let native_glb = store_path(&format!("{id}\\build\\native.glb")).and_then(|gp| sys::read_file(&gp, MAX_GLB));
        let used_copy = native_glb.is_some();
        match native_glb.or_else(|| store_path(&format!("{id}\\build\\model.glb")).and_then(|gp| sys::read_file(&gp, MAX_GLB))) {
            Some(gb) => {
                match prepare_glb_for_native(&gb) {
                    Ok(prep) => {
                        viper::log!(
                            "objects: prepared native mesh for {} from {} ({} source verts, {}/{} tris, {} mat(s), {} native draws, {} backdrop floor tris left out)",
                            id,
                            if used_copy { "native.glb" } else { "model.glb" },
                            prep.orig_verts,
                            prep.parts.iter().map(|p| p.indices.len() / 3).sum::<usize>(),
                            prep.orig_tris,
                            prep.material_count,
                            prep.parts.len(),
                            prep.floor_tris,
                        );
                        native_prep = Some(Rc::new(prep));
                    }
                    Err(e) => {
                        viper::log!("objects: native prep failed for {id}: {e}");
                    }
                }
                // The screen overlay is only for models the game cannot draw itself: as a placement preview it drew
                // over the screen instead of in the world. A native object shows its own parts as they load.
                if native_prep.is_none() && renderer.ready() && next_slot < scene3d::MAX_SLOTS {
                    match register_mesh(&mut renderer, next_slot, &gb) {
                        Ok(()) => {
                            slot = Some(next_slot);
                            next_slot += 1;
                        }
                        Err(e) => {
                            if native_prep.is_none() {
                                load_error = Some(e);
                            } else {
                                viper::log!("objects: overlay fallback registration skipped for {id}: {e}");
                            }
                        }
                    }
                } else if native_prep.is_none() {
                    load_error = Some(
                        renderer_error
                            .clone()
                            .unwrap_or_else(|| String::from("Object model could not be loaded")),
                    );
                }
            }
            None => load_error = Some(String::from("build/model.glb could not be read")),
        }

        next_assets.push(AssetEntry {
            id,
            stamp,
            name,
            physics: phys,
            bounds_min,
            bounds_max,
            col_mode,
            collider_count,
            slot,
            col,
            native_prep,
            load_error,
        });
    }

    let loaded_cnt = next_assets.iter().filter(|a| a.native_prep.is_some() || a.slot.is_some()).count();
    let old_assets = core::mem::replace(&mut s.assets, next_assets);
    s.renderer = renderer;

    // Remap spawned/placement indices by asset ID so manifest resorting never shifts models.
    let mut next_spawned = Vec::with_capacity(s.spawned.len());
    for mut sp in core::mem::take(&mut s.spawned) {
        let old_id = old_assets.get(sp.asset_idx).map(|a| a.id.as_str()).unwrap_or(sp.asset_id.as_str());
        if let Some(new_idx) = s.assets.iter().position(|a| a.id == old_id) {
            sp.asset_idx = new_idx;
            next_spawned.push(sp);
        } else {
            sp.native.delete();
        }
    }
    s.spawned = next_spawned;
    if let Some(mut pl) = s.placement.take() {
        let old_id = old_assets.get(pl.asset_idx).map(|a| a.id.as_str()).unwrap_or(pl.asset_id.as_str());
        if let Some(new_idx) = s.assets.iter().position(|a| a.id == old_id) {
            pl.asset_idx = new_idx;
            s.placement = Some(pl);
        } else {
            pl.native.delete();
        }
    }
    s.status = format!("Loaded {loaded_cnt}/{} custom object(s)", s.assets.len());
    s.version = s.version.wrapping_add(1);
    s.last_heartbeat_ms = sys::now_ms();
    write_heartbeat(&s);
    viper::log!("objects: {}", s.status);
    for a in &s.assets {
        if let Some(e) = &a.load_error {
            viper::log!("objects: {} failed: {e}", a.id);
        }
    }
}

// -- native entity lifecycle helpers -------------------------------------------------------

fn sanitize_tex_name(asset_id: &str, gen: u32) -> String {
    let mut short = String::new();
    for ch in asset_id.bytes() {
        if ch.is_ascii_alphanumeric() || ch == b'_' {
            short.push(ch as char);
            if short.len() >= 18 {
                break;
            }
        }
    }
    if short.is_empty() {
        short.push_str("obj");
    }
    format!("fv_{short}_{gen}")
}

fn configure_native_entity(natives: &mut EntityNatives, ent: NativeEnt, pos: Vec3, yaw_deg: f32, pitch_deg: f32, roll_deg: f32, scale: f32) {
    if !ent.is_alive() {
        return;
    }
    if let Some(h) = ent.handle() {
        natives.set_mission_entity(h);
        // seen from as far as the game streams props: big objects (a 60 m shuttle) should not drop out at 500 m
        natives.set_lod_dist(h, 3000);
        natives.freeze(h, true);
        natives.set_collision(h, false);
        natives.set_coords_no_offset(h, pos);
        natives.set_rotation(h, pitch_deg, roll_deg, yaw_deg);
    }
    apply_native_transform(natives, ent, pos, yaw_deg, pitch_deg, roll_deg, scale, true);
}

fn apply_native_transform(
    natives: &mut EntityNatives,
    ent: NativeEnt,
    pos: Vec3,
    yaw_deg: f32,
    pitch_deg: f32,
    roll_deg: f32,
    scale: f32,
    move_pos: bool,
) {
    if !ent.is_alive() {
        return;
    }
    if move_pos {
        let moved = unsafe { engine::set_entity_position(ent.ptr, pos, true) };
        if !moved {
            if let Some(h) = ent.handle() {
                natives.set_coords_no_offset(h, pos);
            } else {
                unsafe { engine::set_entity_world_position(ent.ptr, pos) };
            }
        }
        if let Some(h) = ent.handle() {
            natives.set_rotation(h, pitch_deg, roll_deg, yaw_deg);
        }
    }
    let b = basis_from_euler(yaw_deg, pitch_deg, roll_deg);
    let sc = scale.clamp(0.05, 25.0);
    unsafe {
        engine::set_basis(ent.ptr, [b[0] * sc, b[1] * sc, b[2] * sc]);
    }
}

/// Ensures `asset_id`'s native drawable swap is installed on `drw` (either reusing an existing
/// swap on `drw` or installing a new `NativeObjectMeshSwap`).
fn ensure_swap_on_drawable(
    g: &Game<'_>,
    s: &mut State,
    asset_id: &str,
    part_key: &str,
    host_model: u64,
    drw: usize,
    prep: &PreparedNativeObject,
) -> bool {
    if drw == 0 {
        return false;
    }
    // Check if this asset already swapped this exact drawable.
    if let Some(entry) = s.native_swaps.get_mut(part_key) {
        if let Some(existing) = entry.swaps.iter_mut().find(|sw| sw.drawable() == drw) {
            existing.tick_texture(g);
            return true;
        }
    }
    if s.native_swaps.iter().any(|(key, entry)| key != part_key && entry.swaps.iter().any(|sw| sw.drawable() == drw)) {
        viper::log!("objects: drawable {drw:#x} already belongs to another native draw");
        return false;
    }
    s.tex_gen = s.tex_gen.wrapping_add(1);
    let tex_name = sanitize_tex_name(asset_id, s.tex_gen);
    let Some(mut swap) = NativeObjectMeshSwap::install(
        g,
        drw,
        &prep.positions_gta,
        &prep.normals_gta,
        &prep.uvs,
        &prep.colors,
        &prep.indices,
        &tex_name,
        (prep.tex_width, prep.tex_height, &prep.tex_rgba),
        prep.normal_tex.as_ref().map(|(w, h, px)| (*w, *h, px.as_slice())),
        s.object_fallback,
    ) else {
        viper::log!("objects: NativeObjectMeshSwap::install failed for {asset_id} on drw={drw:#x}");
        return false;
    };
    swap.tick_texture(g);
    s.native_swaps
        .entry(String::from(part_key))
        .or_insert_with(|| NativeAssetSwap { asset_id: String::from(asset_id), host_model, swaps: Vec::new() })
        .swaps
        .push(swap);
    true
}

enum HostSpawn {
    Pending,
    Spawned(NativePart),
    Unavailable,
}

/// Claims a native host for one draw, reusing the ongoing incremental search for the entire asset.
fn spawn_native_host(
    flat: bool,
    g: &Game<'_>,
    s: &mut State,
    asset_id: &str,
    part_key: &str,
    first: bool,
    at: Vec3,
    yaw_deg: f32,
    pitch_deg: f32,
    roll_deg: f32,
) -> HostSpawn {
    let heading = deg2rad(yaw_deg);
    let mut spawned = None;
    if let Some(entry) = s.native_swaps.get(part_key) {
        match g.spawn_object(Model::from_hash(entry.host_model), at, heading) {
            Ok(obj) => spawned = Some(NativeEnt { ptr: obj.address(), slot: obj.slot(), host_model: entry.host_model }),
            Err(e) => {
                viper::log!("objects: reserved host {:#x} spawn refused: {e}", entry.host_model);
                return HostSpawn::Unavailable;
            }
        }
    } else if first && !flat && s.host_search.is_none() && !s.native_swaps.values().any(|v| v.host_model == PROVEN_OBJECT_HOST) {
        // Use the validated model immediately when resident. Game::spawn_object performs the
        // proper ambient-object residency check before calling the engine.
        if let Ok(obj) = g.spawn_object(Model::from_hash(PROVEN_OBJECT_HOST), at, heading) {
            spawned = Some(NativeEnt { ptr: obj.address(), slot: obj.slot(), host_model: PROVEN_OBJECT_HOST });
            viper::log!("objects: using previously verified host {PROVEN_OBJECT_HOST:#x} for {part_key}");
        }
    }
    let ent = if let Some(ent) = spawned { ent } else {
        let ppos = g.player().and_then(|p| p.position()).unwrap_or(at);
        if s.host_search.as_ref().is_none_or(|search| (search.position() - ppos).length() > 150.0) {
            viper::log!("objects: starting incremental host search for {part_key}");
            s.host_search = Some(native_mesh::ObjectHostSearch::new(ppos));
        }
        let exclude: Vec<u64> = s.native_swaps.values().map(|v| v.host_model).collect();
        let began = sys::now_ms();
        let result = s.host_search.as_mut().unwrap().poll(&exclude, flat);
        let elapsed = sys::now_ms().saturating_sub(began);
        if elapsed >= 100 { viper::log!("objects: incremental host search tick took {elapsed} ms for {part_key}"); }
        let cand = match result {
            native_mesh::ObjectHostPoll::Pending => return HostSpawn::Pending,
            native_mesh::ObjectHostPoll::Exhausted => {
                s.host_search = None;
                return HostSpawn::Unavailable;
            }
            native_mesh::ObjectHostPoll::Candidate(cand) => cand,
        };
        if s.native_swaps.values().any(|entry| entry.swaps.iter().any(|sw| sw.drawable() == cand.drawable)) {
            return HostSpawn::Pending;
        }
        match g.spawn_object(Model::from_hash(cand.model_hash), at, heading) {
            Ok(obj) => {
                viper::log!("objects: selected native host model={:#x} for {part_key} score={} dist={:.1}m", cand.model_hash, cand.score, cand.min_dist);
                NativeEnt { ptr: obj.address(), slot: obj.slot(), host_model: cand.model_hash }
            }
            Err(e) => {
                viper::log!("objects: candidate host {:#x} spawn refused: {e}", cand.model_hash);
                return HostSpawn::Pending;
            }
        }
    };
    // Leave the stock prop at its normal size until its actual drawable has attached.
    configure_native_entity(&mut s.natives, ent, at, yaw_deg, pitch_deg, roll_deg, 1.0);
    s.native_swaps.entry(String::from(part_key)).or_insert_with(|| NativeAssetSwap {
        asset_id: String::from(asset_id), host_model: ent.host_model, swaps: Vec::new(),
    });
    viper::log!("objects: native host ent={:#x} model={:#x} drawable pending", ent.ptr, ent.host_model);
    HostSpawn::Spawned(NativePart { ent, wait_ticks: 0, attached: false, texture_ready: false })
}

/// Restores & drops any `NativeAssetSwap` that no longer has any live spawned or placement entity.
fn gc_unused_native_swaps(g: &Game<'_>, s: &mut State) {
    let mut in_use: Vec<String> = Vec::new();
    for sp in &s.spawned {
        if !matches!(sp.native, NativeState::Overlay) && !in_use.contains(&sp.asset_id) {
            in_use.push(sp.asset_id.clone());
        }
    }
    if let Some(pl) = &s.placement {
        if !matches!(pl.native, NativeState::Overlay) && !in_use.contains(&pl.asset_id) {
            in_use.push(pl.asset_id.clone());
        }
    }
    let loading = s.spawned.iter().any(|sp| sp.native.progress().is_some())
        || s.placement.as_ref().is_some_and(|pl| pl.native.progress().is_some());
    if !loading { s.host_search = None; }
    let stale_keys: Vec<String> = s
        .native_swaps
        .iter()
        .filter(|(_, e)| !in_use.contains(&e.asset_id))
        .map(|(k, _)| k.clone())
        .collect();
    for key in stale_keys {
        if let Some(mut entry) = s.native_swaps.remove(&key) {
            for sw in &mut entry.swaps {
                sw.restore(g);
            }
            viper::log!("objects: restored native host model={:#x} for {key}", entry.host_model);
        }
    }
}

/// Advances one `PendingDrawable` / `Active` native entity on tick. Returns `true` if state changed.
fn tick_native_state(
    g: &Game<'_>,
    s: &mut State,
    asset_idx: usize,
    asset_id: &str,
    native: &mut NativeState,
    pos: Vec3,
    yaw_deg: f32,
    pitch_deg: f32,
    roll_deg: f32,
    scale: f32,
    dirty_transform: &mut bool,
) -> bool {
    let NativeState::Parts { parts, count, maintenance, last_progress_ms } = native else { return false };
    let now = sys::now_ms();
    if *last_progress_ms == 0 { *last_progress_ms = now; }
    let preview_available = s.renderer.ready() && s.assets.get(asset_idx).is_some_and(|a| a.slot.is_some());
    let already_ready = parts.len() == *count && parts.iter().all(|p| p.texture_ready);
    // Keep native host pieces tiny during the transient preview. Their drawables still attach
    // and stream normally, then the whole native object is restored to its selected size at once.
    let display_scale = if preview_available && !already_ready { 0.05 } else { scale };
    let Some(prep) = s.assets.get(asset_idx).and_then(|a| a.native_prep.clone()) else {
        native.delete();
        *native = NativeState::Overlay;
        return true;
    };
    let mut failed = false;
    let mut changed = false;
    // Validate the cheap pool handles for all draws, but check expensive drawable memory for
    // only one completed draw per tick (plus the one currently being assembled).
    let maintaining = if parts.is_empty() { usize::MAX } else { *maintenance % parts.len() };
    *maintenance = maintenance.wrapping_add(1);
    for (i, p) in parts.iter_mut().enumerate() {
        if !p.ent.is_alive() { failed = true; break; }
        if *dirty_transform {
            apply_native_transform(&mut s.natives, p.ent, pos, yaw_deg, pitch_deg, roll_deg, if p.attached { display_scale } else { 1.0 }, true);
        } else if p.attached && ((display_scale - 1.0).abs() > 1e-3 || pitch_deg.abs() > 1e-3 || roll_deg.abs() > 1e-3) {
            apply_native_transform(&mut s.natives, p.ent, pos, yaw_deg, pitch_deg, roll_deg, display_scale, false);
        }
        if p.texture_ready && i != maintaining { continue; }
        let part_key = format!("{asset_id}_{i}");
        if !p.attached {
            p.wait_ticks += 1;
            let dh = native_mesh::entity_draw_handler(p.ent.ptr);
            let drw = native_mesh::draw_handler_drawable(dh);
            if drw != 0 && p.wait_ticks >= 2 {
                if let Some(part) = prep.parts.get(i) {
                    p.attached = ensure_swap_on_drawable(g, s, asset_id, &part_key, p.ent.host_model, drw, part);
                }
                if !p.attached { failed = true; break; }
                // The drawable wait is over: give the texture wait its own full budget (attach used to
                // eat into the same 150-tick counter and could time out before the 2 s fallback binds).
                p.wait_ticks = 0;
                apply_native_transform(&mut s.natives, p.ent, pos, yaw_deg, pitch_deg, roll_deg, display_scale, true);
                viper::log!("objects: attached native draw {}/{} for {asset_id}", i + 1, *count);
                changed = true;
            } else if p.wait_ticks >= MAX_DRAWABLE_WAIT_TICKS {
                failed = true; break;
            }
        }
        if p.attached {
            if let Some(entry) = s.native_swaps.get_mut(&part_key) {
                let dh = native_mesh::entity_draw_handler(p.ent.ptr);
                let drw = native_mesh::draw_handler_drawable(dh);
                if let Some(sw) = entry.swaps.iter_mut().find(|sw| sw.drawable() == drw) {
                    if !sw.resync(g, p.ent.ptr) { failed = true; break; }
                    let was_ready = p.texture_ready;
                    p.texture_ready = sw.is_texture_bound();
                    if !was_ready && p.texture_ready { changed = true; }
                    if !p.texture_ready {
                        p.wait_ticks += 1;
                        if p.wait_ticks >= MAX_DRAWABLE_WAIT_TICKS { failed = true; break; }
                    }
                } else { failed = true; break; }
            } else { failed = true; break; }
        }
    }
    *dirty_transform = false;
    if !failed && parts.iter().all(|p| p.texture_ready) && parts.len() < *count {
        let part_key = format!("{asset_id}_{}", parts.len());
        // A small flat-colour atlas looks right on a tiny-palette host; pictured pieces need a clean one.
        let flat = prep.parts.get(parts.len()).is_some_and(|p| p.tex_width.max(p.tex_height) <= FLAT_PIECE_MAX_TEX);
        match spawn_native_host(flat, g, s, asset_id, &part_key, parts.is_empty(), pos, yaw_deg, pitch_deg, roll_deg) {
            HostSpawn::Pending => {},
            HostSpawn::Spawned(p) => { parts.push(p); *last_progress_ms = now; return true; }
            HostSpawn::Unavailable => failed = true,
        }
    }
    if changed { *last_progress_ms = now; }
    if !already_ready && now.saturating_sub(*last_progress_ms) > MAX_HOST_WAIT_MS {
        viper::log!("objects: native loading timed out for {asset_id} after no progress; retaining visual preview");
        failed = true;
    }
    if failed {
        viper::log!("objects: native draw failed for {asset_id}; releasing its hosts and falling back");
        native.delete();
        *native = NativeState::Overlay;
        s.host_search = None;
        return true;
    }
    if !already_ready && parts.len() == *count && parts.iter().all(|p| p.texture_ready) {
        for p in parts.iter() {
            apply_native_transform(&mut s.natives, p.ent, pos, yaw_deg, pitch_deg, roll_deg, scale, true);
        }
        viper::log!("objects: all {count} native draws ready for {asset_id}");
        changed = true;
    }
    return changed;
}

// -- startup & per-frame tick --------------------------------------------------------------

pub fn start(g: &Game<'_>, st: &Shared) {
    if st.borrow().started {
        return;
    }
    st.borrow_mut().started = true;
    // Flat stand-ins for objects whose pictures stall: queued once here (~t=0.4 s), long before any
    // placement, and owned by the state so `reload` never drops them (2026-12-20).
    st.borrow_mut().object_fallback = native_mesh::prewarm_object_fallback(g);
    reload(st);
    let shared = st.clone();
    g.every(TICK_MS, move |g| {
        tick_runtime(g, &shared);
        Ok(Flow::Continue)
    });
}

/// How far below its origin an object's lowest point is as it stands (negative: below). A tilted object is measured on
/// its collision mesh when it has one, else on the corners of its box.
fn lowest_offset(a: &AssetEntry, yaw_deg: f32, pitch_deg: f32, roll_deg: f32, scale: f32) -> f32 {
    if [pitch_deg, roll_deg].iter().all(|d| d.abs() < 1e-4 || (d.abs() - 360.0).abs() < 1e-4) { return a.bounds_min.z * scale; }
    let b = basis_from_euler(yaw_deg, pitch_deg, roll_deg);
    let height = |v: Vec3| b[0].z * v.x + b[1].z * v.y + b[2].z * v.z;
    let mut low = f32::MAX;
    if let Some(col) = &a.col {
        if col.shapes.iter().all(|sh| matches!(sh, ColShape::Mesh { .. })) {
            for sh in &col.shapes {
                if let ColShape::Mesh { verts, .. } = sh { for v in verts { low = low.min(height(*v)); } }
            }
        }
    }
    if low == f32::MAX {
        for i in 0..8u8 {
            let pick = |bit: u8, lo: f32, hi: f32| if i & bit == 0 { lo } else { hi };
            low = low.min(height(Vec3::new(pick(1, a.bounds_min.x, a.bounds_max.x), pick(2, a.bounds_min.y, a.bounds_max.y),
                pick(4, a.bounds_min.z, a.bounds_max.z))));
        }
    }
    low * scale
}

/// The loaded ground at (x, y) for an object whose lowest point is at `level` now (`None`: no height known yet). `probe`
/// finds the ground below a point, `terrain` is the coarse height map: bare land, below roads and runways, so it only
/// says where to look from. A level that ended up under the ground is looked for again from above.
fn loaded_ground(level: Option<f32>, terrain: Option<f32>, probe: impl Fn(f32) -> Option<f32>) -> Option<f32> {
    let near = level.and_then(|l| probe(l + 1.5));
    match (near, terrain) {
        (Some(z), Some(t)) if z < t - 1.0 => Some(probe(t + 4.0).map_or(z, |above| above.max(z))),
        (Some(z), _) => Some(z),
        (None, Some(t)) => probe(t + 4.0),
        (None, None) => None,
    }
}

/// Origin height at which the object stands on the ground, and whether the ground itself was loaded (else the coarse
/// height map was used).
fn ground_for_asset(a: &AssetEntry, at: Vec3, level: Option<f32>, rot: [f32; 3], scale: f32) -> Option<(f32, bool)> {
    let low = lowest_offset(a, rot[0], rot[1], rot[2], scale);
    let terrain = engine::terrain_height(at.x, at.y);
    match loaded_ground(level, terrain, |z| engine::ground_z(Vec3::new(at.x, at.y, z))) {
        Some(z) => Some((z - low, true)),
        None => terrain.map(|z| (z - low, false)),
    }
}

/// A saved placement's height on the ground: the loaded ground, else the height the launcher worked out on its map (it
/// knows roads and runways), else the coarse height map. The flag: the ground itself was not loaded yet.
fn placement_ground(rec: &PlacementRecord, found: Option<(f32, bool)>) -> Option<(f32, bool)> {
    match found {
        Some((z, true)) => Some((z, false)),
        _ if rec.pos.z != 0.0 => Some((rec.pos.z, true)),
        Some((z, _)) => Some((z, true)),
        None => None,
    }
}

/// Snapped placements that were put down before the ground around them was loaded: once it is, they are set onto it.
fn settle_placements(s: &mut State) {
    for i in 0..s.spawned.len() {
        let Some(put) = s.spawned[i].settle else { continue };
        let sp = &s.spawned[i];
        if (sp.pos - put).length() > 0.001 { s.spawned[i].settle = None; continue; }      // moved since: the user's
        let Some(asset) = s.assets.get(sp.asset_idx) else { continue };
        let rot = [sp.yaw_deg, sp.pitch_deg, sp.roll_deg];
        let level = sp.pos.z + lowest_offset(asset, rot[0], rot[1], rot[2], sp.scale);
        let Some((z, true)) = ground_for_asset(asset, sp.pos, Some(level), rot, sp.scale) else { continue };
        viper::log!("objects: settled {} on the ground: {:.3} -> {z:.3}", sp.asset_id, sp.pos.z);
        s.spawned[i].pos.z = z;
        s.spawned[i].dirty_transform = true;
        s.spawned[i].settle = None;
    }
}

fn cancel_placement_locked(g: &Game<'_>, s: &mut State) -> bool {
    let Some(pl) = s.placement.take() else { return false };
    pl.native.delete();
    gc_unused_native_swaps(g, s);
    if s.spawned.iter().all(|sp| !sp.uses_overlay()) {
        clear_overlay_scene(s);
    }
    s.version = s.version.wrapping_add(1);
    true
}

/// Called from `MenuHandler::tick` every home-thread frame while the menu is open:
/// - Auto-cancels Placement Mode if the player backed out of `PAGE_PLACE` with Backspace/Esc.
/// - Refreshes open Objects pages whenever `state.version` or placement ground validity changes.
pub fn tick_menu(g: &Game<'_>, st: &Shared, menu: &mut Menu) {
    let cur_page = menu.page().map(|p| p.id);
    let needs_refresh = {
        let mut s = st.borrow_mut();
        if s.placement.is_some() && cur_page != Some(PAGE_PLACE) {
            cancel_placement_locked(g, &mut s);
            viper::log!("objects: placement mode auto-cancelled on leaving Placement page");
        }
        let place_valid = s.placement.as_ref().map(|p| p.valid);
        let changed = s.version != s.shown_version || (cur_page == Some(PAGE_PLACE) && place_valid != s.shown_place_valid);
        if changed {
            s.shown_version = s.version;
            s.shown_place_valid = place_valid;
        }
        changed
    };
    if needs_refresh && cur_page.is_some_and(handles_page) {
        refresh_page(st, menu);
    }
}

/// Called when the F4 menu closes: cleanly cancels any active placement preview so no ghost
/// remains stuck on screen.
pub fn on_menu_closed(g: &Game<'_>, st: &Shared) {
    let mut s = st.borrow_mut();
    if cancel_placement_locked(g, &mut s) {
        viper::log!("objects: placement mode cancelled on menu close");
    }
}

fn tick_runtime(g: &Game<'_>, st: &Shared) {
    let now = sys::now_ms();
    let mut s = st.borrow_mut();
    let dt = if s.last_tick_ms == 0 {
        0.033
    } else {
        ((now.saturating_sub(s.last_tick_ms)) as f32 * 0.001).clamp(0.005, 0.1)
    };
    s.last_tick_ms = now;

    if now.saturating_sub(s.last_heartbeat_ms) >= HEARTBEAT_MS {
        s.last_heartbeat_ms = now;
        write_heartbeat(&s);
    }

    autospawn_reload(g, &mut s, now);
    if s.placement.is_none() { autospawn_tick(g, &mut s, now); }
    let mut state_changed = false;

    // 1. Update active placement ghost via rendered camera aim ray
    if let Some(mut pl) = s.placement.take() {
        if let Some(asset) = s.assets.get(pl.asset_idx) {
            let cam = g.rendered_camera();
            let [_, fwd, _] = math::basis_of(cam.rotation);
            let mut target = cam.position + fwd * pl.distance;
            if pl.snap_ground {
                if let Some((z, _)) = ground_for_asset(asset, target, Some(target.z), [pl.yaw_deg, pl.pitch_deg, pl.roll_deg], pl.scale) {
                    target.z = z + pl.z_offset;
                    pl.valid = true;
                } else {
                    target.z += pl.z_offset;
                    pl.valid = false;
                }
            } else {
                target.z += pl.z_offset;
                pl.valid = target.is_finite();
            }
            let mut dirty = pl.dirty_transform || (target - pl.pos).length() > 0.005;
            if dirty { pl.pos = target; }
            if tick_native_state(
                g,
                &mut s,
                pl.asset_idx,
                &pl.asset_id,
                &mut pl.native,
                pl.pos,
                pl.yaw_deg,
                pl.pitch_deg,
                pl.roll_deg,
                pl.scale,
                &mut dirty,
            ) {
                state_changed = true;
            }
            pl.dirty_transform = dirty;
        }
        s.placement = Some(pl);
    }

    // 2. Dynamic gravity & ground settling for non-frozen dynamic objects
    for i in 0..s.spawned.len() {
        if s.spawned[i].physics == PhysicsMode::Dynamic && !s.spawned[i].frozen {
            let aidx = s.spawned[i].asset_idx;
            if let Some(asset) = s.assets.get(aidx) {
                let scale = s.spawned[i].scale;
                let bottom_z = asset.bounds_min.z * scale;
                let prev_pos = s.spawned[i].pos;
                s.spawned[i].vel.z -= GRAVITY * dt;
                s.spawned[i].pos = s.spawned[i].pos + s.spawned[i].vel * dt;
                if let Some(gz) = engine::ground_z(Vec3::new(
                    s.spawned[i].pos.x,
                    s.spawned[i].pos.y,
                    s.spawned[i].pos.z + 1.5,
                )) {
                    let floor_origin_z = gz - bottom_z;
                    if s.spawned[i].pos.z <= floor_origin_z {
                        s.spawned[i].pos.z = floor_origin_z;
                        if s.spawned[i].vel.z < 0.0 {
                            s.spawned[i].vel.z = 0.0;
                        }
                        s.spawned[i].vel.x *= 0.8;
                        s.spawned[i].vel.y *= 0.8;
                    }
                }
                if (s.spawned[i].pos - prev_pos).length() > 1e-4 {
                    s.spawned[i].dirty_transform = true;
                }
            }
        }

        // Advance native entity state, texture binding, resync, and transform updates.
        let asset_idx = s.spawned[i].asset_idx;
        let asset_id = s.spawned[i].asset_id.clone();
        let pos = s.spawned[i].pos;
        let yaw = s.spawned[i].yaw_deg;
        let pitch = s.spawned[i].pitch_deg;
        let roll = s.spawned[i].roll_deg;
        let scale = s.spawned[i].scale;
        let mut native = core::mem::take(&mut s.spawned[i].native);
        let mut dirty = s.spawned[i].dirty_transform;
        if tick_native_state(g, &mut s, asset_idx, &asset_id, &mut native, pos, yaw, pitch, roll, scale, &mut dirty) {
            state_changed = true;
        }
        s.spawned[i].native = native;
        s.spawned[i].dirty_transform = dirty;
    }

    if state_changed {
        gc_unused_native_swaps(g, &mut s);
        s.version = s.version.wrapping_add(1);
    }


    // 3. FCOL1 player & vehicle collision response (blocking sides + walkable tabletops/stairs/ramps)
    if !s.spawned.is_empty() {
        if let Ok(me) = g.player() {
            match me.vehicle().ok().flatten() {
                None => {
                    s.prev_veh_pos = None;
                    if let Ok(raw_pos) = me.position() {
                        let prev_ped = s
                            .prev_ped_pos
                            .filter(|&p| (raw_pos - p).length() <= 3.0)
                            .unwrap_or(raw_pos);
                        let mut ped_pos = raw_pos;
                        let mut pushed_horiz = false;
                        let mut pushed_up = false;
                        let mut push_dir = Vec3::ZERO;
                        let mut hit_uid: Option<u32> = None;

                        for _iter in 0..3 {
                            let mut iter_hit = false;
                            let feet_z = ped_pos.z - PED_FEET_BELOW_CENTER;
                            let prev_feet_z = prev_ped.z - PED_FEET_BELOW_CENTER;
                            let z_offs = [0.38, 0.78, 1.18, 1.52];
                            for sp in &s.spawned {
                                if !sp.collision_on || !sp.native.ready() || sp.physics == PhysicsMode::Decorative {
                                    continue;
                                }
                                let Some(asset) = s.assets.get(sp.asset_idx) else { continue };
                                if sp.uses_overlay() && asset.slot.is_none() { continue; }
                                let Some(fcol) = asset.col.as_ref() else { continue };
                                let basis = basis_from_euler(sp.yaw_deg, sp.pitch_deg, sp.roll_deg);
                                let sc = sp.scale.max(0.05);
                                let r_local = PED_RADIUS / sc;
                                for &zo in &z_offs {
                                    let sample = Vec3::new(ped_pos.x, ped_pos.y, feet_z + zo);
                                    let lp = world_to_local(sample, sp.pos, basis, sc);
                                    if lp.x < fcol.bounds_min.x - r_local
                                        || lp.x > fcol.bounds_max.x + r_local
                                        || lp.y < fcol.bounds_min.y - r_local
                                        || lp.y > fcol.bounds_max.y + r_local
                                        || lp.z < fcol.bounds_min.z - r_local
                                        || lp.z > fcol.bounds_max.z + r_local
                                    {
                                        continue;
                                    }
                                    let prev_sample = Vec3::new(prev_ped.x, prev_ped.y, prev_feet_z + zo);
                                    let prev_lp = world_to_local(prev_sample, sp.pos, basis, sc);
                                    for sh in &fcol.shapes {
                                        if let Some((n_loc, depth_loc)) = sphere_vs_shape(lp, prev_lp, r_local, sh) {
                                            let nw = normalize(local_dir_to_world(n_loc, basis));
                                            let depth = (depth_loc * sc).min(0.65);
                                            if nw.z > 0.55 {
                                                ped_pos.z += depth * nw.z;
                                                pushed_up = true;
                                            } else {
                                                let h = Vec3::new(nw.x, nw.y, 0.0);
                                                let hl = h.length();
                                                let hn = if hl > 1e-4 { h * (1.0 / hl) } else { nw };
                                                ped_pos.x += hn.x * depth;
                                                ped_pos.y += hn.y * depth;
                                                push_dir = push_dir + hn;
                                                pushed_horiz = true;
                                            }
                                            hit_uid = Some(sp.uid);
                                            iter_hit = true;
                                        }
                                    }
                                }
                            }
                            if !iter_hit {
                                break;
                            }
                        }

                        if pushed_horiz || pushed_up {
                            // CPed rejects Entity::set_position; move via CPed's own SetPosition virtual.
                            unsafe { engine::set_ped_position(me.address(), ped_pos, true) };
                            if let Some(mut v) = unsafe { engine::velocity(me.address()) } {
                                if pushed_horiz && push_dir.length() > 1e-4 {
                                    let hn = normalize(Vec3::new(push_dir.x, push_dir.y, 0.0));
                                    let vn = v.x * hn.x + v.y * hn.y;
                                    if vn < 0.0 {
                                        v.x -= hn.x * vn;
                                        v.y -= hn.y * vn;
                                    }
                                }
                                if pushed_up && v.z < 0.0 {
                                    v.z = 0.0;
                                }
                                unsafe { engine::set_velocity(me.address(), v) };
                            }
                            if now.saturating_sub(s.last_col_log_ms) >= 3_000 {
                                s.last_col_log_ms = now;
                                viper::log!(
                                    "objects: collision blocked player on #{} (horiz={} up={})",
                                    hit_uid.unwrap_or(0),
                                    pushed_horiz,
                                    pushed_up
                                );
                            }
                        }
                        s.prev_ped_pos = Some(ped_pos);
                    }
                }
                Some(veh) => {
                    s.prev_ped_pos = None;
                    if let Ok(raw_vpos) = veh.position() {
                        let prev_veh = s
                            .prev_veh_pos
                            .filter(|&p| (raw_vpos - p).length() <= 6.0)
                            .unwrap_or(raw_vpos);
                        let mut vpos = raw_vpos;
                        let [vr, vf, vu] = unsafe { engine::basis(veh.address()) };
                        let mut pushed = false;
                        let mut push_dir = Vec3::ZERO;
                        const VEH_R: f32 = 0.72;
                        let offsets = [
                            (0.0, 0.0, 0.65),
                            (-0.90, 1.85, 0.65),
                            (0.90, 1.85, 0.65),
                            (-0.90, -1.85, 0.65),
                            (0.90, -1.85, 0.65),
                            (0.0, 2.10, 0.65),
                        ];
                        for _iter in 0..2 {
                            let mut iter_hit = false;
                            for sp in &s.spawned {
                                if !sp.collision_on || !sp.native.ready() || sp.physics == PhysicsMode::Decorative {
                                    continue;
                                }
                                let Some(asset) = s.assets.get(sp.asset_idx) else { continue };
                                if sp.uses_overlay() && asset.slot.is_none() { continue; }
                                let Some(fcol) = asset.col.as_ref() else { continue };
                                let basis = basis_from_euler(sp.yaw_deg, sp.pitch_deg, sp.roll_deg);
                                let sc = sp.scale.max(0.05);
                                let r_local = VEH_R / sc;
                                for &(ox, oy, oz) in &offsets {
                                    let off_w = vr * ox + vf * oy + vu * oz;
                                    let sample = vpos + off_w;
                                    let lp = world_to_local(sample, sp.pos, basis, sc);
                                    if lp.x < fcol.bounds_min.x - r_local
                                        || lp.x > fcol.bounds_max.x + r_local
                                        || lp.y < fcol.bounds_min.y - r_local
                                        || lp.y > fcol.bounds_max.y + r_local
                                        || lp.z < fcol.bounds_min.z - r_local
                                        || lp.z > fcol.bounds_max.z + r_local
                                    {
                                        continue;
                                    }
                                    let prev_lp = world_to_local(prev_veh + off_w, sp.pos, basis, sc);
                                    for sh in &fcol.shapes {
                                        if let Some((n_loc, depth_loc)) = sphere_vs_shape(lp, prev_lp, r_local, sh) {
                                            let nw = normalize(local_dir_to_world(n_loc, basis));
                                            let depth = (depth_loc * sc).min(0.85);
                                            let outward = if nw.z < 0.0 { Vec3::new(nw.x, nw.y, 0.0) } else { nw };
                                            if outward.length() < 1e-4 { continue; }
                                            vpos = vpos + outward * depth;
                                            push_dir = push_dir + outward;
                                            pushed = true;
                                            iter_hit = true;
                                        }
                                    }
                                }
                            }
                            if !iter_hit {
                                break;
                            }
                        }
                        if pushed {
                            let _ = unsafe { engine::set_entity_position(veh.address(), vpos, true) };
                            if let Some(mut v) = unsafe { engine::velocity(veh.address()) } {
                                if push_dir.length() > 1e-4 {
                                    let n = normalize(push_dir);
                                    let vn = v.dot(n);
                                    if vn < 0.0 {
                                        v = v - n * (vn * 1.15);
                                    }
                                    unsafe { engine::set_velocity(veh.address(), v) };
                                }
                            }
                        }
                        s.prev_veh_pos = Some(vpos);
                    }
                }
            }
        }
    }

    // 3b. Other peds and vehicles: the borrowed stock prop's physics is off (its shape is not ours), so nothing in the
    // game collides with a custom object by itself; push NPCs and AI cars out of it the way the player is (2026-12-19).
    if !s.spawned.is_empty() {
        let me_addr = g.player().map(|p| p.address()).unwrap_or(0);
        let player_pos = g.player().and_then(|p| p.position()).ok();
        let my_veh = g.player().ok().and_then(|p| p.vehicle().ok().flatten().map(|v| v.address())).unwrap_or(0);
        for sp in &s.spawned {
            if !sp.collision_on || !sp.native.ready() || sp.physics == PhysicsMode::Decorative {
                continue;
            }
            let Some(asset) = s.assets.get(sp.asset_idx) else { continue };
            let Some(fcol) = asset.col.as_ref() else { continue };
            let basis = basis_from_euler(sp.yaw_deg, sp.pitch_deg, sp.roll_deg);
            let sc = sp.scale.max(0.05);
            let mid = (fcol.bounds_min + fcol.bounds_max) * 0.5;
            let centre = sp.pos + local_dir_to_world(mid, basis) * sc;
            let reach = (fcol.bounds_max - fcol.bounds_min).length() * 0.5 * sc + 3.0;
            if player_pos.is_some_and(|p| (p-centre).length() > reach+30.0) { continue; }
            // the horizontal push that moves spheres of radius `r` at `samples` (world) out of the object
            let push = |samples: &[Vec3], r: f32| -> Option<Vec3> {
                let r_local = r / sc;
                let mut total = Vec3::ZERO;
                for &w in samples {
                    let lp = world_to_local(w, sp.pos, basis, sc);
                    if lp.x < fcol.bounds_min.x - r_local || lp.x > fcol.bounds_max.x + r_local
                        || lp.y < fcol.bounds_min.y - r_local || lp.y > fcol.bounds_max.y + r_local
                        || lp.z < fcol.bounds_min.z - r_local || lp.z > fcol.bounds_max.z + r_local
                    {
                        continue;
                    }
                    for sh in &fcol.shapes {
                        if let Some((n_loc, depth_loc)) = sphere_vs_shape(lp, lp, r_local, sh) {
                            let nw = normalize(local_dir_to_world(n_loc, basis));
                            if nw.z > 0.55 {
                                continue; // a floor or step they stand on
                            }
                            let h = Vec3::new(nw.x, nw.y, 0.0);
                            if h.length() < 1e-4 {
                                continue;
                            }
                            total = total + normalize(h) * (depth_loc * sc).min(0.5);
                        }
                    }
                }
                (total.length() > 1e-4).then_some(total)
            };
            for ped in g.peds_near(centre, reach).into_iter().take(32) {
                if ped.address() == me_addr || ped.vehicle().ok().flatten().is_some() {
                    continue;
                }
                let Ok(pp) = ped.position() else { continue };
                let feet = pp.z - PED_FEET_BELOW_CENTER;
                let samples = [Vec3::new(pp.x, pp.y, feet + 0.5), Vec3::new(pp.x, pp.y, feet + 1.0), Vec3::new(pp.x, pp.y, feet + 1.5)];
                if let Some(d) = push(&samples, PED_RADIUS) {
                    unsafe { engine::set_ped_position(ped.address(), pp + d, true) };
                    if let Some(mut v) = unsafe { engine::velocity(ped.address()) } {
                        let n = normalize(d);
                        let vn = v.x * n.x + v.y * n.y;
                        if vn < 0.0 {
                            v.x -= n.x * vn;
                            v.y -= n.y * vn;
                            unsafe { engine::set_velocity(ped.address(), v) };
                        }
                    }
                }
            }
            let vehicles = g.entities_near(viper::EntityKind::Vehicle, centre, reach + 3.0).unwrap_or_default();
            for veh in vehicles.into_iter().filter_map(|e| e.as_vehicle()).take(16) {
                if veh.address() == my_veh {
                    continue;
                }
                let Ok(vp) = veh.position() else { continue };
                let [vr, vf, vu] = unsafe { engine::basis(veh.address()) };
                let samples: Vec<Vec3> = [(0.0, 0.0), (-0.9, 1.85), (0.9, 1.85), (-0.9, -1.85), (0.9, -1.85), (0.0, 2.1)]
                    .iter()
                    .map(|&(ox, oy)| vp + vr * ox + vf * oy + vu * 0.65)
                    .collect();
                if let Some(d) = push(&samples, 0.72) {
                    let _ = unsafe { engine::set_entity_position(veh.address(), vp + d, true) };
                    if let Some(mut v) = unsafe { engine::velocity(veh.address()) } {
                        let n = normalize(d);
                        let vn = v.dot(n);
                        if vn < 0.0 {
                            v = v - n * (vn * 1.15);
                            unsafe { engine::set_velocity(veh.address(), v) };
                        }
                    }
                }
            }
        }
    }

    // 4. Submit the temporary preview while assembling native draws; clear it once all are ready.
    if !s.renderer.ready() {
        return;
    }
    let any_overlay_spawned = s.spawned.iter().any(|sp| sp.uses_overlay());
    let overlay_placement = s.placement.as_ref().is_some_and(|pl| pl.native.needs_preview());
    if !any_overlay_spawned && !overlay_placement {
        if s.renderer == Renderer::FallbackD3d12 {
            fallback_d3d12::clear();
        }
        return;
    }
    let cam = SceneCamera::from_game(g);
    let mut insts: Vec<Instance> = Vec::with_capacity(s.spawned.len() * 2 + 2);
    for sp in &s.spawned {
        if !sp.uses_overlay() {
            continue;
        }
        let Some(asset) = s.assets.get(sp.asset_idx) else { continue };
        let Some(slot) = asset.slot else { continue };
        let b = basis_from_euler(sp.yaw_deg, sp.pitch_deg, sp.roll_deg);
        insts.push(Instance::new(slot, sp.pos, sp.scale).with_basis(b[0], b[1], b[2]));
        let rad = ((asset.bounds_max.x - asset.bounds_min.x)
            .max(asset.bounds_max.y - asset.bounds_min.y)
            * 0.5
            * sp.scale)
            .clamp(0.25, 4.0);
        insts.push(Instance::ground_shadow(
            Vec3::new(sp.pos.x, sp.pos.y, sp.pos.z + asset.bounds_min.z * sp.scale + 0.02),
            rad,
        ));
    }
    if let Some(pl) = &s.placement {
        if pl.native.needs_preview() {
            if let Some(asset) = s.assets.get(pl.asset_idx) {
                if let Some(slot) = asset.slot {
                    let b = basis_from_euler(pl.yaw_deg, pl.pitch_deg, pl.roll_deg);
                    let ghost_scale = pl.scale * if pl.valid { 1.0 } else { 0.94 };
                    insts.push(Instance::new(slot, pl.pos, ghost_scale).with_basis(b[0], b[1], b[2]));
                    let rad = ((asset.bounds_max.x - asset.bounds_min.x)
                        .max(asset.bounds_max.y - asset.bounds_min.y)
                        * 0.5
                        * pl.scale)
                        .clamp(0.3, 4.0);
                    insts.push(Instance::ground_shadow(
                        Vec3::new(pl.pos.x, pl.pos.y, pl.pos.z + asset.bounds_min.z * pl.scale + 0.03),
                        rad,
                    ));
                }
            }
        }
    }
    match s.renderer {
        Renderer::HostScene3d => scene3d::submit(&cam, &insts),
        Renderer::FallbackD3d12 => fallback_d3d12::submit(&cam, &insts),
        Renderer::None => {}
    }
}

// -- spawn / probe / edit operations -------------------------------------------------------

/// Moves a spawn point along `fwd` until the object's horizontal footprint no longer contains
/// the player.
fn spawn_clear_of_player(bounds_min: Vec3, bounds_max: Vec3, mut at: Vec3, player: Vec3, fwd: Vec3) -> Vec3 {
    const PAD: f32 = 0.6;
    let right = Vec3::new(fwd.y, -fwd.x, 0.0);
    for _ in 0..24 {
        let rel = player - at;
        let lx = rel.x * right.x + rel.y * right.y;
        let ly = rel.x * fwd.x + rel.y * fwd.y;
        let inside = lx > bounds_min.x - PAD
            && lx < bounds_max.x + PAD
            && ly > bounds_min.y - PAD
            && ly < bounds_max.y + PAD;
        if !inside {
            break;
        }
        at = at + fwd * 0.5;
    }
    at
}

fn spawn_instance(
    _g: &Game<'_>,
    st: &Shared,
    asset_idx: usize,
    pos: Vec3,
    yaw_deg: f32,
    pitch_deg: f32,
    roll_deg: f32,
    scale: f32,
    snap: bool,
    existing_native: Option<NativeState>,
) -> String {
    let mut s = st.borrow_mut();
    match spawn_instance_locked(&mut s, asset_idx, pos, yaw_deg, pitch_deg, roll_deg, scale, snap, existing_native, None) {
        Ok(_) => s.status.clone(),
        Err(msg) => msg,
    }
}

fn spawn_instance_locked(
    s: &mut State, asset_idx: usize, pos: Vec3, yaw_deg: f32, pitch_deg: f32, roll_deg: f32,
    scale: f32, snap: bool, existing_native: Option<NativeState>, placement_id: Option<String>,
) -> Result<u32, String> {
    let Some(asset) = s.assets.get(asset_idx).cloned() else {
        return Err(String::from("Object not found."));
    };
    if asset.native_prep.is_none() && asset.slot.is_none() {
        return Err(asset
            .load_error
            .unwrap_or_else(|| String::from("Object model could not be loaded.")));
    }
    if existing_native.is_none() && s.spawned.iter().any(|sp| sp.asset_id == asset.id && sp.native.progress().is_some()) {
        return Err(String::from("This object is still preparing. Wait for it before spawning another."));
    }
    let mut at = pos;
    if snap {
        let rot = [yaw_deg, pitch_deg, roll_deg];
        let level = at.z + lowest_offset(&asset, yaw_deg, pitch_deg, roll_deg, scale);
        if let Some((z, _)) = ground_for_asset(&asset, at, Some(level), rot, scale) {
            at.z = z;
        }
    }

    let native_state = if let Some(ns) = existing_native {
        ns
    } else if let Some(prep) = asset.native_prep.as_ref() {
        NativeState::new_parts(prep.parts.len())
    } else if asset.slot.is_some() {
        NativeState::Overlay
    } else {
        return Err(asset.load_error.unwrap_or_else(|| String::from("Object model could not be loaded.")));
    };

    s.next_uid = s.next_uid.wrapping_add(1).max(1);
    let uid = s.next_uid;
    let collision_on = asset.physics != PhysicsMode::Decorative && asset.col.is_some();
    let automatic = placement_id.is_some();
    s.spawned.push(Spawned {
        placement_id,
        uid,
        asset_idx,
        asset_id: asset.id.clone(),
        pos: at,
        yaw_deg,
        pitch_deg,
        roll_deg,
        scale,
        vel: Vec3::ZERO,
        physics: asset.physics,
        frozen: asset.physics == PhysicsMode::Frozen || asset.physics == PhysicsMode::Static,
        collision_on,
        native: native_state,
        dirty_transform: true,
        settle: None,
    });
    if !automatic { s.selected_spawned = Some(uid); }
    s.version = s.version.wrapping_add(1);
    let action = if s.spawned.last().is_some_and(|sp| sp.native.progress().is_some()) { "Preparing" } else { "Spawned" };
    let msg = format!(
        "{action} #{uid} {} ({}) at ({:.1}, {:.1}, {:.1})",
        asset.name,
        asset.physics.label(),
        at.x,
        at.y,
        at.z
    );
    s.status = msg.clone();
    viper::log!(
        "objects: place uid={uid} asset_id={} pos=({}, {}, {}) rot=(yaw={}, pitch={}, roll={}) scale={} col={collision_on}",
        asset.id,
        at.x,
        at.y,
        at.z,
        yaw_deg,
        pitch_deg,
        roll_deg,
        scale
    );
    Ok(uid)
}







// -- Ped spawner (same model list as Player -> Set model) ----------------------------------

fn spawn_npc_ped(g: &Game<'_>, st: &Shared, key: u64, name: &'static str, use_mandy_cmd: bool) -> String {
    if let Some(who) = st.borrow().ped_spawning {
        return format!("Still spawning {who}...");
    }
    let target = Model::from_hash(key);
    let me_addr = g.player().map(|p| p.address()).unwrap_or(0);
    let before: Vec<usize> = g
        .peds()
        .into_iter()
        .filter(|p| p.model().is_ok_and(|m| m == target))
        .map(|p| p.address())
        .collect();

    let st2 = st.clone();
    let until = g.now_ms() + PED_SPAWN_WAIT_MS;
    let mut asked = false;
    let task = g.every(200, move |g| {
        let finish = |st: &Shared, msg: String| {
            viper::log!("objects: ped spawner: {msg}");
            let mut s = st.borrow_mut();
            s.ped_spawning = None;
            s.ped_spawn_task = None;
            s.status = msg;
            s.version = s.version.wrapping_add(1);
        };
        if g.now_ms() >= until {
            let why = if !asked {
                format!("{name}'s model didn't load in time.")
            } else {
                format!("{name} didn't appear (check shvi.log).")
            };
            finish(&st2, why);
            return Ok(Flow::Stop);
        }
        if !asked {
            if !use_mandy_cmd {
                match g.request_model(target) {
                    Ok(true) => {}
                    Ok(false) => return Ok(Flow::Continue),
                    Err(e) => {
                        finish(&st2, format!("Couldn't load {name}: {e}"));
                        return Ok(Flow::Stop);
                    }
                }
            }
            let cmd = if use_mandy_cmd {
                String::from("settings.experimental on\r\nspawn.mandy\r\n")
            } else {
                format!("settings.experimental on\r\nspawn.ped_key {key:#x}\r\n")
            };
            if !crate::request_shvi_cmd(cmd.as_bytes()) {
                return Ok(Flow::Continue);
            }
            viper::log!("objects: ped spawner requested {name} (key={key:#x}) via SHVI");
            asked = true;
            return Ok(Flow::Continue);
        }
        let found = g
            .peds()
            .into_iter()
            .find(|p| p.address() != me_addr && p.model().is_ok_and(|m| m == target) && !before.contains(&p.address()));
        if let Some(ped) = found {
            let addr = ped.address();
            {
                let mut s = st2.borrow_mut();
                if !s.spawned_peds.contains(&addr) {
                    s.spawned_peds.push(addr);
                }
            }
            finish(&st2, format!("Spawned {name} (ped {addr:#x})"));
            return Ok(Flow::Stop);
        }
        Ok(Flow::Continue)
    });
    let mut s = st.borrow_mut();
    s.ped_spawning = Some(name);
    s.ped_spawn_task = Some(task);
    s.version = s.version.wrapping_add(1);
    format!("Spawning {name}...")
}

fn delete_spawned_peds(g: &Game<'_>, st: &Shared) -> String {
    let me_addr = g.player().map(|p| p.address()).unwrap_or(0);
    let mut s = st.borrow_mut();
    let addrs = core::mem::take(&mut s.spawned_peds);
    let mut count = 0usize;
    for addr in addrs {
        if addr == me_addr {
            continue;
        }
        if let Some(p) = g.ped_at(addr) {
            // SHVI-created peds can hang/crash the game if hard-deleted via DELETE_PED;
            // safely dismiss them out of the world (frozen 2 km up, no collision, tasks cleared).
            let _ = p.clear_tasks();
            if let Ok(at) = p.position() {
                let _ = p.teleport(at + Vec3::new(0.0, 0.0, 2_000.0));
            }
            let raw_h = unsafe { engine::script_handle(p.address()) };
            if raw_h[0] != 0 {
                let h = Handle(raw_h);
                s.natives.freeze(h, true);
                s.natives.set_collision(h, false);
            }
            count += 1;
        }
    }
    s.version = s.version.wrapping_add(1);
    if count == 0 {
        return String::from("No spawned peds to remove.");
    }
    viper::log!("objects: dismissed {count} spawned ped(s) out of world");
    format!("Removed {count} spawned ped(s).")
}

fn spawn_nearest_stock_prop(g: &Game<'_>, st: &Shared) -> String {
    let Ok(me) = g.player() else { return String::from("No player.") };
    let Ok(ppos) = me.position() else { return String::from("No player position.") };
    let heading = me.heading().unwrap_or(0.0);
    let fwd = math::forward(heading);
    let at = ppos + fwd * 4.0;
    let exclude: Vec<u64> = st.borrow().native_swaps.values().map(|v| v.host_model).collect();
    let near = g.objects_near(ppos, 60.0);
    for o in near {
        let Ok(m) = o.model() else { continue };
        if m.hash() == 0 || exclude.contains(&m.hash()) {
            continue;
        }
        if o.is_pickup().unwrap_or(false) {
            continue;
        }
        if let Ok(spawned) = g.spawn_object_on_ground(m, at, heading) {
            let addr = spawned.address();
            let placed = spawned.position().unwrap_or(at);
            let ent = NativeEnt { ptr: addr, slot: spawned.slot(), host_model: m.hash() };
            let mut s = st.borrow_mut();
            s.stock_spawned.push(ent);
            s.version = s.version.wrapping_add(1);
            viper::log!(
                "objects: place stock ent={addr:#x} model={:#x} pos=({}, {}, {}) heading={}",
                m.hash(),
                placed.x,
                placed.y,
                placed.z,
                heading
            );
            return format!("Spawned stock prop {:#x} ahead of you.", m.hash());
        }
    }
    String::from("No nearby stock prop could be copied here.")
}

fn delete_spawned_stock_props(st: &Shared) -> String {
    let mut s = st.borrow_mut();
    let n = s.stock_spawned.len();
    for ent in s.stock_spawned.drain(..) {
        ent.delete();
    }
    s.version = s.version.wrapping_add(1);
    format!("Removed {n} spawned stock prop(s).")
}

// -- F4 -> Objects menu pages & handlers ---------------------------------------------------

pub fn main_row() -> Row {
    Row::submenu("Objects").description("Spawn custom 3D objects, placement mode, ped spawner, and stock props.")
}

pub fn root_page(st: &Shared) -> Page {
    reload_if_changed(st);
    Page::new(PAGE_ROOT, "Objects", root_rows(st))
}

pub fn root_rows(st: &Shared) -> Vec<Row> {
    let s = st.borrow();
    vec![
        Row::submenu("Custom Objects")
            .detail(format!("{}", s.assets.len()))
            .description("Objects built in FurrVI Studio -> Asset Workshop -> Object Spawner."),
        Row::submenu("Spawned Objects")
            .detail(format!("{}", s.spawned.len()))
            .description("Move, rotate, scale, freeze, toggle collision, duplicate or delete placed custom objects."),
        Row::action("Delete last spawned object").description("Removes the most recently spawned custom object."),
        Row::action("Clear spawned custom objects")
            .detail(format!("{}", s.spawned.len()))
            .description("Removes every spawned custom object from the world."),
        Row::action("Reload custom objects")
            .description(if s.status.is_empty() { "Re-read the Object Spawner manifest without restarting." } else { s.status.as_str() }),
        Row::submenu("Ped Spawner")
            .description("Spawn Jason, Lucia, Mandy, or any character from the full cast."),
        Row::submenu("Stock Props")
            .detail(format!("{}", s.stock_spawned.len()))
            .description("Copy and spawn nearby world props."),
    ]
}

fn custom_list_rows(st: &Shared) -> Vec<Row> {
    let s = st.borrow();
    if s.assets.is_empty() {
        return vec![Row::action("No custom objects built yet")
            .description("Open FurrVI Studio -> Asset Workshop -> Object Spawner, import a 3D model and click Build.")];
    }
    s.assets
        .iter()
        .map(|a| {
            let detail = if a.native_prep.is_some() || a.slot.is_some() {
                String::from(a.physics.label())
            } else {
                String::from("unloaded")
            };
            let desc = match &a.load_error {
                Some(e) => e.clone(),
                None => format!(
                    "{:.2}x{:.2}x{:.2}m | {} collider(s) ({})",
                    a.bounds_max.x - a.bounds_min.x,
                    a.bounds_max.y - a.bounds_min.y,
                    a.bounds_max.z - a.bounds_min.z,
                    a.collider_count,
                    a.col_mode
                ),
            };
            Row::submenu(a.name.clone()).detail(detail).description(desc)
        })
        .collect()
}

fn asset_rows(st: &Shared) -> Vec<Row> {
    let s = st.borrow();
    let Some(a) = s.selected_asset.and_then(|i| s.assets.get(i)) else {
        return vec![Row::action("Object unavailable")];
    };
    let mesh_info = match a.native_prep.as_ref() {
        Some(p) => format!("{} source verts, {} tris, {} draws", p.orig_verts, p.orig_tris, p.parts.len()),
        None => String::from("ready"),
    };
    vec![
        Row::action("Spawn in front of player")
            .description("Places the object ahead of you on the ground."),
        Row::action("Spawn at player position")
            .description("Places next to you (nudged clear so you don't get stuck inside)."),
        Row::submenu("Placement mode (live preview)")
            .description("Aim with the camera to preview position, size, rotation, snap to ground and confirm."),
        Row::action("Info")
            .detail(format!("{} · {} col", a.physics.label(), a.collider_count))
            .description(format!("{mesh_info} | ID: {} | stamp: {}", a.id, a.stamp)),
    ]
}

fn place_rows(st: &Shared) -> Vec<Row> {
    let s = st.borrow();
    let Some(pl) = &s.placement else {
        return vec![Row::action("Placement inactive")];
    };
    let native_failed = matches!(pl.native, NativeState::Overlay) && s.assets.get(pl.asset_idx).is_some_and(|a| a.native_prep.is_some());
    let (label, status, help) = if let Some((ready, total)) = pl.native.progress() {
        ("Preparing object", format!("{ready}/{total}"), "Visual preview is shown while the game object assembles.")
    } else if native_failed {
        ("Object unavailable", String::from("Retry"), "Native loading failed. Cancel and retry in a loaded area.")
    } else {
        ("Confirm placement", String::from(if pl.valid { "Valid" } else { "No ground hit" }), "Place this object at the preview location.")
    };
    vec![
        Row::action(label).detail(status).description(help),
        Row::action("Cancel placement").description("Exit placement mode without spawning."),
        Row::value("Distance", format!("{:.1} m", pl.distance)).description("Left / Right: move preview closer or further."),
        Row::value("Size", format!("{:.2}x", pl.scale)).description("Left / Right: resize preview smaller or larger (0.10x to 10.0x)."),
        Row::value("Rotate Yaw", format!("{:.0}\u{b0}", pl.yaw_deg)).description("Left / Right: rotate around vertical axis (15\u{b0})."),
        Row::value("Rotate Pitch", format!("{:.0}\u{b0}", pl.pitch_deg)).description("Left / Right: tilt forward / backward (15\u{b0})."),
        Row::value("Rotate Roll", format!("{:.0}\u{b0}", pl.roll_deg)).description("Left / Right: roll side to side (15\u{b0})."),
        Row::value("Vertical offset", format!("{:+.2} m", pl.z_offset)).description("Left / Right: raise or lower by 0.10 m."),
        Row::toggle("Snap to ground", pl.snap_ground).description("Rest the object's bottom on the ground below."),
    ]
}

fn spawned_rows(st: &Shared) -> Vec<Row> {
    let s = st.borrow();
    if s.spawned.is_empty() {
        return vec![Row::action("No spawned custom objects").description("Spawn one from Custom Objects first.")];
    }
    s.spawned
        .iter()
        .map(|sp| {
            let name = s.assets.get(sp.asset_idx).map_or("Object", |a| a.name.as_str());
            let detail = if let Some((ready, total)) = sp.native.progress() {
                format!("Loading {ready}/{total}")
            } else if sp.frozen { String::from("Frozen") } else { String::from(sp.physics.label()) };
            Row::submenu(format!("#{} {}{}", sp.uid, name, if sp.placement_id.is_some() { " [auto]" } else { "" }))
                .detail(detail)
                .description(format!(
                    "({:.1}, {:.1}, {:.1}) | Size {:.2}x | Collision {}",
                    sp.pos.x,
                    sp.pos.y,
                    sp.pos.z,
                    sp.scale,
                    if sp.collision_on { "ON" } else { "OFF" }
                ))
        })
        .collect()
}

fn edit_rows(st: &Shared) -> Vec<Row> {
    let s = st.borrow();
    let Some(uid) = s.selected_spawned else { return vec![Row::action("None selected")] };
    let Some(sp) = s.spawned.iter().find(|x| x.uid == uid) else {
        return vec![Row::action("Object deleted").description("Go back to Spawned Objects.")];
    };
    vec![
        Row::value("Move X", format!("{:.2}", sp.pos.x)).description("Left / Right: +/- 0.25 m."),
        Row::value("Move Y", format!("{:.2}", sp.pos.y)).description("Left / Right: +/- 0.25 m."),
        Row::value("Move Z", format!("{:.2}", sp.pos.z)).description("Left / Right: +/- 0.25 m."),
        Row::value("Rotate Yaw", format!("{:.0}\u{b0}", sp.yaw_deg)).description("Left / Right: +/- 15\u{b0}."),
        Row::value("Rotate Pitch", format!("{:.0}\u{b0}", sp.pitch_deg)).description("Left / Right: +/- 15\u{b0}."),
        Row::value("Rotate Roll", format!("{:.0}\u{b0}", sp.roll_deg)).description("Left / Right: +/- 15\u{b0}."),
        Row::value("Size", format!("{:.2}x", sp.scale)).description("Left / Right: resize smaller or larger (0.10x to 10.0x)."),
        Row::action("Snap to ground").description("Seat the object's bottom on the ground beneath it."),
        Row::toggle("Freeze", sp.frozen).description("Freeze or unfreeze dynamic gravity."),
        Row::toggle("Collision", sp.collision_on).description("Toggle solid collision on this object."),
        Row::action("Duplicate").description("Spawn another copy of this object nearby."),
        Row::action("Delete").description("Remove this spawned object from the world."),
    ]
}

fn stock_rows(st: &Shared) -> Vec<Row> {
    let n = st.borrow().stock_spawned.len();
    vec![
        Row::action("Spawn nearest stock prop").description("Copy and spawn the nearest loaded world prop 4 m ahead of you."),
        Row::action("Delete spawned stock props")
            .detail(format!("{n}"))
            .description("Remove stock props spawned from this menu."),
    ]
}

fn ped_spawn_rows(st: &Shared) -> Vec<Row> {
    let s = st.borrow();
    let loading = s.ped_spawning;
    let mut rows: Vec<Row> = character::CHARACTERS
        .iter()
        .map(|&(name, ..)| {
            Row::action(name)
                .detail(if loading == Some(name) { "spawning..." } else { "" })
                .description(format!("Spawn {name} ahead of you."))
        })
        .collect();
    rows.push(
        Row::submenu("More characters")
            .description("Hundreds of story and side characters. Type a name to search (Shift+W / Shift+S for W and S)."),
    );
    rows.push(
        Row::action("Delete spawned peds")
            .detail(format!("{}", s.spawned_peds.len()))
            .description("Remove peds spawned from this menu."),
    );
    rows
}

fn ped_cast_rows(st: &Shared) -> Vec<Row> {
    let s = st.borrow();
    if s.ped_cast_shown.is_empty() {
        return vec![Row::action("No characters match").description("Try another name.")];
    }
    let loading = s.ped_spawning;
    s.ped_cast_shown
        .iter()
        .map(|&i| {
            let (_, name, model, _) = CAST[i];
            Row::action(name)
                .detail(if loading == Some(name) { "spawning..." } else { "" })
                .description(format!("{model}. Type to search (Shift+W/S for W, S); Backspace erases."))
        })
        .collect()
}

pub fn handles_page(page: u32) -> bool {
    matches!(
        page,
        PAGE_ROOT
            | PAGE_CUSTOM
            | PAGE_ASSET
            | PAGE_PLACE
            | PAGE_SPAWNED
            | PAGE_EDIT
            | PAGE_STOCK
            | PAGE_PED_SPAWN
            | PAGE_PED_CAST
    )
}

pub fn refresh_page(st: &Shared, menu: &mut Menu) {
    let Some(p) = menu.page_mut() else { return };
    let rows = match p.id {
        PAGE_ROOT => root_rows(st),
        PAGE_CUSTOM => custom_list_rows(st),
        PAGE_ASSET => asset_rows(st),
        PAGE_PLACE => place_rows(st),
        PAGE_SPAWNED => spawned_rows(st),
        PAGE_EDIT => edit_rows(st),
        PAGE_STOCK => stock_rows(st),
        PAGE_PED_SPAWN => ped_spawn_rows(st),
        PAGE_PED_CAST => ped_cast_rows(st),
        _ => return,
    };
    p.set_rows(rows);
}

pub fn on_search(g: &Game<'_>, st: &Shared, menu: &mut Menu, page: u32, text: String) {
    if page != PAGE_PED_CAST {
        return;
    }
    let ch = st.borrow().character.clone();
    let shown = character::cast_list(g, &ch, &text);
    {
        let mut s = st.borrow_mut();
        s.ped_cast_filter = text.clone();
        s.ped_cast_shown = shown;
    }
    let rows = ped_cast_rows(st);
    if let Some(p) = menu.page_mut() {
        p.title = if text.is_empty() {
            String::from("More characters")
        } else {
            format!("Search: {text}")
        };
        p.set_rows(rows);
    }
}

pub fn on_selected(g: &Game<'_>, st: &Shared, menu: &mut Menu, page: u32, row: usize) -> Option<String> {
    match page {
        PAGE_ROOT => match row {
            0 => {
                reload_if_changed(st);
                menu.push(Page::new(PAGE_CUSTOM, "Custom Objects", custom_list_rows(st)));
                None
            }
            1 => {
                menu.push(Page::new(PAGE_SPAWNED, "Spawned Objects", spawned_rows(st)));
                None
            }
            2 => {
                let mut s = st.borrow_mut();
                if let Some(sp) = s.spawned.pop() {
                    sp.native.delete();
                    gc_unused_native_swaps(g, &mut s);
                    if s.spawned.iter().all(|x| !x.uses_overlay()) && s.placement.is_none() {
                        clear_overlay_scene(&s);
                    }
                    let msg = format!("Deleted #{}", sp.uid);
                    s.status = msg.clone();
                    s.version = s.version.wrapping_add(1);
                    drop(s);
                    refresh_page(st, menu);
                    Some(msg)
                } else {
                    Some(String::from("No spawned custom objects to delete."))
                }
            }
            3 => {
                let mut s = st.borrow_mut();
                let n = s.spawned.len();
                for sp in s.spawned.drain(..) {
                    sp.native.delete();
                }
                gc_unused_native_swaps(g, &mut s);
                if s.placement.is_none() {
                    clear_overlay_scene(&s);
                }
                let msg = format!("Cleared {n} custom object(s).");
                s.status = msg.clone();
                s.version = s.version.wrapping_add(1);
                drop(s);
                refresh_page(st, menu);
                Some(msg)
            }
            4 => {
                reload_with_game(g, st);
                let msg = st.borrow().status.clone();
                refresh_page(st, menu);
                Some(msg)
            }
            5 => {
                menu.push(Page::new(PAGE_PED_SPAWN, "Ped Spawner", ped_spawn_rows(st)));
                None
            }
            6 => {
                menu.push(Page::new(PAGE_STOCK, "Stock Props", stock_rows(st)));
                None
            }
            _ => None,
        },
        PAGE_PED_SPAWN => {
            let n_chars = character::CHARACTERS.len();
            if row < n_chars {
                let (name, key, _) = character::CHARACTERS[row];
                let use_mandy = name == "Mandy";
                let msg = spawn_npc_ped(g, st, key, name, use_mandy);
                refresh_page(st, menu);
                Some(msg)
            } else if row == n_chars {
                let ch = st.borrow().character.clone();
                let shown = character::cast_list(g, &ch, "");
                {
                    let mut s = st.borrow_mut();
                    s.ped_cast_filter.clear();
                    s.ped_cast_shown = shown;
                }
                menu.push(Page::new(PAGE_PED_CAST, "More characters", ped_cast_rows(st)).with_search());
                None
            } else if row == n_chars + 1 {
                let msg = delete_spawned_peds(g, st);
                refresh_page(st, menu);
                Some(msg)
            } else {
                None
            }
        }
        PAGE_PED_CAST => {
            let idx = st.borrow().ped_cast_shown.get(row).copied()?;
            let (_, name, model_name, _) = CAST[idx];
            let ch = st.borrow().character.clone();
            let Some(key) = character::cast_key(g, &ch, idx) else {
                return Some(format!("{name}: the game has no {model_name} model."));
            };
            let msg = spawn_npc_ped(g, st, key, name, false);
            refresh_page(st, menu);
            Some(msg)
        }
        PAGE_STOCK => match row {
            0 => {
                let msg = spawn_nearest_stock_prop(g, st);
                refresh_page(st, menu);
                Some(msg)
            }
            1 => {
                let msg = delete_spawned_stock_props(st);
                refresh_page(st, menu);
                Some(msg)
            }
            _ => None,
        },
        PAGE_CUSTOM => {
            let name = {
                let mut s = st.borrow_mut();
                if row >= s.assets.len() {
                    return None;
                }
                s.selected_asset = Some(row);
                s.assets[row].name.clone()
            };
            menu.push(Page::new(PAGE_ASSET, name, asset_rows(st)));
            None
        }
        PAGE_ASSET => {
            let aidx = st.borrow().selected_asset?;
            let (front_dist, place_dist, bmin, bmax, asset_id, native_prep, has_overlay) = {
                let s = st.borrow();
                let a = s.assets.get(aidx)?;
                let ext_xy = (a.bounds_max.x - a.bounds_min.x)
                    .max(a.bounds_max.y - a.bounds_min.y)
                    .max(0.0);
                let half_xy = ext_xy * 0.5;
                (
                    (4.0 + half_xy).min(45.0),
                    (5.0 + half_xy).min(45.0),
                    a.bounds_min,
                    a.bounds_max,
                    a.id.clone(),
                    a.native_prep.clone(),
                    a.slot.is_some(),
                )
            };
            let me = g.player().ok()?;
            let ppos = me.position().ok()?;
            let heading_rad = me.heading().unwrap_or(0.0);
            let fwd = math::forward(heading_rad);
            let yaw_deg = wrap_deg(heading_rad * (180.0 / PI));
            match row {
                0 => Some(spawn_instance(
                    g,
                    st,
                    aidx,
                    spawn_clear_of_player(bmin, bmax, ppos + fwd * front_dist, ppos, fwd),
                    yaw_deg,
                    0.0,
                    0.0,
                    1.0,
                    true,
                    None,
                )),
                1 => Some(spawn_instance(
                    g,
                    st,
                    aidx,
                    spawn_clear_of_player(bmin, bmax, ppos, ppos, fwd),
                    yaw_deg,
                    0.0,
                    0.0,
                    1.0,
                    true,
                    None,
                )),
                2 => {
                    let preview_pos = ppos + fwd * place_dist;
                    let native = {
                        let mut s = st.borrow_mut();
                        cancel_placement_locked(g, &mut s);
                        if let Some(prep) = native_prep.as_ref() {
                            NativeState::new_parts(prep.parts.len())
                        } else if has_overlay {
                            NativeState::Overlay
                        } else {
                            return Some(String::from("Object model is not loaded."));
                        }
                    };
                    st.borrow_mut().placement = Some(Placement {
                        asset_idx: aidx,
                        asset_id,
                        distance: place_dist,
                        scale: 1.0,
                        yaw_deg,
                        pitch_deg: 0.0,
                        roll_deg: 0.0,
                        z_offset: 0.0,
                        snap_ground: true,
                        valid: true,
                        pos: preview_pos,
                        native,
                        dirty_transform: true,
                    });
                    menu.push(Page::new(PAGE_PLACE, "Placement Mode", place_rows(st)));
                    Some(String::from("Placement mode active — aim camera, adjust size/rotation, and choose Confirm."))
                }
                _ => None,
            }
        }
        PAGE_PLACE => match row {
            0 => {
                {
                    let s = st.borrow();
                    let pl = s.placement.as_ref()?;
                    if let Some((ready, total)) = pl.native.progress() {
                        return Some(format!("Object preparing ({ready}/{total}). Please wait."));
                    }
                    if matches!(pl.native, NativeState::Overlay) && s.assets.get(pl.asset_idx).is_some_and(|a| a.native_prep.is_some()) {
                        return Some(String::from("Native object could not load. Cancel placement and retry."));
                    }
                }
                let pl = st.borrow_mut().placement.take()?;
                let msg = spawn_instance(
                    g,
                    st,
                    pl.asset_idx,
                    pl.pos,
                    pl.yaw_deg,
                    pl.pitch_deg,
                    pl.roll_deg,
                    pl.scale,
                    false,
                    Some(pl.native),
                );
                let _ = menu.input(viper::menu::Input::Back);
                Some(msg)
            }
            1 => {
                {
                    let mut s = st.borrow_mut();
                    cancel_placement_locked(g, &mut s);
                }
                let _ = menu.input(viper::menu::Input::Back);
                Some(String::from("Placement cancelled."))
            }
            _ => None,
        },
        PAGE_SPAWNED => {
            let title = {
                let mut s = st.borrow_mut();
                let sp = s.spawned.get(row)?;
                let uid = sp.uid;
                let name = s.assets.get(sp.asset_idx).map_or("Object", |a| a.name.as_str());
                let title = format!("#{uid} {name}");
                s.selected_spawned = Some(uid);
                title
            };
            menu.push(Page::new(PAGE_EDIT, title, edit_rows(st)));
            None
        }
        PAGE_EDIT => {
            let uid = st.borrow().selected_spawned?;
            match row {
                7 => {
                    let mut s = st.borrow_mut();
                    let idx = s.spawned.iter().position(|x| x.uid == uid)?;
                    let aidx = s.spawned[idx].asset_idx;
                    let asset = s.assets.get(aidx)?.clone();
                    let pos = s.spawned[idx].pos;
                    let scale = s.spawned[idx].scale;
                    let rot = [s.spawned[idx].yaw_deg, s.spawned[idx].pitch_deg, s.spawned[idx].roll_deg];
                    let level = pos.z + lowest_offset(&asset, rot[0], rot[1], rot[2], scale);
                    if let Some((z, _)) = ground_for_asset(&asset, pos, Some(level), rot, scale) {
                        s.spawned[idx].pos.z = z;
                        s.spawned[idx].vel = Vec3::ZERO;
                        s.spawned[idx].dirty_transform = true;
                        s.version = s.version.wrapping_add(1);
                        drop(s);
                        refresh_page(st, menu);
                        Some(String::from("Snapped to ground."))
                    } else {
                        Some(String::from("No ground found beneath object."))
                    }
                }
                10 => {
                    let sp = st.borrow().spawned.iter().find(|x| x.uid == uid)?.clone();
                    let msg = spawn_instance(
                        g,
                        st,
                        sp.asset_idx,
                        sp.pos + Vec3::new(1.5, 0.0, 0.0),
                        sp.yaw_deg,
                        sp.pitch_deg,
                        sp.roll_deg,
                        sp.scale,
                        false,
                        None,
                    );
                    Some(msg)
                }
                11 => {
                    let mut s = st.borrow_mut();
                    if let Some(idx) = s.spawned.iter().position(|x| x.uid == uid) {
                        let sp = s.spawned.remove(idx);
                        sp.native.delete();
                    }
                    s.selected_spawned = None;
                    gc_unused_native_swaps(g, &mut s);
                    if s.spawned.iter().all(|x| !x.uses_overlay()) && s.placement.is_none() {
                        clear_overlay_scene(&s);
                    }
                    s.version = s.version.wrapping_add(1);
                    drop(s);
                    let _ = menu.input(viper::menu::Input::Back);
                    refresh_page(st, menu);
                    Some(format!("Deleted #{uid}."))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

pub fn on_adjusted(_g: &Game<'_>, st: &Shared, menu: &mut Menu, page: u32, row: usize, delta: i32) {
    let d = delta as f32;
    match page {
        PAGE_PLACE => {
            let mut s = st.borrow_mut();
            let place_max = s
                .placement
                .as_ref()
                .and_then(|pl| s.assets.get(pl.asset_idx))
                .map_or(40.0, |a| {
                    let ext_xy = (a.bounds_max.x - a.bounds_min.x)
                        .max(a.bounds_max.y - a.bounds_min.y)
                        .max(0.0);
                    (40.0 + ext_xy * 0.5).min(120.0)
                });
            if let Some(pl) = s.placement.as_mut() {
                match row {
                    2 => pl.distance = (pl.distance + d * 0.5).clamp(1.5, place_max),
                    3 => pl.scale = step_scale(pl.scale, delta),
                    4 => pl.yaw_deg = wrap_deg(pl.yaw_deg + d * 15.0),
                    5 => pl.pitch_deg = wrap_deg(pl.pitch_deg + d * 15.0),
                    6 => pl.roll_deg = wrap_deg(pl.roll_deg + d * 15.0),
                    7 => pl.z_offset = (pl.z_offset + d * 0.1).clamp(-10.0, 25.0),
                    _ => {}
                }
                pl.dirty_transform = true;
            }
            drop(s);
            refresh_page(st, menu);
        }
        PAGE_EDIT => {
            let uid = match st.borrow().selected_spawned {
                Some(u) => u,
                None => return,
            };
            {
                let mut s = st.borrow_mut();
                if let Some(idx) = s.spawned.iter().position(|x| x.uid == uid) {
                    match row {
                        0 => s.spawned[idx].pos.x += d * 0.25,
                        1 => s.spawned[idx].pos.y += d * 0.25,
                        2 => s.spawned[idx].pos.z += d * 0.25,
                        3 => s.spawned[idx].yaw_deg = wrap_deg(s.spawned[idx].yaw_deg + d * 15.0),
                        4 => s.spawned[idx].pitch_deg = wrap_deg(s.spawned[idx].pitch_deg + d * 15.0),
                        5 => s.spawned[idx].roll_deg = wrap_deg(s.spawned[idx].roll_deg + d * 15.0),
                        6 => s.spawned[idx].scale = step_scale(s.spawned[idx].scale, delta),
                        _ => {}
                    }
                    s.spawned[idx].dirty_transform = true;
                }
            }
            refresh_page(st, menu);
        }
        _ => {}
    }
}

pub fn on_toggled(_g: &Game<'_>, st: &Shared, menu: &mut Menu, page: u32, row: usize, on: bool) {
    match page {
        PAGE_PLACE if row == 8 => {
            if let Some(pl) = st.borrow_mut().placement.as_mut() {
                pl.snap_ground = on;
                pl.dirty_transform = true;
            }
            refresh_page(st, menu);
        }
        PAGE_EDIT => {
            let uid = match st.borrow().selected_spawned {
                Some(u) => u,
                None => return,
            };
            if let Some(sp) = st.borrow_mut().spawned.iter_mut().find(|x| x.uid == uid) {
                match row {
                    8 => {
                        sp.frozen = on;
                        if on {
                            sp.vel = Vec3::ZERO;
                        }
                    }
                    9 => sp.collision_on = on,
                    _ => {}
                }
            }
            refresh_page(st, menu);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn fixed_placement_keeps_its_coordinates_when_player_is_far_away() {
        let rows = parse_placements("FURRPLC1\npl_gary\tobj_eb84e469d0aa\t1\t-7049.3,-6648.2,5.79343\t0\t0\t0\t10\t0\t12");
        let rec = &rows[0];
        let pos = auto_placement_position(rec, Vec3::new(-6953.6,-6405.3,2.6),
            Vec3::new(-1.0,-1.0,0.0), Vec3::new(1.0,1.0,1.0), |_| panic!("fixed Z does not query terrain"))
            .expect("261 m away is eligible").0;
        assert_eq!((pos.x, pos.y, pos.z), (rec.pos.x, rec.pos.y, rec.pos.z));
    }

    #[test]
    fn ground_placement_uses_saved_height_hint_and_waits_for_ground() {
        let row = |z: &str| parse_placements(&format!("FURRPLC1\npl_test\tobj_abcdef\t1\t1000,2000,{z}\t0\t0\t0\t1\t1\t1")).remove(0);
        let player = Vec3::new(0.0,0.0,100.0);
        let (min, max) = (Vec3::ZERO, Vec3::new(1.0,1.0,1.0));
        // no height saved and none known: it waits
        assert!(auto_placement_position(&row("0"), player, min, max, |_| None).is_none());
        // the ground is loaded: that height, final
        let (pos, unsettled) = auto_placement_position(&row("10"), player, min, max, |hint| {
            assert_eq!((hint.x, hint.y, hint.z), (1000.0, 2000.0, 10.0));
            Some((12.0, true))
        }).unwrap();
        assert_eq!((pos.z, unsettled), (12.0, false));
        // not loaded: the launcher's height before the coarse height map, and it settles later
        assert_eq!(auto_placement_position(&row("10"), player, min, max, |_| Some((9.0, false))).map(|(p, u)| (p.z, u)), Some((10.0, true)));
        assert_eq!(auto_placement_position(&row("10"), player, min, max, |_| None).map(|(p, u)| (p.z, u)), Some((10.0, true)));
        assert_eq!(auto_placement_position(&row("0"), player, min, max, |_| Some((9.0, false))).map(|(p, u)| (p.z, u)), Some((9.0, true)));
    }

    #[test]
    fn snapped_objects_stand_on_the_runway() {
        // the airport: runway 2.553 over bare land 2.177 (what the height map gives) over the sea bed
        let probe = |from: f32| [2.553f32, -40.0].into_iter().find(|z| *z <= from);
        for level in [None, Some(0.18), Some(2.57), Some(4.0), Some(30.0), Some(-20.0)] {
            assert_eq!(loaded_ground(level, Some(2.177), probe), Some(2.553), "{level:?}");
        }
        assert_eq!(loaded_ground(Some(2.5), None, probe), Some(2.553));
        assert_eq!(loaded_ground(Some(2.5), Some(2.177), |_| None), None);
        // on a bridge deck at 12 over the road at 3
        let bridge = |from: f32| [12.0f32, 3.0].into_iter().find(|z| *z <= from);
        assert_eq!(loaded_ground(Some(12.0), Some(2.8), bridge), Some(12.0));
        assert_eq!(loaded_ground(Some(3.0), Some(2.8), bridge), Some(3.0));
    }

    #[test]
    fn startup_placement_cannot_spawn_through_the_player() {
        let rows = parse_placements("FURRPLC1\npl_test\tobj_abcdef\t1\t5,5,5\t0\t0\t0\t1\t0\t1");
        let rec = &rows[0];
        assert!(auto_placement_position(rec, rec.pos, Vec3::new(-1.0,-1.0,-1.0),
            Vec3::new(1.0,1.0,1.0), |_| None).is_none());
    }

    #[test]
    fn placements_parser() {
        let text = "\u{feff}FURRPLC1\npl_a\tobj_abcdef\t1\t-2262.2725,-884.9777,9.194228\t334.32352\t0\t0\t1\t0\t1\npl_a\tobj_abcdef\t0\t1,2,3\t720\t0\t0\t99\t1\t2\npl_b\tobj_abcdef\t1\tNaN,2,3\t0\t0\t0\t1\t0\t1";
        let rows = super::parse_placements(text);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].rev, 2);
        assert_eq!(rows[0].scale, 25.0);
        assert!(!rows[0].enabled);
    }

    use super::*;

    #[test]
    fn parse_manifest_handles_bom_and_rows() {
        let m = "\u{feff}FURROBJ1\nobj_abc123\tdeadbeef\tstatic\tgary spongebob\nbad_line\nobj_999999\t1234\tdynamic\tBarrel\n";
        let rows = parse_manifest(m);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].0, "obj_abc123");
        assert_eq!(rows[0].2, PhysicsMode::Static);
        assert_eq!(rows[0].3, "gary spongebob");
        assert_eq!(rows[1].2, PhysicsMode::Dynamic);
    }

    #[test]
    fn spawn_clear_of_player_moves_out_of_the_model() {
        let bmin = Vec3::new(-1.5, -0.8, 0.0);
        let bmax = Vec3::new(1.8, 0.8, 2.8);
        let fwd = Vec3::new(0.0, 1.0, 0.0);
        let at = spawn_clear_of_player(bmin, bmax, Vec3::ZERO, Vec3::ZERO, fwd);
        assert!(at.y > bmax.y + 0.6, "spawn inside the player must move forward: {at:?}");
        let keep = Vec3::new(0.0, 5.0, 0.0);
        assert_eq!(spawn_clear_of_player(bmin, bmax, keep, Vec3::ZERO, fwd), keep);
    }

    #[test]
    fn sanitize_tex_name_is_valid_txd_name() {
        let n = sanitize_tex_name("obj_eb84e469d0aa", 7);
        assert!(!n.is_empty() && n.len() <= 63);
        assert!(n.bytes().all(|b| b.is_ascii_graphic()));
        assert_eq!(n, "fv_obj_eb84e469d0aa_7");
    }

    #[test]
    fn step_scale_moves_smoothly_and_clamps() {
        assert!((step_scale(1.0, 1) - 1.10).abs() < 1e-4);
        assert!((step_scale(1.0, -1) - 0.90).abs() < 1e-4);
        assert!((step_scale(0.50, -1) - 0.45).abs() < 1e-4);
        assert!((step_scale(2.00, 1) - 2.25).abs() < 1e-4);
        assert!((step_scale(0.10, -5) - 0.10).abs() < 1e-4);
        assert!((step_scale(10.0, 5) - 10.0).abs() < 1e-4);
    }

    #[test]
    fn fallback_box_blocks_sphere_and_swept_trimesh_pushes_back_out() {
        let fcol = fallback_box_fcol(Vec3::new(-1.0, -1.0, 0.0), Vec3::new(1.0, 1.0, 2.0));
        let hit = sphere_vs_shape(Vec3::new(1.15, 0.0, 1.0), Vec3::new(1.30, 0.0, 1.0), 0.38, &fcol.shapes[0])
            .expect("fallback box must block approaching sphere");
        assert!(hit.0.x > 0.9 && hit.1 > 0.2);

        // Single vertical wall triangle on plane y = 0; player approaches from y > 0 and slightly crosses to y = -0.05.
        let wall = ColShape::Mesh {
            verts: vec![
                Vec3::new(-2.0, 0.0, 0.0),
                Vec3::new(2.0, 0.0, 0.0),
                Vec3::new(0.0, 0.0, 3.0),
            ],
            tris: vec![[0, 1, 2]],
        };
        let prev = Vec3::new(0.0, 0.30, 1.0);
        let crossed = Vec3::new(0.0, -0.05, 1.0);
        let (n, depth) = sphere_vs_shape(crossed, prev, 0.38, &wall).expect("crossed sphere must still hit wall");
        assert!(n.y > 0.95, "swept trimesh must push back toward approach side (+Y), got {n:?}");
        assert!(depth > 0.40, "depth must exceed radius + overshoot, got {depth}");
    }

    #[test]
    fn parse_fcol1_and_sphere_pushout() {
        let sh = ColShape::Box {
            center: Vec3::ZERO,
            half: Vec3::new(1.0, 1.0, 1.0),
            basis: [Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 1.0, 0.0), Vec3::UP],
        };
        let hit = sphere_vs_shape(Vec3::new(1.1, 0.0, 0.0), Vec3::new(1.2, 0.0, 0.0), 0.38, &sh)
            .expect("must intersect box");
        assert!(hit.0.x > 0.9 && hit.1 > 0.2);

        let Ok(appdata) = std::env::var("APPDATA") else { return };
        for id in ["obj_eb84e469d0aa", "obj_94f360a1d0d4", "obj_0316a51e5588"] {
            let path = std::path::PathBuf::from(&appdata)
                .join("com.furrvi.launcher")
                .join("studio")
                .join("objects")
                .join(id)
                .join("build")
                .join("collision.bin");
            let Ok(bytes) = std::fs::read(&path) else { continue };
            let fcol = parse_fcol1(&bytes).expect("FCOL1 collision must parse");
            assert!(!fcol.shapes.is_empty());
            if id == "obj_0316a51e5588" {
                assert!(fcol.shapes.iter().any(|shape| matches!(shape, ColShape::Mesh { tris, .. } if !tris.is_empty())));
            }
        }
    }
}
