//! Scaleform movies shown through the game's UI: a mod's own movie (its bytes registered in the
//! game's movie store) or one of the game's movies (requested by name), given a view and put on a UI
//! scene the game advances and draws every frame by itself. The mod only calls into the movie's
//! ActionScript when something changes: functions with arguments and a return value, variables.
//!
//! Everything here runs on VIper's home thread, inside the hook.

use alloc::boxed::Box;
use alloc::ffi::CString;
use alloc::vec::Vec;
use core::ffi::c_char;

use viper_layout::game::{self as g, movie_component as mc, movie_view as mv, scaleform_store as ss, ui_scene};

use crate::engine::rd;
use crate::link::game_addr;

macro_rules! call {
    ($site:expr, fn($($a:ty),*) $(-> $r:ty)?) => {
        core::mem::transmute::<usize, extern "C" fn($($a),*) $(-> $r)?>(game_addr($site.rva))
    };
}

/// The scene id VIper's movie uses ("VIPR").
const SCENE_ID: u32 = 0x5649_5052;

/// The size the game's own movie views are asked for (its UI resolution): the largest view among
/// the manager's scenes (the first non-zero one could be a small HUD element's, which clipped the
/// menu at its edge; 2026-11-29, see legacy_ui.rs).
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

fn view_params(hash: u32, width: f32, height: f32) -> ViewParams {
    let mut params = ViewParams([0u8; mv::PARAMS_SIZE]);
    let mut put = |at: usize, v: [u8; 4]| params.0[at..at + 4].copy_from_slice(&v);
    // Nudge the movie down so the banner isn't clipped under the host FPS overlay /
    // letterbox (trainer menu was losing its top edge on Series S / Victory).
    const MENU_TOP_PAD: f32 = 48.0;
    put(mv::PARAMS_POS + 4, MENU_TOP_PAD.to_le_bytes());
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
    /// The movie bytes, kept alive for the game (it reads them in place); empty for a game movie.
    _bytes: &'static [u8],
    /// The 12-byte movie reference the view points at; must outlive the view. `None` for a game
    /// movie (the game's movie manager owns that view's reference).
    _reference: Option<Box<[u32; 3]>>,
    /// The store slot holding a mod movie's definition (released with the movie).
    store_slot: Option<u32>,
    scene_id: u32,
    view: usize,
    /// The game's UI scene manager (its lock serializes our ActionScript calls with the game's).
    mgr: usize,
    /// The movie component that puts the view on screen, once made (see [`Movie::show`]).
    component: usize,
    /// Whether the component is in the game's draw list now.
    drawn: bool,
}

// The movie is only touched on the home thread; the runtime keeps it in its own state.
unsafe impl Send for Movie {}

/// An ActionScript argument.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Arg<'a> {
    Null,
    Str(&'a str),
    Int(i32),
    UInt(u32),
    Num(f64),
    Bool(bool),
}

/// An ActionScript value read back from a movie (a function's return value, a variable).
#[derive(Clone, Debug, PartialEq)]
pub enum Out {
    Undefined,
    Null,
    Bool(bool),
    Int(i32),
    UInt(u32),
    Num(f64),
    Str(alloc::string::String),
    /// An object, array or function: only its GFx type is reported.
    Other(u32),
}

/// A movie being unloaded (see [`Movie::release`]).
pub struct Release {
    movie: Option<Movie>,
    stage: u8,
}

impl Release {
    /// Does the next step; call it on hook calls at least a frame apart (VIper waits about a second
    /// between them). `true` once the movie is gone.
    pub fn step(&mut self) -> bool {
        let Some(m) = self.movie.as_mut() else { return true };
        // SAFETY: on the home thread inside the hook; the teardown the game uses for its scenes.
        unsafe {
            match self.stage {
                0 => {
                    call!(g::UI_SCENE_DESTROY, fn(u32))(m.scene_id);
                    if m.component != 0 {
                        call!(g::GAME_FREE, fn(usize))(m.component);
                        m.component = 0;
                    }
                }
                _ => {
                    let delete: extern "C" fn(usize, u32) = core::mem::transmute(rd::<usize>(rd::<usize>(m.view)));
                    delete(m.view, 1);
                    if let Some(slot) = m.store_slot {
                        let store = game_addr(g::SCALEFORM_STORE);
                        let release: extern "C" fn(usize, u32) =
                            core::mem::transmute(rd::<usize>(rd::<usize>(store) + g::VT_STORE_RELEASE_SLOT as usize));
                        release(store, slot);
                    }
                    // The reference box drops with the movie, after the view that pointed at it.
                    self.movie = None;
                    return true;
                }
            }
        }
        self.stage += 1;
        false
    }
}

/// Why a call into a movie didn't happen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallError {
    /// The movie hasn't run its first frame yet (try again on a later hook call).
    NotReady,
    /// The movie's root isn't the ActionScript 3 root VIper knows how to call.
    NotAs3,
    /// A path with a NUL in it.
    BadPath,
    /// The game reported that the call or variable access failed (no such function or variable).
    Failed,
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

impl Value {
    fn empty() -> Self {
        Value {
            managed: [u64::MAX; 2],
            object: 0,
            kind: mv::VALUE_UNDEFINED,
            _pad: 0,
            data: 0,
            _pad2: 0,
        }
    }

    /// Copies the value out and drops the reference the game gave it, if any.
    ///
    /// # Safety
    /// A value the game just filled.
    unsafe fn take(mut self) -> Out {
        let d = self.data;
        let out = match self.kind & mv::VALUE_TYPE_MASK {
            mv::VALUE_UNDEFINED => Out::Undefined,
            mv::VALUE_NULL => Out::Null,
            mv::VALUE_BOOL => Out::Bool(d & 0xFF != 0),
            mv::VALUE_INT => Out::Int(d as u32 as i32),
            mv::VALUE_UINT => Out::UInt(d as u32),
            mv::VALUE_NUMBER => Out::Num(f64::from_bits(d)),
            mv::VALUE_STRING => {
                let text = if self.kind & mv::VALUE_MANAGED != 0 && d != 0 {
                    rd::<usize>(d as usize)
                } else {
                    d as usize
                };
                Out::Str(c_text(text))
            }
            k => Out::Other(k),
        };
        if self.kind & mv::VALUE_MANAGED != 0 {
            call!(g::GFX_VALUE_RELEASE, fn(*mut Value, u64))(&mut self, d);
        }
        out
    }
}

/// A copy of a NUL-terminated UTF-8 string (bounded).
///
/// # Safety
/// `p` is null or points at a NUL-terminated string.
unsafe fn c_text(p: usize) -> alloc::string::String {
    if p == 0 {
        return alloc::string::String::new();
    }
    let mut n = 0;
    while n < 4096 && *((p + n) as *const u8) != 0 {
        n += 1;
    }
    alloc::string::String::from_utf8_lossy(core::slice::from_raw_parts(p as *const u8, n)).into_owned()
}

/// The values for `args`, and the C strings they point at (keep both alive for the call).
fn values(args: &[Arg<'_>]) -> (Vec<Value>, Vec<Option<CString>>) {
    let strings: Vec<Option<CString>> = args
        .iter()
        .map(|a| match a {
            Arg::Str(s) => Some(CString::new(s.replace('\0', "")).unwrap_or_default()),
            _ => None,
        })
        .collect();
    let values = args
        .iter()
        .zip(&strings)
        .map(|(a, s)| {
            let (kind, data) = match a {
                Arg::Null => (mv::VALUE_NULL, 0),
                Arg::Str(_) => (mv::VALUE_STRING, s.as_ref().map_or(0, |s| s.as_ptr() as u64)),
                Arg::Int(i) => (mv::VALUE_INT, *i as u32 as u64),
                Arg::UInt(u) => (mv::VALUE_UINT, *u as u64),
                Arg::Num(n) => (mv::VALUE_NUMBER, n.to_bits()),
                Arg::Bool(b) => (mv::VALUE_BOOL, *b as u64),
            };
            Value {
                kind,
                data,
                ..Value::empty()
            }
        })
        .collect();
    (values, strings)
}

/// Scene ids VIper's movies use: the menu's per mod slot, then the rest.
fn movie_scene_id(slot: u16, n: u32) -> u32 {
    SCENE_ID.wrapping_add(0x100 * (slot as u32 + 1)).wrapping_add(n & 0xFF)
}

static NEXT_MOVIE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

impl Movie {
    /// Loads `bytes` (an uncompressed AS3 SWF or GFX) as movie `name` for a mod's menu, in scene
    /// `slot` (one per mod linked into the game, so each mod's menu has its own; the movie name must
    /// differ between slots too).
    ///
    /// # Safety
    /// Call only on VIper's home thread inside the hook, once the game's UI is up.
    pub unsafe fn create(bytes: &'static [u8], name: &str, slot: u16) -> Result<Movie, &'static str> {
        Self::load(bytes, name, SCENE_ID.wrapping_add(slot as u32))
    }

    /// Loads a mod's own movie (`bytes`, an uncompressed AS3 SWF or GFX), hidden until
    /// [`Movie::show`]. `slot` is the mod's slot ([`crate::link::slot`]); the movie gets a name and
    /// scene of its own.
    ///
    /// # Safety
    /// Call only on VIper's home thread inside the hook, once the game's UI is up.
    pub unsafe fn load_bytes(bytes: &'static [u8], slot: u16) -> Result<Movie, &'static str> {
        let n = NEXT_MOVIE.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        if n >= 0x100 {
            return Err("too many movies");
        }
        let name = alloc::format!("viper_movie_{slot}_{n}");
        Self::load(bytes, &name, movie_scene_id(slot, n))
    }

    /// Requests one of the game's own movies by the name it has in the game's data, hidden until
    /// [`Movie::show`]. The game streams it in; [`Movie::ready`] says when it has run.
    ///
    /// # Safety
    /// Call only on VIper's home thread inside the hook, once the game's UI is up.
    pub unsafe fn request(name: &str, slot: u16) -> Result<Movie, &'static str> {
        let cname = CString::new(name).map_err(|_| "bad movie name")?;
        let hash = call!(g::HASH32_NS, fn(u32, *const c_char) -> u32)(1, cname.as_ptr());
        Self::request_hash(hash, slot)
    }

    /// [`Movie::request`] by the movie's name hash.
    ///
    /// # Safety
    /// As [`Movie::request`].
    pub unsafe fn request_hash(hash: u32, slot: u16) -> Result<Movie, &'static str> {
        let mgr = rd::<usize>(game_addr(g::UI_SCENE_MGR));
        let movies = rd::<usize>(game_addr(g::MOVIE_MGR));
        if mgr == 0 || movies == 0 {
            return Err("the game's UI isn't up yet");
        }
        let n = NEXT_MOVIE.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        if n >= 0x100 {
            return Err("too many movies");
        }
        let (width, height) = ui_extent(mgr).ok_or("the game has no movie view to take the UI size from yet")?;
        let params = view_params(hash, width, height);
        let view = call!(g::MOVIE_VIEW_REQUEST, fn(usize, *const ViewParams) -> usize)(movies, &params);
        if view == 0 {
            return Err("the game made no view for that movie");
        }
        Self::put_on_scene(mgr, view, movie_scene_id(slot, n), &[], None, None)
    }

    unsafe fn load(bytes: &'static [u8], name: &str, scene_id: u32) -> Result<Movie, &'static str> {
        let store = game_addr(g::SCALEFORM_STORE);
        if rd::<usize>(store) != game_addr(g::SCALEFORM_STORE_VTABLE) {
            return Err("the movie store isn't where this build keeps it");
        }
        let mgr = rd::<usize>(game_addr(g::UI_SCENE_MGR));
        if mgr == 0 {
            return Err("the game's UI isn't up yet");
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
        let params = view_params(hash, width, height);
        let alloc = call!(g::GAME_ALLOC, fn(usize) -> usize);
        let view = alloc(mv::SIZE);
        if view == 0 {
            return Err("out of memory");
        }
        let pair: [usize; 2] = [&*reference as *const [u32; 3] as usize, 0];
        call!(g::SF_MOVIE_VIEW_CTOR, fn(usize, *const [usize; 2], *const ViewParams) -> usize)(view, &pair, &params);

        Self::put_on_scene(mgr, view, scene_id, bytes, Some(reference), Some(slot))
    }

    /// Puts `view` on a new UI scene the game advances every frame.
    unsafe fn put_on_scene(
        mgr: usize,
        view: usize,
        scene_id: u32,
        bytes: &'static [u8],
        reference: Option<Box<[u32; 3]>>,
        store_slot: Option<u32>,
    ) -> Result<Movie, &'static str> {
        let find = call!(g::UI_SCENE_FIND, fn(usize, u32) -> usize);
        if find(mgr, scene_id) != mgr + ui_scene::MGR_NONE {
            return Err("the movie's scene already exists");
        }
        let scene = call!(g::GAME_ALLOC, fn(usize) -> usize)(ui_scene::SIZE);
        if scene == 0 {
            return Err("out of memory");
        }
        let id = scene_id;
        call!(g::UI_SCENE_CTOR, fn(usize, usize, *const u32, u8))(scene, rd::<usize>(mgr + ui_scene::MGR_CTX), &id, ui_scene::KIND_LAYERED);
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
            store_slot,
            scene_id,
            view,
            mgr,
            component: 0,
            drawn: false,
        })
    }

    /// Puts the movie on screen: the scene only advances and captures the view; the game draws the
    /// movie components in its draw list, so this adds one for our view, on top of the game's
    /// menus. Needs [`Movie::ready`] (until then the view has no movie to draw). Idempotent.
    pub fn show(&mut self) -> Result<(), &'static str> {
        if self.drawn {
            return Ok(());
        }
        if !self.ready() {
            return Err("the movie isn't ready yet");
        }
        // SAFETY: on the home thread inside the hook; the component is ours, built and filled as
        // the game fills its own before registering it.
        unsafe {
            if self.component == 0 {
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
                self.component = comp;
            }
            call!(g::MOVIE_DRAW_REGISTER, fn(usize, u8))(self.component, 0);
        }
        self.drawn = true;
        Ok(())
    }

    /// Takes the movie off the screen (it stays loaded and keeps running; [`Movie::show`] puts it
    /// back).
    pub fn hide(&mut self) {
        if self.drawn {
            // SAFETY: our registered component; the unregister takes the draw list's lock.
            unsafe { call!(g::MOVIE_DRAW_UNREGISTER, fn(usize))(self.component) };
            self.drawn = false;
        }
    }

    /// Whether the movie is in the game's draw list.
    pub fn on_screen(&self) -> bool {
        self.drawn
    }

    /// Whether the movie has run its first frame (ActionScript can be called).
    pub fn ready(&self) -> bool {
        unsafe { rd::<u32>(self.view + mv::STATE) == mv::STATE_READY }
    }

    /// The AS3 root to call into, once the movie runs.
    fn root(&self) -> Result<usize, CallError> {
        // SAFETY: our view.
        unsafe { view_root(self.view) }
    }

    /// Calls the ActionScript function at `path` (e.g. `"root.show"`). `None` if the movie isn't
    /// ready yet; otherwise whether the call ran.
    pub fn invoke(&self, path: &str, args: &[Arg<'_>]) -> Option<bool> {
        if !self.ready() { return None; }
        let path = CString::new(path).ok()?;
        let (vals, _strings) = values(args);
        unsafe {
            let movie = rd::<usize>(self.view + mv::MOVIE);
            if movie == 0 { return None; }
            let root = rd::<usize>(movie + mv::ROOT);
            if root == 0 { return None; }
            let invoke: extern "C" fn(usize, *const c_char, *mut Value, *const Value, u32) -> bool =
                core::mem::transmute(rd::<usize>(rd::<usize>(root) + mv::VT_INVOKE));
            Some(self.locked(|| invoke(root, path.as_ptr(), core::ptr::null_mut(), vals.as_ptr(), vals.len() as u32)))
        }
    }

    /// Calls the ActionScript function at `path` (`"root.setTime"`) and returns what it returned.
    pub fn call(&self, path: &str, args: &[Arg<'_>]) -> Result<Out, CallError> {
        let root = self.root()?;
        let path = CString::new(path).map_err(|_| CallError::BadPath)?;
        let (vals, _strings) = values(args);
        let mut out = Value::empty();
        // SAFETY: the AS3 root (checked by class); the arguments and result live across the call.
        unsafe {
            let invoke: extern "C" fn(usize, *const c_char, *mut Value, *const Value, u32) -> bool =
                core::mem::transmute(rd::<usize>(rd::<usize>(root) + mv::VT_INVOKE));
            let ok = self.locked(|| invoke(root, path.as_ptr(), &mut out, vals.as_ptr(), vals.len() as u32));
            let got = out.take();
            if ok {
                Ok(got)
            } else {
                Err(CallError::Failed)
            }
        }
    }

    /// Reads the ActionScript variable at `path` (`"root.score"`).
    pub fn get(&self, path: &str) -> Result<Out, CallError> {
        let root = self.root()?;
        // SAFETY: the AS3 root of our ready view.
        unsafe { get_at(self.mgr, root, path) }
    }

    /// Sets the ActionScript variable at `path` (`"root.title.text"`).
    pub fn set(&self, path: &str, value: Arg<'_>) -> Result<(), CallError> {
        let root = self.root()?;
        // SAFETY: as in `get`.
        unsafe { set_at(self.mgr, root, path, value) }
    }

    /// The movie's name hash (for a game movie, the one it was requested by).
    pub fn name_hash(&self) -> u32 {
        // SAFETY: our view; its reference pair is set by the view constructor.
        unsafe {
            let r = rd::<usize>(self.view + mv::REFERENCE);
            if r == 0 {
                0
            } else {
                rd::<u32>(r)
            }
        }
    }

    /// Starts unloading the movie, in steps a frame apart at least (the game's renderer and UI
    /// thread can still be using the view in the frame being drawn): this one takes the movie off
    /// the screen and its view off the scene. Call [`Release::step`] on later hook calls until it
    /// says it is done.
    pub fn release(mut self) -> Release {
        self.hide();
        // SAFETY: on the home thread inside the hook, under the UI scene manager's lock.
        unsafe {
            self.locked(|| {
                let scene = call!(g::UI_SCENE_FIND, fn(usize, u32) -> usize)(self.mgr, self.scene_id);
                if scene != 0 && scene != self.mgr + ui_scene::MGR_NONE {
                    call!(g::UI_SCENE_SET_VIEW, fn(usize, usize))(scene, 0);
                }
            });
        }
        Release {
            movie: Some(self),
            stage: 0,
        }
    }

    /// Runs `f` holding the UI scene manager's lock, which the game holds while it queues its
    /// scenes. (The scene's own "lock" is a single compare-and-swap that doesn't exclude anyone, and
    /// taking it from here unbalanced the view's lock counts.)
    fn locked<R>(&self, f: impl FnOnce() -> R) -> R {
        // SAFETY: our UI scene manager.
        unsafe { ui_locked(self.mgr, f) }
    }
}

/// One of the game's own movies in its draw list (a component the game shows), e.g. its HUD.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GameMovie {
    /// The component (a game object that lives as long as the game's UI).
    pub component: usize,
    /// Its name in the game's UI data ("hud", "minimap", "generic_movie").
    pub name: alloc::string::String,
    /// Draw order (lower is drawn first).
    pub order: i32,
}

/// The game's movies on screen now, in draw order (VIper's own movies excluded).
pub fn game_movies() -> Vec<GameMovie> {
    let mut out = Vec::new();
    // SAFETY: the draw list is read under its lock; every item is checked by class before its
    // fields are read.
    unsafe {
        let lock = game_addr(g::DRAW_LIST_LOCK);
        call!(g::LOCK_ENTER, fn(usize))(lock);
        let list = game_addr(g::DRAW_LIST);
        let count = rd::<u32>(list + 4).min(256) as usize;
        let items = rd::<usize>(list + 8);
        if items != 0 {
            for i in 0..count {
                let c = rd::<usize>(items + 8 * i);
                if c == 0 || rd::<usize>(c) != game_addr(g::MOVIE_COMPONENT_VTABLE) {
                    continue;
                }
                let name = c_text(rd::<usize>(c + mc::NAME));
                if name.is_empty() {
                    continue; // VIper's own components have no name
                }
                out.push(GameMovie {
                    component: c,
                    name,
                    order: rd::<i32>(c + mc::ORDER),
                });
            }
        }
        call!(g::LOCK_LEAVE, fn(usize))(lock);
    }
    out
}

/// Whether a component is in the draw list now. Call with the list's lock held.
unsafe fn drawn(component: usize) -> bool {
    let list = game_addr(g::DRAW_LIST);
    let count = rd::<u32>(list + 4).min(256) as usize;
    let items = rd::<usize>(list + 8);
    items != 0 && (0..count).any(|i| rd::<usize>(items + 8 * i) == component)
}

/// Takes one of the game's movies off the screen, as the game does when it hides one. The game may
/// put it back by itself (when it shows that part of its UI again).
pub fn hide_game_movie(m: &GameMovie) {
    if m.component == 0 {
        return;
    }
    // SAFETY: the game's own unregister; it ignores a component that isn't in the list.
    unsafe { call!(g::MOVIE_DRAW_UNREGISTER, fn(usize))(m.component) };
}

/// Puts one of the game's movies back on screen (unless it is already there). `false` if the
/// component no longer looks like one.
pub fn show_game_movie(m: &GameMovie) -> bool {
    // SAFETY: the component is checked by class; the draw list is checked under its (recursive)
    // lock, which the register takes too, so it is never added twice.
    unsafe {
        if m.component == 0 || rd::<usize>(m.component) != game_addr(g::MOVIE_COMPONENT_VTABLE) {
            return false;
        }
        let lock = game_addr(g::DRAW_LIST_LOCK);
        call!(g::LOCK_ENTER, fn(usize))(lock);
        if !drawn(m.component) {
            call!(g::MOVIE_DRAW_REGISTER, fn(usize, u8))(m.component, rd::<u8>(m.component + mc::REGISTER_FLAG));
        }
        call!(g::LOCK_LEAVE, fn(usize))(lock);
    }
    true
}

/// The AS3 root of a ready movie view.
///
/// # Safety
/// `view` is a live movie view.
unsafe fn view_root(view: usize) -> Result<usize, CallError> {
    if rd::<u32>(view + mv::STATE) != mv::STATE_READY {
        return Err(CallError::NotReady);
    }
    // The movie and root are checked before use, the root by its class (only the AS3 root's
    // slots are called).
    let movie = rd::<usize>(view + mv::MOVIE);
    if movie == 0 {
        return Err(CallError::NotReady);
    }
    let root = rd::<usize>(movie + mv::ROOT);
    if root == 0 {
        return Err(CallError::NotReady);
    }
    if rd::<usize>(root) != game_addr(g::AS3_ROOT_VTABLE) {
        return Err(CallError::NotAs3);
    }
    Ok(root)
}

/// Runs `f` holding the UI scene manager's lock, which the game holds while it advances movies.
unsafe fn ui_locked<R>(mgr: usize, f: impl FnOnce() -> R) -> R {
    let lock = mgr + ui_scene::MGR_LOCK;
    call!(g::LOCK_ENTER, fn(usize))(lock);
    let r = f();
    call!(g::LOCK_LEAVE, fn(usize))(lock);
    r
}

/// GetVariable on an AS3 root.
///
/// # Safety
/// `root` is a live AS3 movie root (checked by class), `mgr` the UI scene manager.
unsafe fn get_at(mgr: usize, root: usize, path: &str) -> Result<Out, CallError> {
    let path = CString::new(path).map_err(|_| CallError::BadPath)?;
    let mut out = Value::empty();
    let get: extern "C" fn(usize, *mut Value, *const c_char) -> bool =
        core::mem::transmute(rd::<usize>(rd::<usize>(root) + mv::VT_GET_VARIABLE));
    let ok = ui_locked(mgr, || get(root, &mut out, path.as_ptr()));
    let got = out.take();
    if ok {
        Ok(got)
    } else {
        Err(CallError::Failed)
    }
}

/// SetVariable on an AS3 root.
///
/// # Safety
/// As [`get_at`].
unsafe fn set_at(mgr: usize, root: usize, path: &str, value: Arg<'_>) -> Result<(), CallError> {
    let path = CString::new(path).map_err(|_| CallError::BadPath)?;
    let (vals, _strings) = values(core::slice::from_ref(&value));
    let set: extern "C" fn(usize, *const c_char, *const Value, u32) -> bool =
        core::mem::transmute(rd::<usize>(rd::<usize>(root) + mv::VT_SET_VARIABLE));
    if ui_locked(mgr, || set(root, path.as_ptr(), vals.as_ptr(), 1)) {
        Ok(())
    } else {
        Err(CallError::Failed)
    }
}

/// The AS3 root of one of the game's movies, if it runs one.
unsafe fn game_movie_root(m: &GameMovie) -> Result<(usize, usize), CallError> {
    if m.component == 0 || rd::<usize>(m.component) != game_addr(g::MOVIE_COMPONENT_VTABLE) {
        return Err(CallError::NotReady);
    }
    let view = rd::<usize>(m.component + mc::VIEW);
    let mgr = rd::<usize>(game_addr(g::UI_SCENE_MGR));
    if view == 0 || mgr == 0 {
        return Err(CallError::NotReady);
    }
    Ok((mgr, view_root(view)?))
}

/// Reads an ActionScript variable of one of the game's movies (`"root.visible"`).
pub fn game_movie_get(m: &GameMovie, path: &str) -> Result<Out, CallError> {
    // SAFETY: the component, its view and root are checked before use.
    unsafe {
        let (mgr, root) = game_movie_root(m)?;
        get_at(mgr, root, path)
    }
}

/// Sets an ActionScript variable of one of the game's movies.
pub fn game_movie_set(m: &GameMovie, path: &str, value: Arg<'_>) -> Result<(), CallError> {
    // SAFETY: as in `game_movie_get`.
    unsafe {
        let (mgr, root) = game_movie_root(m)?;
        set_at(mgr, root, path, value)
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
        let v = view_params(0xdead_beef, 3840.0, 2160.0);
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
