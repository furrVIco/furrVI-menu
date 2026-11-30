//! Finds the user's copy of the game: by contents (the supported build's header timestamp, then the
//! full signature check), not by file name. Looks next to the patcher, in the current folder and in
//! their subfolders; if none matches, asks the user to pick the file.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::check_game;
use viper_layout::game::SUPPORTED;

/// Folders to search, without duplicates: the patcher's own folder, the current one, then the
/// patcher's parent (for a zip extracted into a subfolder of the game folder).
fn roots() -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    let here = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf));
    let parent = here.as_deref().and_then(Path::parent).map(Path::to_path_buf);
    for d in here.into_iter().chain(std::env::current_dir().ok()).chain(parent) {
        let d = plain(d.canonicalize().unwrap_or(d));
        // Started from Windows' own folders (a shortcut whose "Start in" is System32): nothing
        // to find there, and thousands of programs to look at.
        // (Windows names its folder `C:\WINDOWS` or `C:\Windows`: compared without case.)
        let windows = std::env::var("SystemRoot").map(|w| w.to_lowercase());
        if windows.is_ok_and(|w| d.to_string_lossy().to_lowercase().starts_with(&w)) {
            continue;
        }
        if !roots.contains(&d) {
            roots.push(d);
        }
    }
    roots
}

/// Without Windows' `\\?\` prefix that `canonicalize` adds (`\\?\C:\Games` → `C:\Games`), so
/// paths read normally and match what the game reports for itself. UNC paths are left alone.
fn plain(p: PathBuf) -> PathBuf {
    match p.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => p,
    }
}

fn is_exe(p: &Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe"))
}

/// The PE header timestamp, from the first few KB only.
fn timestamp(p: &Path) -> Option<u32> {
    let mut head = [0u8; 4096];
    let n = File::open(p).and_then(|mut f| f.read(&mut head)).ok()?;
    let head = &head[..n];
    let lfanew = u32::from_le_bytes(head.get(0x3c..0x40)?.try_into().ok()?) as usize;
    if head.get(..2)? != b"MZ" || head.get(lfanew..lfanew + 4)? != b"PE\0\0" {
        return None;
    }
    Some(u32::from_le_bytes(head.get(lfanew + 8..lfanew + 12)?.try_into().ok()?))
}

/// The `.exe` files in `dir` and its direct subfolders whose header says they are the supported build.
fn candidates(dir: &Path, depth: u32, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            if depth > 0 {
                candidates(&p, depth - 1, out);
            }
        } else if is_exe(&p) && timestamp(&p) == Some(SUPPORTED.timestamp) && !out.contains(&p) {
            out.push(p);
        }
    }
}

/// Full check of one file; `Err` says why it is not usable.
fn check(p: &Path) -> Result<(), String> {
    let bytes = std::fs::read(p).map_err(|e| format!("cannot read {}: {e}", p.display()))?;
    check_game(&bytes, &SUPPORTED)
        .map(drop)
        .map_err(|e| format!("{}: {e}", p.display()))
}

/// The unmodified game in `dir` (not its subfolders), without asking.
pub fn original_in(dir: &Path) -> Option<PathBuf> {
    let mut found = Vec::new();
    candidates(dir, 0, &mut found);
    found.into_iter().find(|p| check(p).is_ok())
}

/// Finds the game, or asks for it. `Err` when there is none and the user picked nothing usable.
pub fn game() -> Result<PathBuf, String> {
    let roots = roots();
    println!("looking for {} in:", SUPPORTED.name);
    for r in &roots {
        println!("  {}", r.display());
    }
    let mut found = Vec::new();
    for r in &roots {
        candidates(r, 1, &mut found);
    }
    for p in &found {
        match check(p) {
            Ok(()) => return Ok(p.clone()),
            // Already patched, or the right build with different bytes: say so and keep looking.
            Err(e) => println!("  skipped {e}"),
        }
    }
    println!("not found here; pick the game executable.");
    let mut start = roots.first().cloned();
    loop {
        let Some(p) = pick(start.as_deref()) else {
            return Err(format!("no game executable chosen (the patcher supports {} only)", SUPPORTED.name));
        };
        if !is_exe(&p) {
            alert(&format!("{} is not an .exe file. Pick the game executable.", p.display()));
        } else {
            match check(&p) {
                Ok(()) => return Ok(p),
                Err(e) => alert(&format!("{e}\n\nThis patcher supports {} only. Pick another file.", SUPPORTED.name)),
            }
        }
        start = p.parent().map(Path::to_path_buf);
    }
}

#[cfg(windows)]
mod win {
    use std::ffi::{c_void, OsStr, OsString};
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::{Path, PathBuf};
    use std::ptr::{null, null_mut};

    #[repr(C)]
    struct OpenFileNameW {
        struct_size: u32,
        owner: *mut c_void,
        instance: *mut c_void,
        filter: *const u16,
        custom_filter: *mut u16,
        max_cust_filter: u32,
        filter_index: u32,
        file: *mut u16,
        max_file: u32,
        file_title: *mut u16,
        max_file_title: u32,
        initial_dir: *const u16,
        title: *const u16,
        flags: u32,
        file_offset: u16,
        file_extension: u16,
        def_ext: *const u16,
        cust_data: isize,
        hook: *const c_void,
        template_name: *const u16,
        reserved_ptr: *mut c_void,
        reserved: u32,
        flags_ex: u32,
    }

    const OFN_HIDEREADONLY: u32 = 0x4;
    const OFN_NOCHANGEDIR: u32 = 0x8;
    const OFN_PATHMUSTEXIST: u32 = 0x800;
    const OFN_FILEMUSTEXIST: u32 = 0x1000;
    const OFN_DONTADDTORECENT: u32 = 0x0200_0000;
    const OFN_EXPLORER: u32 = 0x8_0000;
    const MB_OK_ICONWARNING: u32 = 0x30;

    #[link(name = "comdlg32")]
    extern "system" {
        fn GetOpenFileNameW(ofn: *mut OpenFileNameW) -> i32;
    }
    #[link(name = "user32")]
    extern "system" {
        fn MessageBoxW(owner: *mut c_void, text: *const u16, caption: *const u16, kind: u32) -> i32;
    }
    #[link(name = "ole32")]
    extern "system" {
        fn CoInitializeEx(reserved: *mut c_void, model: u32) -> i32;
    }

    fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
        s.as_ref().encode_wide().chain([0]).collect()
    }

    pub fn pick(start: Option<&Path>) -> Option<PathBuf> {
        // Only .exe files are listed; the file name is checked again by the caller.
        let filter: Vec<u16> = "Game executable (*.exe)\0*.exe\0\0".encode_utf16().collect();
        let title = wide("VIper: pick the game executable");
        let dir = start.map(wide);
        let def_ext = wide("exe");
        let mut file = vec![0u16; 32 * 1024];
        let mut ofn = OpenFileNameW {
            struct_size: std::mem::size_of::<OpenFileNameW>() as u32,
            owner: crate::owner::hwnd(),
            instance: null_mut(),
            filter: filter.as_ptr(),
            custom_filter: null_mut(),
            max_cust_filter: 0,
            filter_index: 1,
            file: file.as_mut_ptr(),
            max_file: file.len() as u32,
            file_title: null_mut(),
            max_file_title: 0,
            initial_dir: dir.as_ref().map_or(null(), |d| d.as_ptr()),
            title: title.as_ptr(),
            flags: OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_HIDEREADONLY | OFN_NOCHANGEDIR | OFN_DONTADDTORECENT,
            file_offset: 0,
            file_extension: 0,
            def_ext: def_ext.as_ptr(),
            cust_data: 0,
            hook: null(),
            template_name: null(),
            reserved_ptr: null_mut(),
            reserved: 0,
            flags_ex: 0,
        };
        unsafe {
            CoInitializeEx(null_mut(), 0x2); // apartment-threaded, as the dialog wants
            if GetOpenFileNameW(&mut ofn) == 0 {
                return None;
            }
        }
        let len = file.iter().position(|&c| c == 0).unwrap_or(file.len());
        Some(OsString::from_wide(&file[..len]).into())
    }

    pub fn alert(text: &str) {
        eprintln!("{text}");
        let (text, caption) = (wide(text), wide("VIper"));
        unsafe { MessageBoxW(crate::owner::hwnd(), text.as_ptr(), caption.as_ptr(), MB_OK_ICONWARNING) };
    }
}

#[cfg(windows)]
use win::{alert, pick};

/// Elsewhere: ask for the path on the console.
#[cfg(not(windows))]
fn pick(_start: Option<&Path>) -> Option<PathBuf> {
    eprint!("path to the game executable (empty to cancel): ");
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).ok()?;
    let line = line.trim().trim_matches('"');
    (!line.is_empty()).then(|| PathBuf::from(line))
}

#[cfg(not(windows))]
fn alert(text: &str) {
    eprintln!("{text}");
}
