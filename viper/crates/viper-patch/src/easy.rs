//! The no-options path: the mod and settings built into this patcher, the default output name, and
//! "make sure there is an up-to-date patched copy next to the game" for launchers.

use std::path::{Path, PathBuf};

use viper_layout::game::SUPPORTED;
use viper_rt::config::Config;

use crate::{inspect, patch_mods};

/// The mod built into this patcher (the example trainer, when it was built first).
#[cfg(viper_default_mod)]
pub fn default_mod() -> Option<&'static [u8]> {
    Some(include_bytes!(env!("VIPER_DEFAULT_MOD_PATH")))
}
#[cfg(not(viper_default_mod))]
pub fn default_mod() -> Option<&'static [u8]> {
    None
}

#[cfg(viper_default_config)]
const DEFAULT_CONFIG: Option<&str> = Some(include_str!(env!("VIPER_DEFAULT_CONFIG_PATH")));
#[cfg(not(viper_default_config))]
const DEFAULT_CONFIG: Option<&str> = None;

/// Parses `text` (from `from`, for messages) into `cfg`.
pub fn merge_config(cfg: &mut Config, text: &str, from: &str) -> Result<(), String> {
    let (c, problems) = Config::parse(text);
    if let Some(p0) = problems.first() {
        return Err(format!("{from}: {p0}"));
    }
    cfg.merge(c);
    Ok(())
}

/// The settings that go with the built-in mod (its hotkeys and so on).
pub fn default_config() -> Result<Config, String> {
    let mut c = Config::default();
    if let Some(text) = DEFAULT_CONFIG {
        merge_config(&mut c, text, "built-in settings")?;
    }
    Ok(c)
}

/// `<dir>/<stem>.viper` next to the game. Not an `.exe`: the copy only runs inside VIctory, and
/// Windows would answer a double-click on an `.exe` with "missing DLL" messages for the console
/// parts VIctory provides.
pub fn default_out(input: &Path) -> PathBuf {
    let stem = input.file_stem().map_or("game".into(), |s| s.to_string_lossy());
    input.with_file_name(format!("{stem}.viper"))
}

/// Where VIper 0.1.0 wrote the copy (`<stem>_viper.exe`); removed when VIper wrote it.
fn old_out(input: &Path) -> PathBuf {
    let stem = input.file_stem().map_or("game".into(), |s| s.to_string_lossy());
    input.with_file_name(format!("{stem}_viper.exe"))
}

/// Patches `game` with every mod in the `mods` folder next to it (or, when it holds none, the
/// built-in mod and settings; see [`crate::mods::to_link`]) into [`default_out`], unless an
/// identical file is already there, so adding or removing a mod is picked up on the next start.
/// Returns the patched file. Never replaces a file this patcher did not write.
pub fn ensure_patched(game: &Path) -> Result<PathBuf, String> {
    let mods = crate::mods::to_link(game.parent().unwrap_or(Path::new(".")))?;
    let inputs: Vec<_> = mods.iter().map(crate::mods::ModFile::input).collect();
    let exe = std::fs::read(game).map_err(|e| format!("cannot read {}: {e}", game.display()))?;
    let (bytes, _) = patch_mods(&exe, &inputs, &SUPPORTED).map_err(|e| format!("{}: {e}", game.display()))?;
    drop(exe);
    let out = default_out(game);
    let old = old_out(game);
    if std::fs::read(&old).is_ok_and(|b| inspect(&b).is_ok()) {
        let _ = std::fs::remove_file(&old);
    }
    match std::fs::read(&out) {
        Ok(old) if old == bytes => return Ok(out),
        Ok(old) if inspect(&old).is_err() => return Err(format!("{} exists and was not written by VIper; move it away", out.display())),
        _ => {}
    }
    // Write beside it, then replace, so a failed write never leaves half a game.
    let tmp = out.with_extension("viper.tmp");
    std::fs::write(&tmp, &bytes).map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &out).map_err(|e| format!("cannot write {}: {e}", out.display()))?;
    Ok(out)
}

/// For a modded copy started without `viper.exe` (the launcher gate): finds the unmodified game in
/// the same folder and remakes `running` from it and the mods folder, as [`ensure_patched`] does.
/// `Ok(false)`: already up to date. Only replaces a file this patcher wrote.
pub fn refresh_copy(running: &Path) -> Result<bool, String> {
    let dir = running.parent().unwrap_or(Path::new("."));
    let game = crate::find::original_in(dir).ok_or_else(|| format!("no unmodified copy of the game in {}", dir.display()))?;
    let before = std::fs::read(running).ok();
    if before.as_deref().is_some_and(|b| inspect(b).is_err()) {
        return Err(format!("{} was not written by VIper", running.display()));
    }
    let same_file = |a: &Path, b: &Path| a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy());
    if same_file(&default_out(&game), running) {
        ensure_patched(&game)?;
    } else {
        let mods = crate::mods::to_link(dir)?;
        let inputs: Vec<_> = mods.iter().map(crate::mods::ModFile::input).collect();
        let exe = std::fs::read(&game).map_err(|e| format!("cannot read {}: {e}", game.display()))?;
        let (bytes, _) = patch_mods(&exe, &inputs, &SUPPORTED).map_err(|e| format!("{}: {e}", game.display()))?;
        if before.as_deref() != Some(&bytes[..]) {
            let tmp = running.with_extension("viper.tmp");
            std::fs::write(&tmp, &bytes).map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
            std::fs::rename(&tmp, running).map_err(|e| format!("cannot write {}: {e}", running.display()))?;
        }
    }
    Ok(std::fs::read(running).ok() != before)
}
