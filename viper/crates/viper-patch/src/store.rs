//! The mod store: a signed index of mods, installed into the `mods` folder.
//!
//! The index (`store-v1.toml` + `.sig`, published with each release) lists every mod with
//! its download URL, size and SHA-256, and is signed with the release key, so a mod is only ever
//! installed byte-for-byte as it was listed. Each index carries a `serial`; an index older than
//! one already seen is refused, so nobody can serve a stale index to keep an old mod version in
//! place.
//!
//! What the store installed is recorded in `mods/.store.toml`. Only those files are ever updated or
//! removed by the store: a DLL the user put in `mods` themselves is left alone, and the store
//! refuses to install over it. Settings (`mods/<name>.toml`) are the user's and never touched.
//!
//! The index also lists **revoked** builds (by SHA-256): a mod found to be malicious or badly
//! broken after it was listed. Every time the index is read, a DLL in `mods` that is one of them
//! is moved to `mods/.disabled/` (out of what gets linked) and the reason is shown; the store
//! never installs one.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use viper_layout::ABI_VERSION;

use crate::fetch::write_atomic;
use crate::mods;
use crate::signed::{self, sha256_hex, StoreIndex, StoreMod, MAX_DOC};

/// Where the index is published.
pub const INDEX_FILE: &str = "store-v1.toml";

fn index_url() -> String {
    format!("{}/{INDEX_FILE}", crate::update::source())
}
/// Where revoked mods are moved, inside the mods folder.
pub const DISABLED_DIR: &str = ".disabled";
/// Largest mod accepted.
const MAX_MOD: u64 = 64 << 20;
const STATE_FILE: &str = ".store.toml";

/// A mod the store installed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Installed {
    pub file: String,
    pub version: String,
    pub sha256: String,
}

/// `mods/.store.toml`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    /// The newest index serial seen.
    #[serde(default)]
    pub serial: u64,
    #[serde(default)]
    pub installed: BTreeMap<String, Installed>,
}

fn state_path(dir: &Path) -> PathBuf {
    mods::dir(dir).join(STATE_FILE)
}

impl State {
    pub fn load(dir: &Path) -> Result<Self, String> {
        let p = state_path(dir);
        match std::fs::read_to_string(&p) {
            Ok(t) => toml::from_str(&t).map_err(|e| format!("{}: {e}", p.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("cannot read {}: {e}", p.display())),
        }
    }

    pub fn save(&self, dir: &Path) -> Result<(), String> {
        let text = toml::to_string(self).map_err(|e| e.to_string())?;
        write_atomic(&state_path(dir), text.as_bytes())
    }

    /// Forgets mods whose file the user deleted.
    fn prune(&mut self, dir: &Path) {
        self.installed.retain(|_, i| mods::dir(dir).join(&i.file).exists());
    }
}

/// Downloads and checks the index, and records its serial.
/// Falls back to the on-chain mirrors (see [`crate::registry`]) when `url` can't be reached.
pub fn fetch_index(url: &str, state: &mut State, log: fn(&str)) -> Result<StoreIndex, String> {
    let (doc, sig) = crate::registry::get_signed(url, MAX_DOC, 1024, log)?;
    accept_index(&doc, &sig, &signed::release_keys(), signed::now(), state)
}

/// Checks a downloaded index against `keys`, the time and the serial already seen.
pub fn accept_index(
    doc: &[u8],
    sig: &[u8],
    keys: &[ed25519_dalek::VerifyingKey],
    now: u64,
    state: &mut State,
) -> Result<StoreIndex, String> {
    let index = signed::parse_store(doc, sig, keys, now)?;
    if index.serial < state.serial {
        return Err(format!(
            "the store index is older than one already seen (serial {} < {}); refusing it",
            index.serial, state.serial
        ));
    }
    state.serial = index.serial;
    Ok(index)
}

/// Moves every DLL in `mods` that the index revokes to `mods/.disabled/`, forgetting it if the
/// store installed it. Returns the files disabled.
pub fn disable_revoked(dir: &Path, index: &StoreIndex, state: &mut State, log: fn(&str)) -> Result<Vec<PathBuf>, String> {
    if index.revoked.is_empty() {
        return Ok(Vec::new());
    }
    let mut done = Vec::new();
    for m in mods::scan_files(dir)? {
        let Ok(data) = std::fs::read(&m) else { continue };
        let sha = sha256_hex(&data);
        let Some(r) = index.revoked.iter().find(|r| r.sha256.eq_ignore_ascii_case(&sha)) else {
            continue;
        };
        let name = m.file_name().unwrap_or_default().to_owned();
        let to = mods::dir(dir).join(DISABLED_DIR).join(&name);
        std::fs::create_dir_all(to.parent().unwrap()).map_err(|e| format!("cannot create {}: {e}", to.display()))?;
        let _ = std::fs::remove_file(&to);
        std::fs::rename(&m, &to).map_err(|e| format!("cannot disable {}: {e}", m.display()))?;
        log(&format!(
            "VIper: DISABLED {}: this build was withdrawn from the store ({}). It was moved to {}.",
            name.to_string_lossy(),
            r.reason,
            to.display()
        ));
        state.installed.retain(|_, i| !i.file.eq_ignore_ascii_case(&name.to_string_lossy()));
        done.push(to);
    }
    Ok(done)
}

/// One row of [`list`].
#[derive(Debug, Clone)]
pub struct Listing {
    pub m: StoreMod,
    /// The installed version, if the store installed it.
    pub installed: Option<String>,
    /// Built for this VIper's link ABI.
    pub compatible: bool,
}

/// The index, with what is installed.
pub fn list(dir: &Path) -> Result<Vec<Listing>, String> {
    let mut state = State::load(dir)?;
    state.prune(dir);
    let log: fn(&str) = |l| println!("{l}");
    let index = fetch_index(&index_url(), &mut state, log)?;
    disable_revoked(dir, &index, &mut state, log)?;
    state.save(dir)?;
    Ok(index
        .mods
        .into_iter()
        .map(|m| Listing {
            installed: state.installed.get(&m.id).map(|i| i.version.clone()),
            compatible: m.abi == ABI_VERSION,
            m,
        })
        .collect())
}

/// Whether `m` matches `query` (case-insensitive, in its id, name, author or description).
pub fn matches(m: &StoreMod, query: &str) -> bool {
    let q = query.to_lowercase();
    [&m.id, &m.name, &m.author, &m.description]
        .iter()
        .any(|s| s.to_lowercase().contains(&q))
}

fn download(m: &StoreMod, log: fn(&str)) -> Result<Vec<u8>, String> {
    if m.size > MAX_MOD {
        return Err(format!("{}: {} bytes is more than a mod may be", m.id, m.size));
    }
    crate::registry::get_checked(&m.url, m.size, &m.sha256, log)
}

/// Installs (or updates) mod `id` from the index into `mods/`. Returns the installed version.
pub fn install(dir: &Path, id: &str, log: fn(&str)) -> Result<String, String> {
    let mut state = State::load(dir)?;
    state.prune(dir);
    let index = fetch_index(&index_url(), &mut state, log)?;
    disable_revoked(dir, &index, &mut state, log)?;
    let m = index
        .mods
        .iter()
        .find(|m| m.id == id)
        .ok_or_else(|| format!("the store has no mod `{id}`"))?;
    if index.revoked.iter().any(|r| r.sha256.eq_ignore_ascii_case(&m.sha256)) {
        return Err(format!("{} {} was withdrawn from the store", m.id, m.version));
    }
    install_from(dir, m, &mut state, log)?;
    state.save(dir)?;
    Ok(m.version.clone())
}

/// Installs `m` (already from a checked index) and records it in `state`.
pub fn install_from(dir: &Path, m: &StoreMod, state: &mut State, log: fn(&str)) -> Result<(), String> {
    signed::check_mod_file(&m.file)?;
    if m.abi != ABI_VERSION {
        return Err(format!(
            "{} {} is built for VIper ABI {}, this VIper links ABI {ABI_VERSION}; update VIper or wait for a new build of the mod",
            m.id, m.version, m.abi
        ));
    }
    let dest = mods::dir(dir).join(&m.file);
    if let Ok(have) = std::fs::read(&dest) {
        let ours = state.installed.get(&m.id).is_some_and(|i| i.file.eq_ignore_ascii_case(&m.file));
        let same = sha256_hex(&have).eq_ignore_ascii_case(&m.sha256);
        if !ours && !same {
            return Err(format!(
                "{} already exists and was not installed by the store; move it away to install `{}`",
                dest.display(),
                m.id
            ));
        }
        if same {
            log(&format!("{} {} is already installed", m.name, m.version));
        }
    }
    if !std::fs::read(&dest).is_ok_and(|h| sha256_hex(&h).eq_ignore_ascii_case(&m.sha256)) {
        log(&format!("downloading {} {} ({} KiB)", m.name, m.version, m.size.div_ceil(1024)));
        let data = download(m, log)?;
        write_atomic(&dest, &data)?;
        log(&format!("installed {} {} as {}", m.name, m.version, dest.display()));
    }
    // A file renamed between versions: remove the old one.
    if let Some(prev) = state.installed.get(&m.id) {
        if !prev.file.eq_ignore_ascii_case(&m.file) {
            let _ = std::fs::remove_file(mods::dir(dir).join(&prev.file));
        }
    }
    state.installed.insert(
        m.id.clone(),
        Installed {
            file: m.file.clone(),
            version: m.version.clone(),
            sha256: m.sha256.clone(),
        },
    );
    Ok(())
}

/// Removes mod `id`, if the store installed it. Its settings file stays.
pub fn remove(dir: &Path, id: &str) -> Result<PathBuf, String> {
    let mut state = State::load(dir)?;
    let i = state
        .installed
        .remove(id)
        .ok_or_else(|| format!("`{id}` was not installed from the store (delete its DLL from the mods folder by hand)"))?;
    let p = mods::dir(dir).join(&i.file);
    match std::fs::remove_file(&p) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("cannot delete {}: {e}", p.display())),
    }
    state.save(dir)?;
    Ok(p)
}

/// Updates every mod the store installed to the index's version, when that is newer and built for
/// this VIper. A mod whose file was changed since it was installed is left alone. Returns the ids
/// updated.
pub fn upgrade_all(dir: &Path, log: fn(&str)) -> Result<Vec<String>, String> {
    let mut state = State::load(dir)?;
    state.prune(dir);
    if state.installed.is_empty() && mods::scan_files(dir)?.is_empty() {
        return Ok(Vec::new());
    }
    // Read even with no store mods installed: revocations apply to every DLL in the folder.
    let index = match fetch_index(&index_url(), &mut state, log) {
        Ok(i) => i,
        // No index published yet: nothing to update or revoke.
        Err(e) if crate::fetch::is_not_found(&e) => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    disable_revoked(dir, &index, &mut state, log)?;
    let mut done = Vec::new();
    for (id, inst) in state.installed.clone() {
        let Some(m) = index.mods.iter().find(|m| m.id == id) else {
            continue;
        };
        if !signed::is_newer(&m.version, &inst.version) {
            continue;
        }
        if m.abi != ABI_VERSION {
            log(&format!("{id} {} needs a newer VIper; keeping {}", m.version, inst.version));
            continue;
        }
        if index.revoked.iter().any(|r| r.sha256.eq_ignore_ascii_case(&m.sha256)) {
            continue;
        }
        let have = std::fs::read(mods::dir(dir).join(&inst.file))
            .map(|b| sha256_hex(&b))
            .unwrap_or_default();
        if !have.eq_ignore_ascii_case(&inst.sha256) {
            log(&format!("{id}: its file was changed since it was installed; not updating it"));
            continue;
        }
        match install_from(dir, m, &mut state, log) {
            Ok(()) => done.push(id),
            Err(e) => log(&format!("{id}: {e}")),
        }
    }
    state.save(dir)?;
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    fn key() -> SigningKey {
        SigningKey::from_bytes(&[9u8; 32])
    }

    const NOW: u64 = 1_800_000_000;

    fn index(serial: u64) -> (String, String) {
        let doc = format!("kind = \"viper-store\"\nformat = 1\nexpires = 1900000000\nserial = {serial}\n");
        let sig = signed::hex(&key().sign(doc.as_bytes()).to_bytes());
        (doc, sig)
    }

    #[test]
    fn older_index_is_refused() {
        let mut st = State::default();
        let (d, s) = index(5);
        accept_index(d.as_bytes(), s.as_bytes(), &[key().verifying_key()], NOW, &mut st).unwrap();
        assert_eq!(st.serial, 5);
        let (d, s) = index(4);
        assert!(accept_index(d.as_bytes(), s.as_bytes(), &[key().verifying_key()], NOW, &mut st).is_err());
        let (d, s) = index(5);
        assert!(accept_index(d.as_bytes(), s.as_bytes(), &[key().verifying_key()], NOW, &mut st).is_ok());
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("viper-store-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(mods::dir(&d)).unwrap();
        d
    }

    fn listed(file: &str, data: &[u8]) -> StoreMod {
        StoreMod {
            id: "coords".into(),
            name: "Coords".into(),
            version: "0.1.0".into(),
            author: "a".into(),
            description: "d".into(),
            file: file.into(),
            url: "https://example.invalid/x.dll".into(),
            sha256: sha256_hex(data),
            size: data.len() as u64,
            abi: ABI_VERSION,
            source: String::new(),
            license: String::new(),
        }
    }

    #[test]
    fn never_installs_over_a_users_own_dll() {
        let d = tmp("own");
        std::fs::write(mods::dir(&d).join("viper_coords.dll"), b"the user's build").unwrap();
        let mut st = State::default();
        let e = install_from(&d, &listed("viper_coords.dll", b"store build"), &mut st, |_| {}).unwrap_err();
        assert!(e.contains("not installed by the store"), "{e}");
        assert_eq!(std::fs::read(mods::dir(&d).join("viper_coords.dll")).unwrap(), b"the user's build");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn an_identical_file_is_adopted_and_removable() {
        let d = tmp("same");
        std::fs::write(mods::dir(&d).join("viper_coords.dll"), b"store build").unwrap();
        let mut st = State::default();
        install_from(&d, &listed("viper_coords.dll", b"store build"), &mut st, |_| {}).unwrap();
        st.save(&d).unwrap();
        assert_eq!(State::load(&d).unwrap().installed["coords"].version, "0.1.0");
        remove(&d, "coords").unwrap();
        assert!(!mods::dir(&d).join("viper_coords.dll").exists());
        assert!(remove(&d, "coords").is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn revoked_builds_are_disabled() {
        let d = tmp("revoked");
        std::fs::write(mods::dir(&d).join("bad.dll"), b"malicious").unwrap();
        std::fs::write(mods::dir(&d).join("good.dll"), b"fine").unwrap();
        let mut st = State::default();
        st.installed.insert(
            "bad".into(),
            Installed {
                file: "bad.dll".into(),
                version: "1.0.0".into(),
                sha256: sha256_hex(b"malicious"),
            },
        );
        let index = StoreIndex {
            kind: signed::KIND_STORE.into(),
            format: signed::FORMAT,
            expires: u64::MAX,
            serial: 1,
            mods: Vec::new(),
            revoked: vec![signed::Revoked {
                sha256: sha256_hex(b"malicious"),
                reason: "steals saves".into(),
            }],
        };
        let off = disable_revoked(&d, &index, &mut st, |_| {}).unwrap();
        assert_eq!(off.len(), 1);
        assert!(!mods::dir(&d).join("bad.dll").exists());
        assert!(mods::dir(&d).join(DISABLED_DIR).join("bad.dll").exists());
        assert!(mods::dir(&d).join("good.dll").exists());
        assert!(st.installed.is_empty());
        let names: Vec<_> = mods::scan(&d).unwrap().into_iter().map(|m| m.name).collect();
        assert_eq!(names, ["good"], "a disabled mod is not linked");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn wrong_abi_is_refused() {
        let d = tmp("abi");
        let mut m = listed("viper_coords.dll", b"x");
        m.abi = ABI_VERSION + 1;
        assert!(install_from(&d, &m, &mut State::default(), |_| {}).is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
