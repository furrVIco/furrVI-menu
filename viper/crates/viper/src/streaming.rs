//! Asset streaming: asking the game to load a model and keeping it in memory.
//!
//! A request holds the model until it is released. Requests a mod makes with
//! [`Game::request_model`] last until [`Game::release_model`]; the ones VIper makes by itself when a
//! spawn finds its model missing are dropped once the spawn has happened, or after
//! [`AUTO_HOLD_MS`] if it never does.

use alloc::vec::Vec;

use viper_rt::engine;
use viper_rt::math::Vec3;

use crate::{Error, Game, Model, Result};

/// How long a request VIper made for a spawn is kept when the spawn doesn't happen.
pub const AUTO_HOLD_MS: u64 = 60_000;

struct Hold {
    hash: u64,
    word: u16,
    /// Asked for by the mod (kept until released), rather than by a spawn.
    explicit: bool,
    since: u64,
    /// When the model was first seen in memory (0 = not yet).
    loaded_at: u64,
}

/// The model requests VIper holds.
#[derive(Default)]
pub(crate) struct Models {
    holds: Vec<Hold>,
    /// Streaming objects of the assets a mod requested.
    assets: Vec<u32>,
    /// A streaming focus a mod set: until when, the state VIper wrote, and the state before.
    focus: Option<Focus>,
}

struct Focus {
    until: u64,
    ours: [u8; viper_rt::layout::game::FOCUS_STATE_SIZE],
    before: [u8; viper_rt::layout::game::FOCUS_STATE_SIZE],
}

impl Focus {
    /// Puts the game's own focus back, unless the game has changed it since.
    fn restore(self) {
        if engine::streaming_focus_state() == self.ours {
            engine::restore_streaming_focus(self.before);
            crate::log!("streaming focus given back");
        }
    }
}

/// The longest a mod's streaming focus is kept.
pub const FOCUS_MAX_MS: u64 = 5_000;

impl Models {
    /// Drops the automatic requests that outlived [`AUTO_HOLD_MS`]. Called on every hook call.
    pub(crate) fn service(&mut self, now: u64) {
        if self.focus.as_ref().is_some_and(|f| now >= f.until) {
            if let Some(f) = self.focus.take() {
                f.restore();
            }
        }
        self.holds.retain(|h| {
            if !h.explicit && now.saturating_sub(h.since) >= AUTO_HOLD_MS {
                engine::release_model_request(h.word);
                crate::log!("{}: released the automatic request (no spawn used it)", Model::from_hash(h.hash));
                return false;
            }
            true
        });
    }

    fn find(&mut self, hash: u64) -> Option<&mut Hold> {
        self.holds.iter_mut().find(|h| h.hash == hash)
    }

    /// Makes sure a request for `model` (id `id`) is held; `explicit` upgrades an automatic one.
    fn hold(&mut self, model: Model, id: u32, explicit: bool, now: u64) -> Result<()> {
        if let Some(h) = self.find(model.hash()) {
            h.explicit |= explicit;
            return Ok(());
        }
        let word = engine::request_model(id);
        crate::log!("{model}: requested (id {id:#x}, request word {word:#06x})");
        if word & viper_rt::layout::game::model_request::INDEX_MASK == 0 {
            return Err(Error::Refused("model request"));
        }
        self.holds.push(Hold {
            hash: model.hash(),
            word,
            explicit,
            since: now,
            loaded_at: 0,
        });
        Ok(())
    }

    /// Drops the request for `hash`, if VIper holds one. `only_auto` keeps a mod's own request.
    fn release(&mut self, hash: u64, only_auto: bool) -> bool {
        let Some(i) = self.holds.iter().position(|h| h.hash == hash && !(only_auto && h.explicit)) else {
            return false;
        };
        let h = self.holds.swap_remove(i);
        engine::release_model_request(h.word);
        true
    }
}

impl Game<'_> {
    fn model_id(&self, model: Model) -> Result<engine::ModelInfo> {
        engine::lookup_model(model.hash()).ok_or(Error::UnknownModel)
    }

    /// Asks the game to load `model` and keeps it in memory until [`Game::release_model`]. Returns
    /// whether it is loaded already; poll this (or [`Game::is_model_loaded`]) until it is. Asking
    /// again for a model already requested only checks it.
    pub fn request_model(&self, model: Model) -> Result<bool> {
        let info = self.model_id(model)?;
        let mut st = self.state.borrow_mut();
        st.models.hold(model, info.id, true, self.now)?;
        let loaded = engine::model_loaded(info.id);
        if loaded {
            if let Some(h) = st.models.find(model.hash()) {
                if h.loaded_at == 0 {
                    h.loaded_at = self.now;
                    crate::log!("{model}: loaded after {} ms", self.now.saturating_sub(h.since));
                }
            }
        }
        Ok(loaded)
    }

    /// The joaat of `model`'s internal name (e.g. `joaat("player_story000_00")`), `None` if the
    /// game has no such model. Match it against names from the game's own metadata.
    pub fn model_name_hash(&self, model: Model) -> Option<u32> {
        engine::model_name_hash(model.hash())
    }

    /// Finds an `f32` field of ped model infos by values the game's own metadata gives for some
    /// models (e.g. each model's `Scale`): the offset where every model of `known` holds its value,
    /// within the first `span` bytes. `None` unless exactly one offset fits.
    pub fn find_model_f32(&self, known: &[(Model, f32)], span: usize) -> Option<usize> {
        let k: Vec<(u64, f32)> = known.iter().map(|&(m, v)| (m.hash(), v)).collect();
        engine::find_archetype_f32(&k, span)
    }

    /// Reads the `f32` at `offset` in `model`'s model info (an offset from [`Game::find_model_f32`]).
    pub fn model_f32(&self, model: Model, offset: usize) -> Option<f32> {
        let a = engine::archetype_ptr(model.hash())?;
        (engine::accessible_span(a + offset, 4, false) == 4).then(|| unsafe { core::ptr::read_unaligned((a + offset) as *const f32) })
    }

    /// Writes the `f32` at `offset` in `model`'s model info. It applies to every ped of that model.
    pub fn set_model_f32(&self, model: Model, offset: usize, value: f32) -> Result<()> {
        if !value.is_finite() {
            return Err(crate::Error::InvalidArgument("non-finite value"));
        }
        let a = engine::archetype_ptr(model.hash()).ok_or(crate::Error::UnknownModel)?;
        if engine::accessible_span(a + offset, 4, true) < 4 {
            return Err(crate::Error::Refused("the model info isn't writable there"));
        }
        // SAFETY: a live model info, the 4 bytes checked writable.
        unsafe { core::ptr::write_unaligned((a + offset) as *mut f32, value) };
        Ok(())
    }

    /// The offsets (4-aligned, below `span`) in the entity at `address` ([`Entity::address`]
    /// (crate::Entity::address)) whose `f32` is `value` (within 1e-5). Empty if the memory isn't
    /// readable.
    pub fn entity_f32_offsets(&self, address: usize, value: f32, span: usize) -> Vec<usize> {
        if address == 0 || engine::accessible_span(address, span, false) < span {
            return Vec::new();
        }
        // SAFETY: the first `span` bytes were checked readable.
        (0x10..span).step_by(4).filter(|&o| (unsafe { core::ptr::read_unaligned((address + o) as *const f32) } - value).abs() < 1e-5).collect()
    }

    /// Like [`Game::entity_f32_offsets`], one pointer deeper: `(field, offset)` pairs where the
    /// pointer at `address + field` (8-aligned, below `span1`) leads to an object whose `f32` at
    /// `offset` (below `span2`) is `value`. At most 64.
    pub fn entity_f32_paths(&self, address: usize, value: f32, span1: usize, span2: usize) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        if address == 0 || engine::accessible_span(address, span1, false) < span1 {
            return out;
        }
        let mut seen: Vec<usize> = Vec::new();
        for f in (0..span1).step_by(8) {
            // SAFETY: inside the span checked readable.
            let p = unsafe { core::ptr::read_unaligned((address + f) as *const usize) };
            if p < 0x10000 || p & 7 != 0 || p == address || seen.contains(&p) {
                continue;
            }
            seen.push(p);
            if engine::accessible_span(p, span2, false) < span2 {
                continue;
            }
            for o in (0..span2).step_by(4) {
                // SAFETY: the first `span2` bytes at `p` were checked readable.
                if (unsafe { core::ptr::read_unaligned((p + o) as *const f32) } - value).abs() < 1e-5 {
                    out.push((f, o));
                    if out.len() >= 64 {
                        return out;
                    }
                }
            }
        }
        out
    }

    /// The object address a path's pointer leads to (see [`Game::entity_f32_paths`]).
    pub fn entity_ptr_at(&self, address: usize, field: usize) -> Option<usize> {
        if address == 0 || engine::accessible_span(address + field, 8, false) < 8 {
            return None;
        }
        // SAFETY: checked readable.
        let p = unsafe { core::ptr::read_unaligned((address + field) as *const usize) };
        (p >= 0x10000).then_some(p)
    }

    /// Reads the `f32` at `offset` in the entity at `address`.
    pub fn entity_f32(&self, address: usize, offset: usize) -> Option<f32> {
        (address != 0 && engine::accessible_span(address + offset, 4, false) == 4)
            .then(|| unsafe { core::ptr::read_unaligned((address + offset) as *const f32) })
    }

    /// Writes the `f32` at `offset` in the entity at `address` (an offset from
    /// [`Game::entity_f32_offsets`]).
    pub fn set_entity_f32(&self, address: usize, offset: usize, value: f32) -> Result<()> {
        if !value.is_finite() {
            return Err(crate::Error::InvalidArgument("non-finite value"));
        }
        if address == 0 || engine::accessible_span(address + offset, 4, true) < 4 {
            return Err(crate::Error::Refused("the entity isn't writable there"));
        }
        // SAFETY: the 4 bytes were checked writable.
        unsafe { core::ptr::write_unaligned((address + offset) as *mut f32, value) };
        Ok(())
    }

    /// Every ped model the game defines, loaded or not (their names are not known).
    pub fn ped_models(&self) -> Vec<Model> {
        self.models_of_kind(|k| k == viper_rt::layout::game::archetype::TYPE_PED)
    }

    /// Every object (prop) model the game defines: the models that are neither peds nor vehicles.
    pub fn object_models(&self) -> Vec<Model> {
        use viper_rt::layout::game::archetype::{TYPE_PED, TYPE_VEHICLE};
        self.models_of_kind(|k| k != TYPE_PED && k != TYPE_VEHICLE)
    }

    fn models_of_kind(&self, keep: impl Fn(u8) -> bool) -> Vec<Model> {
        let mut v: Vec<Model> = engine::all_models().into_iter().filter(|&(_, k)| keep(k)).map(|(h, _)| Model::from_hash(h)).collect();
        v.sort();
        v
    }

    /// Whether `model`'s data is in memory.
    pub fn is_model_loaded(&self, model: Model) -> Result<bool> {
        Ok(engine::model_loaded(self.model_id(model)?.id))
    }

    /// Releases a model asked for with [`Game::request_model`]; the game may unload it once nothing
    /// uses it. `false` if VIper held no request for it.
    pub fn release_model(&self, model: Model) -> bool {
        self.state.borrow_mut().models.release(model.hash(), false)
    }

    /// Releases every model request VIper holds, a mod's and its own (a memory flush): what spawned
    /// entities use stays loaded, the rest the game may unload when it needs the room. A mod that
    /// still needs one asks again. Returns how many requests were released.
    pub fn release_all_models(&self) -> usize {
        let mut st = self.state.borrow_mut();
        let n = st.models.holds.len();
        for h in st.models.holds.drain(..) {
            engine::release_model_request(h.word);
        }
        n
    }

    /// How many model requests VIper holds right now.
    pub fn held_models(&self) -> usize {
        self.state.borrow().models.holds.len()
    }

    /// For spawns: `Ok(())` once the model of `info` is loaded; otherwise requests it (held until
    /// the spawn happens) and returns [`Error::ModelStreaming`], which makes VIper retry the action.
    pub(crate) fn ensure_loaded(&self, model: Model, info: engine::ModelInfo) -> Result<()> {
        if engine::model_loaded(info.id) {
            return Ok(());
        }
        self.state.borrow_mut().models.hold(model, info.id, false, self.now)?;
        Err(Error::ModelStreaming)
    }

    /// After a spawn: drops the automatic request for `model`, if VIper made one.
    pub(crate) fn spawned(&self, model: Model) {
        self.state.borrow_mut().models.release(model.hash(), true);
    }
}

/// A named asset the game streams: an animation dictionary, a particle effect asset or a texture
/// dictionary.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Asset {
    kind: AssetKind,
    hash: u64,
}

/// Which store an [`Asset`] is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AssetKind {
    AnimDict,
    ParticleAsset,
    /// Texture dictionaries, by 64-bit name hash (the game's 64-bit name hash function is not
    /// known, so by hash only).
    TextureDict,
}

impl Asset {
    /// An animation dictionary, by name (hashed like the game's names).
    pub fn anim_dict(name: &str) -> Self {
        Self::anim_dict_hash(viper_rt::hash::joaat(name))
    }
    pub const fn anim_dict_hash(hash: u32) -> Self {
        Self { kind: AssetKind::AnimDict, hash: hash as u64 }
    }
    /// A particle effect asset, by name.
    pub fn particle_asset(name: &str) -> Self {
        Self::particle_asset_hash(viper_rt::hash::joaat(name))
    }
    pub const fn particle_asset_hash(hash: u32) -> Self {
        Self { kind: AssetKind::ParticleAsset, hash: hash as u64 }
    }
    /// A texture dictionary, by its 64-bit name hash.
    pub const fn texture_dict_hash(hash: u64) -> Self {
        Self { kind: AssetKind::TextureDict, hash }
    }
    pub const fn kind(self) -> AssetKind {
        self.kind
    }
    /// The name hash (32-bit for animation dictionaries and particle assets).
    pub const fn hash(self) -> u64 {
        self.hash
    }

    fn store(self) -> engine::AssetStore {
        store_of(self.kind)
    }

    fn object(self) -> Result<u32> {
        self.store().object(self.hash).ok_or(Error::NotFound)
    }
}

fn store_of(kind: AssetKind) -> engine::AssetStore {
    match kind {
        AssetKind::AnimDict => engine::AssetStore::AnimDicts,
        AssetKind::ParticleAsset => engine::AssetStore::ParticleAssets,
        AssetKind::TextureDict => engine::AssetStore::TextureDicts,
    }
}

impl core::fmt::Display for Asset {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let k = match self.kind {
            AssetKind::AnimDict => "anim dict",
            AssetKind::ParticleAsset => "particle asset",
            AssetKind::TextureDict => "texture dict",
        };
        write!(f, "{k} {:#010x}", self.hash)
    }
}

impl Models {
    fn asset_held(&self, object: u32) -> bool {
        self.assets.contains(&object)
    }
}

impl Game<'_> {
    /// Whether the game has the asset (loaded or not).
    pub fn asset_exists(&self, asset: Asset) -> bool {
        asset.object().is_ok()
    }

    /// Every asset of a kind the game has, by name hash.
    pub fn assets(&self, kind: AssetKind) -> Vec<Asset> {
        store_of(kind).names().into_iter().map(|hash| Asset { kind, hash }).collect()
    }

    /// Asks the game to load an asset and keeps it in memory until [`Game::release_asset`].
    /// Returns whether it is loaded already; poll until it is. [`Error::NotFound`] if the game has
    /// no such asset.
    pub fn request_asset(&self, asset: Asset) -> Result<bool> {
        let object = asset.object()?;
        let mut st = self.state.borrow_mut();
        if !st.models.asset_held(object) {
            engine::request_streaming_object(object);
            st.models.assets.push(object);
            crate::log!("{asset}: requested (object {object:#x})");
        }
        Ok(engine::streaming_object_loaded(object))
    }

    /// Whether an asset is in memory.
    pub fn is_asset_loaded(&self, asset: Asset) -> Result<bool> {
        Ok(engine::streaming_object_loaded(asset.object()?))
    }

    /// Releases an asset asked for with [`Game::request_asset`]. `false` if VIper held none.
    pub fn release_asset(&self, asset: Asset) -> bool {
        let Ok(object) = asset.object() else { return false };
        let mut st = self.state.borrow_mut();
        let Some(i) = st.models.assets.iter().position(|&o| o == object) else { return false };
        st.models.assets.swap_remove(i);
        engine::release_streaming_object(object);
        true
    }
}

impl Game<'_> {
    pub(crate) fn track_focus(&self, hold_ms: u64, apply: impl FnOnce()) {
        let mut st = self.state.borrow_mut();
        // Keep the focus that was there before ours (the game sets its own at times).
        let before = match st.models.focus.take() {
            Some(f) => f.before,
            None => engine::streaming_focus_state(),
        };
        apply();
        let ours = engine::streaming_focus_state();
        st.models.focus = Some(Focus { until: self.now + hold_ms.min(FOCUS_MAX_MS), ours, before });
    }

    /// Makes the world (map, collision, population) stream around `at` instead of around the
    /// player for at most `hold_ms` (capped at [`FOCUS_MAX_MS`]), e.g. just before a teleport;
    /// VIper then puts back the focus that was there before (the player's, or one the game set),
    /// unless the game changed it meanwhile. `None` puts it back at once.
    ///
    /// Experimental: while the focus is far from the player the area around the player can
    /// stream out; keep it short and clear it as soon as the target area is in.
    pub fn set_streaming_focus(&self, at: Option<Vec3>, hold_ms: u64) -> Result<()> {
        match at {
            Some(p) if !p.is_finite() => return Err(Error::InvalidArgument("position must be finite")),
            Some(p) => {
                self.track_focus(hold_ms, || engine::set_streaming_focus(p, Vec3::new(0.0, 0.0, 0.0)));
                crate::log!("streaming focus at ({:.1}, {:.1}, {:.1}) for {} ms", p.x, p.y, p.z, hold_ms.min(FOCUS_MAX_MS));
            }
            None => {
                if let Some(f) = self.state.borrow_mut().models.focus.take() {
                    f.restore();
                }
            }
        }
        Ok(())
    }

    /// Asks the game to load the collision at `at` (a one-shot request; repeat it while waiting,
    /// e.g. until [`Player::teleport`](crate::Ped::teleport) can find the ground).
    pub fn request_collision_at(&self, at: Vec3) -> Result<()> {
        if !at.is_finite() {
            return Err(Error::InvalidArgument("position must be finite"));
        }
        engine::request_collision_at(at);
        Ok(())
    }
}
