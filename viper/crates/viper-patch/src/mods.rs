//! The `mods` folder: every `*.dll` in `<game folder>/mods` is linked into the patched executable.
//!
//! Installing a mod is putting its DLL there (by hand, or with the [store](crate::store)); removing
//! it is deleting it. A mod's settings can sit next to it as `<name>.toml`, embedded with it the way
//! `--config` embeds them for a single mod. Mods are linked in file-name order (case-insensitive),
//! which is also the order they see each hook call in.

use std::path::{Path, PathBuf};

use viper_rt::config::Config;

use crate::{config_text, easy, ModInput};

/// The folder, relative to the game folder.
pub const MODS_DIR: &str = "mods";

/// A mod found in the folder.
#[derive(Debug, Clone)]
pub struct ModFile {
    pub path: PathBuf,
    /// The file name without `.dll`.
    pub name: String,
    pub dll: Vec<u8>,
    /// The settings to embed: `<name>.toml` next to it, or the built-in settings when the DLL is
    /// the built-in mod and has no file of its own. Checked and normalized.
    pub config: String,
}

impl ModFile {
    pub fn input(&self) -> ModInput<'_> {
        ModInput {
            name: self.name.clone(),
            dll: &self.dll,
            config: self.config.clone(),
        }
    }
}

/// `<game folder>/mods`.
pub fn dir(game_dir: &Path) -> PathBuf {
    game_dir.join(MODS_DIR)
}

/// Every mod in `<game_dir>/mods`, in link order. No folder means no mods.
pub fn scan(game_dir: &Path) -> Result<Vec<ModFile>, String> {
    scan_files(game_dir)?.into_iter().map(|p| load(&p)).collect()
}

/// The paths of the mod DLLs in `<game_dir>/mods`, in link order (not in subfolders).
pub fn scan_files(game_dir: &Path) -> Result<Vec<PathBuf>, String> {
    let d = dir(game_dir);
    let rd = match std::fs::read_dir(&d) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("cannot list {}: {e}", d.display())),
    };
    let mut paths: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("dll")))
        .filter(|p| !p.file_name().unwrap_or_default().to_string_lossy().starts_with('.'))
        .collect();
    paths.sort_by_key(|p| p.file_name().unwrap_or_default().to_string_lossy().to_lowercase());
    Ok(paths)
}

fn load(path: &Path) -> Result<ModFile, String> {
    let name = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let dll = std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let sidecar = path.with_extension("toml");
    let cfg = match std::fs::read(&sidecar) {
        Ok(bytes) => {
            let text = String::from_utf8(bytes).map_err(|_| format!("{} is not UTF-8", sidecar.display()))?;
            let mut c = Config::default();
            easy::merge_config(&mut c, &text, &sidecar.display().to_string())?;
            c
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if easy::default_mod() == Some(dll.as_slice()) {
                easy::default_config()?
            } else {
                Config::default()
            }
        }
        Err(e) => return Err(format!("cannot read {}: {e}", sidecar.display())),
    };
    let config = config_text(&cfg).map_err(|e| format!("{}: {e}", sidecar.display()))?;
    Ok(ModFile {
        path: path.to_path_buf(),
        name,
        dll,
        config,
    })
}

/// File name the built-in mod gets in the mods folder.
pub const BUILT_IN_FILE: &str = "viper_trainer.dll";

/// Where the SHA-256 of the built-in mod copy VIper last put in the folder is kept.
const BUILT_IN_STATE: &str = ".built-in.sha256";

/// SHA-256 of the trainers built into released versions of viper.exe (0.1.0 to 0.1.3). Versions
/// before 0.1.2 put the trainer in the folder without recording it in [`BUILT_IN_STATE`]; a copy
/// matching one of these is still VIper's own, untouched, and is updated.
const SHIPPED_BUILT_INS: &[&str] = &[
    "c0c1bf93bd83858118392295b3a13152da94622e1b6706f1c96e0bbe5759ac6e", // 0.1.0
    "27f4269ffbc5ee17a7df6bfd20a98d41c9b9dd64718a04fa6ae924d732bb7945", // 0.1.1
    "085452f1d4b3a56b6b2718961e02520d32dcf380312413b70cc58341a9b8a39b", // 0.1.2
    "c9c8e6a12d30fc265e08cf78e1672bb2a3513b027bc41eb0cc3aafd6fce286ea", // 0.1.3
];

/// Keeps `mods/viper_trainer.dll` the trainer built into this program: creates the folder with it
/// on the first start, and after an update replaces the copy VIper put there earlier, but only
/// while it is untouched (a trainer the player replaced or deleted is left as it is). Returns
/// whether it wrote the file.
pub fn seed(game_dir: &Path) -> Result<bool, String> {
    use crate::signed::sha256_hex;
    let Some(dll) = easy::default_mod() else { return Ok(false) };
    let d = dir(game_dir);
    let file = d.join(BUILT_IN_FILE);
    let state = d.join(BUILT_IN_STATE);
    let now = sha256_hex(dll);
    let write = || -> Result<bool, String> {
        std::fs::create_dir_all(&d).map_err(|e| format!("cannot create {}: {e}", d.display()))?;
        crate::fetch::write_atomic(&file, dll)?;
        crate::fetch::write_atomic(&state, now.as_bytes())?;
        Ok(true)
    };
    if !d.exists() {
        return write();
    }
    let Ok(have) = std::fs::read(&file) else { return Ok(false) }; // deleted by the player
    let have = sha256_hex(&have);
    if have == now {
        if std::fs::read_to_string(&state).map_or(true, |s| s.trim() != now) {
            crate::fetch::write_atomic(&state, now.as_bytes())?;
        }
        return Ok(false);
    }
    let ours = std::fs::read_to_string(&state).is_ok_and(|s| s.trim() == have) || SHIPPED_BUILT_INS.contains(&have.as_str());
    if ours {
        return write();
    }
    Ok(false) // the player's own trainer build
}

/// What to link for the game in `game_dir`: the mods folder (created with the built-in mod in it
/// when missing, see [`seed`]), or, when it holds no mod, the mod built into this patcher with its
/// settings.
pub fn to_link(game_dir: &Path) -> Result<Vec<ModFile>, String> {
    seed(game_dir)?;
    let found = scan(game_dir)?;
    if !found.is_empty() {
        return Ok(found);
    }
    let dll = easy::default_mod().ok_or_else(|| {
        format!(
            "no mod to link: put a mod DLL in {} (this build carries none of its own)",
            dir(game_dir).display()
        )
    })?;
    Ok(vec![ModFile {
        path: PathBuf::from("(built in)"),
        name: BUILT_IN_FILE.trim_end_matches(".dll").into(),
        dll: dll.to_vec(),
        config: config_text(&easy::default_config()?).map_err(|e| e.to_string())?,
    }])
}

#[cfg(test)]
mod tests {

    #[test]
    fn shipped_built_ins_are_sha256_hex() {
        for h in super::SHIPPED_BUILT_INS {
            assert_eq!(h.len(), 64, "{h}");
            assert!(h.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()), "{h}");
        }
    }

    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("viper-mods-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join(MODS_DIR)).unwrap();
        d
    }

    #[test]
    fn scans_dlls_in_name_order_with_settings() {
        let d = tmp("scan");
        let m = dir(&d);
        std::fs::write(m.join("b_mod.DLL"), b"b").unwrap();
        std::fs::write(m.join("A_mod.dll"), b"a").unwrap();
        std::fs::write(m.join("A_mod.toml"), "[keys]\nhello = \"F10\"\n").unwrap();
        std::fs::write(m.join("notes.txt"), b"x").unwrap();
        std::fs::write(m.join(".hidden.dll"), b"x").unwrap();
        let found = scan(&d).unwrap();
        let names: Vec<_> = found.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["A_mod", "b_mod"]);
        assert!(found[0].config.contains("hello"));
        assert_eq!(found[1].dll, b"b");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn bad_settings_are_reported() {
        let d = tmp("bad");
        std::fs::write(dir(&d).join("x.dll"), b"x").unwrap();
        std::fs::write(dir(&d).join("x.toml"), "[keys]\nhello = \"NotAKey\"\n").unwrap();
        assert!(scan(&d).is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn the_built_in_copy_follows_updates_unless_changed() {
        let Some(dll) = easy::default_mod() else { return };
        let d = std::env::temp_dir().join(format!("viper-mods-test-seed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let file = dir(&d).join(BUILT_IN_FILE);
        assert!(seed(&d).unwrap(), "first start creates it");
        assert_eq!(std::fs::read(&file).unwrap(), dll);
        assert!(!seed(&d).unwrap(), "nothing to do");
        // An older built-in copy, recorded as ours: replaced.
        std::fs::write(&file, b"older trainer").unwrap();
        std::fs::write(dir(&d).join(BUILT_IN_STATE), crate::signed::sha256_hex(b"older trainer")).unwrap();
        assert!(seed(&d).unwrap());
        assert_eq!(std::fs::read(&file).unwrap(), dll);
        // The player's own build: kept.
        std::fs::write(&file, b"my trainer").unwrap();
        assert!(!seed(&d).unwrap());
        assert_eq!(std::fs::read(&file).unwrap(), b"my trainer");
        // Deleted: stays deleted.
        std::fs::remove_file(&file).unwrap();
        assert!(!seed(&d).unwrap());
        assert!(!file.exists());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn no_folder_is_no_mods() {
        let d = std::env::temp_dir().join("viper-mods-test-none-at-all");
        assert!(scan(&d).unwrap().is_empty());
    }
}
