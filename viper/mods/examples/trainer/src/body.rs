//! Custom Body Workshop: the compiled character pack from the launcher's Studio, worn in the game.
//!
//! The launcher's Studio writes `%APPDATA%\com.furrvi.launcher\studio\body\active.txt`: the folder
//! of the body project to wear (empty or missing: nothing). The folder holds the compiler's
//! runtime descriptor `build\runtime.txt` (`character=`, `glb=`, optional `tex=`), the compiled
//! mesh `build\character.glb` and the single-albedo `build\character.tex` atlas sidecar the
//! launcher's build produced. Nothing here is tied to one model: names, joints, materials and
//! atlas rectangles all come from those files.
//!
//! Only the character named by the pack is replaced (lucia or jason); the other stays the game's
//! own. A cutscene, a switch to the other character, a pack change or the toggle (F10) restores
//! the original ped, and the pack is applied again when the condition clears.
//!
//! The native carrier draws one diffuse texture per host shader, so the atlas sidecar carries
//! the UV transform of every material; those transforms are applied here to the pack's vertex
//! UVs before installing. Without a sidecar (atlas build failed) the mesh installs untextured.

use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::sync::atomic::{AtomicBool, Ordering};

use viper::__private::rt::sys;
use viper::glb::GlbAsset;
use viper::native_mesh::NativePedMeshSwap;
use viper::{Flow, Game, Model};

const ACTIVE: &str = "\\com.furrvi.launcher\\studio\\body\\active.txt";
const MAX_ACTIVE: usize = 4096;
const MAX_RUNTIME: usize = 4096;
const MAX_GLB: usize = 512 << 20;
const MAX_TEX: usize = 20 + 4096 * 24 + 4096 * 4096 * 4;

const LUCIA: u64 = 0x6B13_B6B4_3F95_9856;
const JASON: u64 = 0xFBF1_DAE4_1545_B75D;

/// How often the consumer ticks: the texture bind polls per tick, so keep this short.
const TICK_MS: u64 = 100;
/// How often `active.txt` / the runtime descriptor are re-read (ticks): ~3 s.
const POLL_TICKS: u64 = 30;
/// Wait before retrying an install the native swap refused (ticks): 5 s.
const RETRY_TICKS: u64 = 50;
/// Grace period after an install before a liveness reading is trusted (ticks): 1 s.
const LIVE_GRACE_TICKS: u64 = 10;
/// Consecutive dead liveness readings before the swap is restored (ticks): 0.5 s.
const LIVE_DEAD_TICKS: u32 = 5;

static ENABLED: AtomicBool = AtomicBool::new(true);

/// F10: stop applying the pack (the original character is restored), or start again.
pub fn toggle(g: &Game<'_>) -> viper::Result<()> {
    let on = !ENABLED.load(Ordering::Relaxed);
    ENABLED.store(on, Ordering::Relaxed);
    crate::say(g, if on { "Custom Body: on" } else { "Custom Body: off (restoring the character)" });
    Ok(())
}

/// Starts the body timer (called from `on_start`).
pub fn start(g: &Game<'_>) {
    ENABLED.store(true, Ordering::Relaxed);
    let st = Rc::new(RefCell::new(State::default()));
    let _ = g.every(TICK_MS, move |g| tick(g, &st));
}

#[derive(Default)]
struct State {
    ticks: u64,
    seq: u32,
    retry_at: u64,
    /// The pointer file content plus the runtime descriptor last acted on.
    key: Option<String>,
    pack: Option<Pack>,
    applied: Option<Applied>,
    last_error: Option<String>,
}

struct Pack {
    key: String,
    character: String,
    model: u64,
    asset: GlbAsset,
    sidecar: Option<Vec<u8>>,
    dims: (u32, u32),
    rgba_off: usize,
}

struct Applied {
    swap: NativePedMeshSwap,
    /// Ticks since the install and consecutive dead liveness readings (debounce).
    ticks: u64,
    dead_ticks: u32,
}

fn tick(g: &Game<'_>, cell: &Rc<RefCell<State>>) -> viper::Result<Flow> {
    let mut guard = cell.borrow_mut();
    let st = &mut *guard;
    st.ticks = st.ticks.wrapping_add(1);
    if st.ticks == 1 || st.ticks % POLL_TICKS == 0 {
        poll_pack(st);
    }

    let enabled = ENABLED.load(Ordering::Relaxed);
    let cutscene = g.cutscene_active();
    let player = g.player().ok();

    // Restore when the swap no longer belongs on the ped.
    let mut reason: Option<&'static str> = None;
    if let Some(a) = st.applied.as_mut() {
        reason = if !enabled {
            Some("toggle off")
        } else if cutscene {
            Some("cutscene")
        } else if st.pack.is_none() {
            Some("no active pack")
        } else {
            let pack = st.pack.as_ref().unwrap();
            match player.as_ref() {
                None => Some("player ped unavailable"),
                Some(me) if !me.model().is_ok_and(|m| m == Model::from_hash(pack.model)) => {
                    Some("player is not the pack's character")
                }
                Some(_) => None,
            }
        };
        // A just-installed swap gets a grace period, and a dead reading must repeat: one flaky
        // tick must never start an install/restore loop (that crashed the game once). The
        // reconcile also re-applies the component patches when the ped rebuilds its table.
        if reason.is_none() {
            let live = match player.as_ref() {
                Some(me) => a.swap.reconcile(me),
                None => false,
            };
            if live {
                a.dead_ticks = 0;
                // Periodic state dump while the swap is live (2 s) to diagnose rendering.
                if a.ticks % 20 == 0 {
                    a.swap.diagnose();
                }
            } else if a.ticks >= LIVE_GRACE_TICKS {
                a.dead_ticks = a.dead_ticks.saturating_add(1);
                if a.dead_ticks >= LIVE_DEAD_TICKS {
                    reason = Some("host mesh streamed out");
                }
            }
        }
        a.ticks = a.ticks.wrapping_add(1);
    }
    if let Some(reason) = reason {
        if let Some(mut a) = st.applied.take() {
            a.swap.restore(g);
        }
        viper::log!("body_swap: restored the original character ({reason})");
    }

    // Not applied yet: every 5 s say what the player currently is, so a pack that never applies
    // (another character, a cutscene, the toggle) is visible in viper.log.
    if st.applied.is_none() && st.ticks % 50 == 0 {
        if let Some(pack) = st.pack.as_ref() {
            let player_model = match player.as_ref().map(|me| me.model()) {
                Some(Ok(m)) => format!("{:#018x}", m.hash()),
                Some(Err(_)) => String::from("unreadable"),
                None => String::from("none"),
            };
            viper::log!(
                "body_swap: waiting for {:#018x}: player model {player_model}, cutscene={cutscene}, enabled={enabled}",
                pack.model
            );
        }
    }

    // Apply when the pack's character is the player and nothing is installed.
    if st.applied.is_none() && enabled && !cutscene && st.ticks >= st.retry_at {
        let want = match (st.pack.as_ref(), player.as_ref()) {
            (Some(pack), Some(me)) => me.model().is_ok_and(|m| m == Model::from_hash(pack.model)),
            _ => false,
        };
        if want {
            let pack = st.pack.as_ref().unwrap();
            st.seq = st.seq.wrapping_add(1);
            let tex_name = format!("fvb_{:x}_{}", sys::now_ms() & 0xFFFF_FFFF, st.seq);
            let baked = pack.sidecar.as_ref().map(|sc| {
                let n = pack.dims.0 as usize * pack.dims.1 as usize * 4;
                (pack.dims.0, pack.dims.1, &sc[pack.rgba_off..pack.rgba_off + n])
            });
            let has_atlas = baked.is_some();
            let me = player.as_ref().unwrap();
            // Single-host path: one carrier with the pack's own full bone palette (so every
            // influence is exact) and newly allocated SGA buffers when the pack exceeds the
            // stock component's buffer sizes.
            match NativePedMeshSwap::install(g, me, &pack.asset, &tex_name, 1.0, 0.0, baked) {
                Some(mut swap) => {
                    let _ = me.reset_alpha();
                    viper::scene3d::clear();
                    swap.tick_texture(g);
                    viper::log!(
                        "body_swap: installed {} from {} ({} hosts, {} host shader groups, {} verts, {} tris, {})",
                        pack.character,
                        pack.key.lines().next().unwrap_or("?"),
                        swap.hosts.len(),
                        swap.host_sgs.len(),
                        pack.asset.positions.len(),
                        pack.asset.indices.len() / 3,
                        if has_atlas { "albedo atlas sidecar" } else { "no atlas: untextured" }
                    );
                    st.applied = Some(Applied { swap, ticks: 0, dead_ticks: 0 });
                }
                None => {
                    st.retry_at = st.ticks + RETRY_TICKS;
                    viper::log!(
                        "body_swap: the native mesh swap refused the pack; retrying in {} s — see the native_mesh lines above",
                        RETRY_TICKS * TICK_MS / 1000
                    );
                }
            }
        }
    }

    if let Some(a) = st.applied.as_mut() {
        a.swap.tick_texture(g);
    }
    Ok(Flow::Continue)
}

/// Reads the active project folder the launcher wrote, if any.
fn read_active() -> Option<String> {
    let d = sys::env_var("APPDATA")?;
    let bytes = sys::read_file(&sys::WidePath::join(&[&d], ACTIVE), MAX_ACTIVE)?;
    let text = core::str::from_utf8(&bytes).ok()?;
    let first = text.lines().next()?.trim();
    (!first.is_empty()).then(|| String::from(first))
}

/// Re-reads the active pointer (and its runtime descriptor) every few seconds; reloads the pack
/// when either changed, and retries a failed load.
fn poll_pack(st: &mut State) {
    let pointer = read_active();
    let key = pointer.as_deref().map(|p| {
        let folder: Vec<u16> = p.encode_utf16().collect();
        let rt = sys::read_file(
            &sys::WidePath::join(&[&folder[..]], "\\build\\runtime.txt"),
            MAX_RUNTIME,
        );
        match rt {
            Some(b) => format!("{p}\n{}", core::str::from_utf8(&b).unwrap_or("")),
            None => format!("{p}\n<no runtime.txt>"),
        }
    });
    if key == st.key {
        if st.pack.is_some() || st.last_error.is_none() || pointer.is_none() {
            return;
        }
    } else {
        st.key = key;
        st.pack = None;
        st.last_error = None;
    }
    let Some(ptr) = pointer else { return };
    match load_pack(&ptr) {
        Ok(pack) => {
            st.pack = Some(pack);
            st.last_error = None;
        }
        Err(e) => {
            if st.last_error.as_deref() != Some(e.as_str()) {
                viper::log!("body_swap: pack not loaded: {e}");
                st.last_error = Some(e);
            }
        }
    }
}

fn load_pack(pointer: &str) -> core::result::Result<Pack, String> {
    let folder: Vec<u16> = pointer.encode_utf16().collect();
    let join = |rel: &str| sys::WidePath::join(&[&folder[..]], &format!("\\{rel}"));
    let rt = sys::read_file(&join("build\\runtime.txt"), MAX_RUNTIME)
        .ok_or_else(|| format!("cannot read {pointer}\\build\\runtime.txt (build the pack first)"))?;
    let text = core::str::from_utf8(&rt).map_err(|_| String::from("runtime.txt is not UTF-8"))?;
    let (mut character, mut glb_rel, mut tex_rel) = (String::new(), String::new(), None);
    // Optional `key=0|1` diagnostic toggles. The poll key includes runtime.txt's text, so editing
    // one of these reinstalls the swap without relaunching the game.
    let (mut in_place, mut own_palette, mut host_layout, mut rigid, mut swiz) =
        (true, true, true, false, false);
    for line in text.lines() {
        let Some((k, v)) = line.trim().split_once('=') else { continue };
        let v = v.trim();
        match k.trim() {
            "character" => character = String::from(v),
            "glb" if !v.is_empty() => glb_rel = String::from(v),
            "tex" if !v.is_empty() => tex_rel = Some(String::from(v)),
            "in_place" => in_place = v != "0",
            "own_palette" => own_palette = v != "0",
            "host_layout" => host_layout = v != "0",
            "rigid" => rigid = v != "0",
            "swiz" => swiz = v != "0",
            _ => {}
        }
    }
    {
        use core::sync::atomic::Ordering::Relaxed;
        viper::native_mesh::NATIVE_IN_PLACE.store(in_place, Relaxed);
        viper::native_mesh::NATIVE_OWN_PALETTE.store(own_palette, Relaxed);
        viper::native_mesh::NATIVE_HOST_LAYOUT.store(host_layout, Relaxed);
        viper::native_mesh::NATIVE_RIGID.store(rigid, Relaxed);
        viper::native_mesh::NATIVE_SWIZ.store(swiz, Relaxed);
        viper::log!(
            "body_swap: toggles in_place={in_place} own_palette={own_palette} host_layout={host_layout} rigid={rigid} swiz={swiz}"
        );
    }
    let model = match character.as_str() {
        "lucia" => LUCIA,
        "jason" => JASON,
        other => return Err(format!("runtime.txt names character '{other}' (expected lucia or jason)")),
    };
    if glb_rel.is_empty() {
        return Err(String::from("runtime.txt has no glb line"));
    }
    let glb = sys::read_file(&join(&glb_rel), MAX_GLB)
        .ok_or_else(|| format!("cannot read {pointer}\\{glb_rel}"))?;
    let mut asset = GlbAsset::from_bytes(&glb)
        .map_err(|e| format!("{glb_rel} is not a usable GLB: {e}"))?;

    let mut sidecar = None;
    let mut dims = (0u32, 0u32);
    let mut rgba_off = 0usize;
    let mut uv_rects = 0usize;
    let mut remapped = 0usize;
    if let Some(rel) = tex_rel.as_deref() {
        let bytes = sys::read_file(&join(rel), MAX_TEX)
            .ok_or_else(|| format!("cannot read atlas sidecar {rel} (rebuild the pack)"))?;
        let sc = parse_sidecar(&bytes)?;
        remapped = remap_uvs(&mut asset, &sc.entries);
        dims = (sc.width, sc.height);
        rgba_off = sc.rgba_off;
        uv_rects = sc.entries.len();
        sidecar = Some(bytes);
    }
    viper::log!(
        "body_swap: loaded pack {pointer}: character={character}, {} verts, {} tris, {} joints, {} materials, {} GLB bytes, atlas {}",
        asset.positions.len(),
        asset.indices.len() / 3,
        asset.joint_names.len(),
        asset.materials.len(),
        glb.len(),
        if sidecar.is_some() {
            format!("{}x{} ({uv_rects} UV rects, {remapped} verts remapped)", dims.0, dims.1)
        } else {
            String::from("none (untextured)")
        }
    );
    Ok(Pack { key: format!("{pointer}\n{text}"), character, model, asset, sidecar, dims, rgba_off })
}

/// Adds the vertex UVs to the atlas: a vertex belongs to its triangles' material; its UV is
/// clamped to 0..1 (an atlas rectangle cannot tile) and mapped into that material's rectangle.
fn remap_uvs(asset: &mut GlbAsset, uv: &[UvEntry]) -> usize {
    let mut vmat = vec![u16::MAX; asset.positions.len()];
    for (t, &m) in asset.triangle_materials.iter().enumerate() {
        if m == u16::MAX {
            continue;
        }
        for k in 0..3 {
            if let Some(&vi) = asset.indices.get(t * 3 + k) {
                if let Some(slot) = vmat.get_mut(vi as usize) {
                    if *slot == u16::MAX {
                        *slot = m;
                    }
                }
            }
        }
    }
    let mut lut: Vec<Option<usize>> = vec![None; asset.materials.len()];
    for (i, e) in uv.iter().enumerate() {
        if let Some(slot) = lut.get_mut(e.material as usize) {
            if slot.is_none() {
                *slot = Some(i);
            }
        }
    }
    let mut n = 0usize;
    for (vi, &m) in vmat.iter().enumerate() {
        if m == u16::MAX {
            continue;
        }
        let Some(e) = lut.get(m as usize).copied().flatten().map(|i| &uv[i]) else { continue };
        if !(e.scale[0].is_finite()
            && e.scale[1].is_finite()
            && e.offset[0].is_finite()
            && e.offset[1].is_finite())
        {
            continue;
        }
        let Some(t) = asset.uvs.get_mut(vi) else { continue };
        let u = t[0].clamp(0.0, 1.0);
        let v = t[1].clamp(0.0, 1.0);
        t[0] = u * e.scale[0] + e.offset[0];
        t[1] = v * e.scale[1] + e.offset[1];
        n += 1;
    }
    n
}

struct UvEntry {
    material: u32,
    scale: [f32; 2],
    offset: [f32; 2],
}

struct Sidecar {
    width: u32,
    height: u32,
    rgba_off: usize,
    entries: Vec<UvEntry>,
}

/// Parses the compiler's atlas sidecar (written by `tools/asset-port/body/atlas.py`):
/// `"FTEX" | u16 version=2 | u16 reserved | u32 width | u32 height | u32 uv_count`,
/// then `uv_count` x `{u32 material, u32 image, f32 scale u, v, f32 offset u, v}`,
/// then RGBA8 rows top-down (`width * height * 4` bytes).
fn parse_sidecar(d: &[u8]) -> core::result::Result<Sidecar, String> {
    if d.len() < 20 || &d[0..4] != b"FTEX" {
        return Err(String::from("atlas sidecar is not FTEX v2 (rebuild the pack)"));
    }
    let u16_at = |o: usize| u16::from_le_bytes([d[o], d[o + 1]]);
    let u32_at = |o: usize| u32::from_le_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]]);
    let f32_at = |o: usize| f32::from_le_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]]);
    let version = u16_at(4);
    if version != 2 {
        return Err(format!("atlas sidecar version {version} is not supported (expected 2)"));
    }
    let width = u32_at(8);
    let height = u32_at(12);
    let count = u32_at(16) as usize;
    if width == 0 || height == 0 || width > 4096 || height > 4096 {
        return Err(format!("atlas sidecar has unusable dimensions {width}x{height}"));
    }
    if count > 4096 {
        return Err(format!("atlas sidecar lists {count} UV rects"));
    }
    let off = 20 + count * 24;
    let pixels = width as usize * height as usize * 4;
    if d.len() != off + pixels {
        return Err(format!(
            "atlas sidecar is {} bytes; expected header {off} + {pixels} RGBA bytes",
            d.len()
        ));
    }
    let mut entries = Vec::with_capacity(count);
    for i in 0..count {
        let o = 20 + i * 24;
        entries.push(UvEntry {
            material: u32_at(o),
            scale: [f32_at(o + 8), f32_at(o + 12)],
            offset: [f32_at(o + 16), f32_at(o + 20)],
        });
    }
    Ok(Sidecar { width, height, rgba_off: off, entries })
}
