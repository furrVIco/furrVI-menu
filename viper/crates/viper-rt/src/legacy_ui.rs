//! A mod's own Scaleform movie, shown through the game's UI: the movie is registered in the game's
//! movie store, given a view, and put on a UI scene the game advances and draws every frame by
//! itself. The mod only calls into the movie's ActionScript when something changes.
//!
//! The movie stays loaded for the rest of the session once created (it is hidden, not unloaded).
//! Everything here runs on VIper's home thread, inside the hook.

use alloc::boxed::Box;
use alloc::ffi::CString;
use alloc::vec::Vec;
use core::ffi::c_char;

use viper_layout::game::{self as g, movie_component as mc, movie_view as mv, scaleform_store as ss, ui_scene};

use crate::engine::rd;
use crate::link::game_addr;

/// The scene id VIper's movie uses ("VIPR").
const SCENE_ID: u32 = 0x5649_5052;

/// The size the game's own movie views are asked for (its UI resolution): the largest view among
/// the manager's scenes. (The first non-zero one could be a small HUD element's view, depending on
/// what was on screen when the menu was first opened; the menu then drew clipped at that view's
/// edge, 2026-11-29.)
///
/// # Safety
/// Call only on VIper's home thread inside the hook; `mgr` is the game's UI scene manager.
unsafe fn ui_extent(mgr: usize) -> Option<(f32, f32)> {
    let count = rd::<u32>(mgr + ui_scene::MGR_SCENE_COUNT).min(256) as usize;
    let array = rd::<usize>(mgr + ui_scene::MGR_SCENES);
    if array == 0 {
        return None;
    }
    (0..count)
        .filter_map(|i| {
            let scene = rd::<usize>(array + i * 8);
            let view = if scene == 0 { 0 } else { rd::<usize>(scene + ui_scene::VIEW) };
            if view == 0 {
                return None;
            }
            let (w, h) = (rd::<f32>(view + mv::EXTENT), rd::<f32>(view + mv::EXTENT + 4));
            // Finite and plausible, so a stray value can't make a huge or negative viewport.
            let ok = |v: f32| v.is_finite() && (1.0..=16384.0).contains(&v);
            (ok(w) && ok(h)).then_some((w, h))
        })
        .max_by(|a, b| (a.0 * a.1).total_cmp(&(b.0 * b.1)))
}

/// The view request for movie `hash` at `width` x `height`, filled as the game fills its own.
/// A view request. 16-byte aligned: the game's view constructor reads it with aligned vector loads
/// (`vmovaps`), which fault on an unaligned address.
#[repr(C, align(16))]
struct ViewParams([u8; mv::PARAMS_SIZE]);

/// Nudge the menu movie down so the banner isn't clipped under the host FPS overlay /
/// letterbox (trainer menu was losing its top edge on Series S / Victory).
pub const MENU_TOP_PAD: f32 = 48.0;

fn view_params(hash: u32, width: f32, height: f32, top_pad: f32) -> ViewParams {
    let mut params = ViewParams([0u8; mv::PARAMS_SIZE]);
    let mut put = |at: usize, v: [u8; 4]| params.0[at..at + 4].copy_from_slice(&v);
    put(mv::PARAMS_POS + 4, top_pad.to_le_bytes());
    put(mv::PARAMS_EXTENT, width.to_le_bytes());
    put(mv::PARAMS_EXTENT + 4, height.to_le_bytes());
    put(mv::PARAMS_SCALED_EXTENT, width.to_le_bytes());
    put(mv::PARAMS_SCALED_EXTENT + 4, height.to_le_bytes());
    put(mv::PARAMS_HASH, hash.to_le_bytes());
    put(mv::PARAMS_FLAGS_AT, (mv::PARAMS_FLAGS | mv::PARAMS_FLAG_SIZED).to_le_bytes());
    put(44, 1u32.to_le_bytes());
    put(48, 1u32.to_le_bytes());
    params
}

/// A movie on screen.
pub struct Movie {
    /// The movie bytes, kept alive for the game (it reads them in place).
    _bytes: &'static [u8],
    /// The 12-byte movie reference the view points at; must outlive the view.
    _reference: Box<[u32; 3]>,
    view: usize,
    /// The game's UI scene manager (its lock serializes our ActionScript calls with the game's).
    mgr: usize,
    /// The movie component that puts the view on screen, once registered (see [`Movie::show`]).
    component: usize,
}

// The movie is only touched on the home thread; the runtime keeps it in its own state.
unsafe impl Send for Movie {}

/// An ActionScript argument.
pub enum Arg<'a> {
    Null,
    Str(&'a str),
    Int(i32),
    Bool(bool),
}

#[repr(C)]
struct Value {
    managed: [u64; 2],
    object: usize,
    kind: u32,
    _pad: u32,
    data: u64,
    _pad2: u64,
}
const _: () = assert!(core::mem::size_of::<Value>() == mv::VALUE_SIZE);

macro_rules! call {
    ($site:expr, fn($($a:ty),*) $(-> $r:ty)?) => {
        core::mem::transmute::<usize, extern "C" fn($($a),*) $(-> $r)?>(game_addr($site.rva))
    };
}

impl Movie {
    /// Loads `bytes` (an uncompressed AS3 SWF or GFX) as movie `name` and puts it on screen, in
    /// scene `slot` (one per mod linked into the game, so each mod's menu has its own; the movie
    /// name must differ between slots too).
    ///
    /// # Safety
    /// Call only on VIper's home thread inside the hook, once the game's UI is up.
    pub unsafe fn create(bytes: &'static [u8], name: &str, slot: u16) -> Result<Movie, &'static str> {
        Self::create_padded(bytes, name, slot, MENU_TOP_PAD)
    }

    /// [`Movie::create`] with the view's top edge `top_pad` UI pixels down (0: the whole screen, for a
    /// full-screen overlay; the menu uses [`MENU_TOP_PAD`]).
    ///
    /// # Safety
    /// As [`Movie::create`].
    pub unsafe fn create_padded(bytes: &'static [u8], name: &str, slot: u16, top_pad: f32) -> Result<Movie, &'static str> {
        let scene_id = SCENE_ID.wrapping_add(slot as u32);
        let store = game_addr(g::SCALEFORM_STORE);
        if rd::<usize>(store) != game_addr(g::SCALEFORM_STORE_VTABLE) {
            return Err("the movie store isn't where this build keeps it");
        }
        let mgr = rd::<usize>(game_addr(g::UI_SCENE_MGR));
        if mgr == 0 {
            return Err("the game's UI isn't up yet");
        }
        let find = call!(g::UI_SCENE_FIND, fn(usize, u32) -> usize);
        if find(mgr, scene_id) != mgr + ui_scene::MGR_NONE {
            return Err("the menu scene already exists");
        }

        // 1. Load.
        let loader = rd::<usize>(store + ss::LOADER);
        if loader == 0 {
            return Err("the game's movie loader isn't up yet");
        }
        let cname = CString::new(name).map_err(|_| "bad movie name")?;
        let mut url = [0u8; 256];
        call!(g::MEMORY_URL, fn(*mut u8, u32, *const u8, i32, u8, *const c_char) -> usize)(
            url.as_mut_ptr(),
            url.len() as u32,
            bytes.as_ptr(),
            bytes.len() as i32,
            0,
            cname.as_ptr(),
        );
        let def = call!(g::GFX_CREATE_MOVIE, fn(usize, u32, *const u8) -> usize)(
            rd::<usize>(loader + ss::LOADER_IMPL),
            rd::<u32>(loader + ss::LOADER_FLAGS),
            url.as_ptr(),
        );
        if def == 0 {
            return Err("the game couldn't load the movie");
        }

        // 2. Register it in the store under its name.
        let hash = call!(g::HASH32_NS, fn(u32, *const c_char) -> u32)(1, cname.as_ptr());
        let mut slot = 0u32;
        call!(g::SCALEFORM_STORE_ADD_SLOT, fn(usize, *mut u32, u32, u64) -> usize)(store, &mut slot, hash, 0);
        let entry = call!(g::SCALEFORM_STORE_ENTRY, fn(usize, u32) -> usize)(store, slot);
        if entry == 0 {
            return Err("the movie store had no free slot");
        }
        *((entry + ss::ENTRY_MOVIE_DEF) as *mut usize) = def;

        // 3. A reference that reads as loaded, and a view of it, as big as the game's own views
        //    (a view asked for at size 0 is advanced every frame but covers no pixels).
        let (width, height) = ui_extent(mgr).ok_or("the game has no movie view to take the UI size from yet")?;
        let request = ss::REQUEST_LOADED | (rd::<u32>(store + ss::MODULE_BASE) + (slot & ss::SLOT_INDEX_MASK));
        let reference = Box::new([hash, request, mv::PARAMS_FLAGS]);
        let params = view_params(hash, width, height, top_pad);
        let alloc = call!(g::GAME_ALLOC, fn(usize) -> usize);
        let view = alloc(mv::SIZE);
        if view == 0 {
            return Err("out of memory");
        }
        let pair: [usize; 2] = [&*reference as *const [u32; 3] as usize, 0];
        call!(g::SF_MOVIE_VIEW_CTOR, fn(usize, *const [usize; 2], *const ViewParams) -> usize)(view, &pair, &params);

        // 4. A scene the game draws every frame, showing the view.
        let scene = alloc(ui_scene::SIZE);
        if scene == 0 {
            return Err("out of memory");
        }
        let id = scene_id;
        call!(g::UI_SCENE_CTOR, fn(usize, usize, *const u32, u8))(
            scene,
            rd::<usize>(mgr + ui_scene::MGR_CTX),
            &id,
            ui_scene::KIND_LAYERED,
        );
        *((scene + ui_scene::LAYER) as *mut u32) = ui_scene::LAYER_OVERLAY;
        // The view goes on the scene before the scene is added: on a scene nobody holds yet this
        // only stores it, so the scene's own lock and the view's stay in step.
        call!(g::UI_SCENE_SET_VIEW, fn(usize, usize))(scene, view);
        if !call!(g::UI_SCENE_ADD, fn(usize, usize) -> bool)(mgr, scene) {
            return Err("the game refused the scene");
        }
        Ok(Movie {
            _bytes: bytes,
            _reference: reference,
            view,
            mgr,
            component: 0,
        })
    }

    /// Puts the movie on screen: the scene only advances and captures the view; the game draws the
    /// movie components in its draw list, so this adds one for our view, on top of the game's
    /// menus. Needs [`Movie::ready`] (until then the view has no movie to draw). Idempotent.
    pub fn show(&mut self) -> Result<(), &'static str> {
        if self.component != 0 {
            return Ok(());
        }
        if !self.ready() {
            return Err("the movie isn't ready yet");
        }
        // SAFETY: on the home thread inside the hook; the component is ours, built and filled as
        // the game fills its own before registering it.
        unsafe {
            let comp = call!(g::GAME_ALLOC, fn(usize) -> usize)(mc::SIZE);
            if comp == 0 {
                return Err("out of memory");
            }
            call!(g::MOVIE_COMPONENT_CTOR, fn(usize) -> usize)(comp);
            *((comp + mc::VIEW) as *mut usize) = self.view;
            *((comp + mc::CTRL) as *mut usize) = 0;
            *((comp + mc::MODE) as *mut u32) = mc::MODE_VALUE;
            core::ptr::write_bytes((comp + mc::FLAGS) as *mut u8, 0, 3);
            *((comp + mc::ORDER) as *mut i32) = mc::ORDER_ON_TOP;
            call!(g::MOVIE_DRAW_REGISTER, fn(usize, u8))(comp, 0);
            self.component = comp;
        }
        Ok(())
    }

    /// Whether the movie is in the game's draw list.
    pub fn on_screen(&self) -> bool {
        self.component != 0
    }

    /// Whether the movie has run its first frame (ActionScript can be called).
    pub fn ready(&self) -> bool {
        unsafe { rd::<u32>(self.view + mv::STATE) == mv::STATE_READY }
    }

    /// Calls the ActionScript function at `path` (e.g. `"root.show"`). `None` if the movie isn't
    /// ready yet; otherwise whether the call ran.
    pub fn invoke(&self, path: &str, args: &[Arg<'_>]) -> Option<bool> {
        if !self.ready() {
            return None;
        }
        let path = CString::new(path).ok()?;
        // Strings must stay alive for the call (the game copies them).
        let strings: Vec<Option<CString>> = args
            .iter()
            .map(|a| match a {
                Arg::Str(s) => Some(CString::new(s.replace('\0', "")).unwrap_or_default()),
                _ => None,
            })
            .collect();
        let values: Vec<Value> = args
            .iter()
            .zip(&strings)
            .map(|(a, s)| {
                let (kind, data) = match a {
                    Arg::Null => (mv::VALUE_NULL, 0),
                    Arg::Str(_) => (mv::VALUE_STRING, s.as_ref().map_or(0, |s| s.as_ptr() as u64)),
                    Arg::Int(i) => (mv::VALUE_INT, *i as u32 as u64),
                    Arg::Bool(b) => (mv::VALUE_BOOL, *b as u64),
                };
                Value { managed: [u64::MAX; 2], object: 0, kind, _pad: 0, data, _pad2: 0 }
            })
            .collect();
        unsafe {
            let movie = rd::<usize>(self.view + mv::MOVIE);
            if movie == 0 {
                return None;
            }
            let root = rd::<usize>(movie + mv::ROOT);
            if root == 0 {
                return None;
            }
            let invoke: extern "C" fn(usize, *const c_char, *mut Value, *const Value, u32) -> bool =
                core::mem::transmute(rd::<usize>(rd::<usize>(root) + mv::VT_INVOKE));
            Some(self.locked(|| invoke(root, path.as_ptr(), core::ptr::null_mut(), values.as_ptr(), values.len() as u32)))
        }
    }

    /// Runs `f` holding the UI scene manager's lock, which the game holds while it queues its
    /// scenes. (The scene's own "lock" is a single compare-and-swap that doesn't exclude anyone, and
    /// taking it from here unbalanced the view's lock counts.)
    fn locked<R>(&self, f: impl FnOnce() -> R) -> R {
        unsafe {
            let lock = self.mgr + ui_scene::MGR_LOCK;
            call!(g::LOCK_ENTER, fn(usize))(lock);
            let r = f();
            call!(g::LOCK_LEAVE, fn(usize))(lock);
            r
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f32_at(p: &[u8], at: usize) -> f32 {
        f32::from_le_bytes(p[at..at + 4].try_into().unwrap())
    }
    fn u32_at(p: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(p[at..at + 4].try_into().unwrap())
    }

    #[test]
    fn view_params_ask_for_the_game_ui_size() {
        let v = view_params(0xdead_beef, 3840.0, 2160.0, MENU_TOP_PAD);
        assert_eq!(&v as *const ViewParams as usize % 16, 0, "aligned for the game's vector loads");
        let p: &[u8] = &v.0;
        assert_eq!((f32_at(p, mv::PARAMS_EXTENT), f32_at(p, mv::PARAMS_EXTENT + 4)), (3840.0, 2160.0));
        assert_eq!(
            (f32_at(p, mv::PARAMS_SCALED_EXTENT), f32_at(p, mv::PARAMS_SCALED_EXTENT + 4)),
            (3840.0, 2160.0)
        );
        assert_eq!(u32_at(p, mv::PARAMS_HASH), 0xdead_beef);
        assert_eq!(u32_at(p, mv::PARAMS_FLAGS_AT), mv::PARAMS_FLAGS | mv::PARAMS_FLAG_SIZED);
        assert_eq!((u32_at(p, 40), u32_at(p, 44), u32_at(p, 48)), (0, 1, 1));
        assert!(p[mv::PARAMS_POS..mv::PARAMS_EXTENT].iter().all(|&b| b == 0), "drawn at the origin");
    }
}
