//! `viper.exe`: the whole of VIper for players, in one file.
//!
//! Double-click it: it finds your copy of the game (by its contents, next to itself, in the
//! current folder, the parent folder or their subfolders; otherwise it asks you to pick the
//! `.exe`), writes `<game>.viper` next to it with the built-in mod and its settings (only when
//! that file is missing or out of date; the original is never changed), and runs it with VIctory
//! in this process.
//!
//! Every DLL in the `mods` folder next to the game is linked in (see `viper_patch::mods`); the
//! folder is created with the built-in trainer in it on the first start. Before the game starts,
//! a newer signed VIper release and newer versions of store mods are installed
//! (`viper_patch::update`), unless `viper.toml` says `update = false`.
//!
//! Command line: `viper [<game.exe or patched.exe>] [-- <arguments for the game>]`, plus the
//! `mods`, `store ...` and `update` commands. The game restarts itself by starting this program
//! again with the same arguments, so that form must keep working.
//!
//! On Windows it is a windowed program: double-clicked, it shows a small window with the steps
//! and a progress bar (see `ui`), never a console; its messages go to a log file. The command-line
//! uses print into the console they were started from.

// No console window when double-clicked.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod launch;
#[cfg(windows)]
mod system;
#[cfg(windows)]
mod tuned;
#[cfg(windows)]
mod ui;
#[cfg(windows)]
mod warm;

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::exit;

use viper_patch::{easy, find, inspect};

const HELP: &str = "\
viper: patch your own copy of the game with VIper and run it with VIctory

USAGE:
  viper                         (or double-click it) find the game, patch it, run it
  viper <game.exe>              the same, for this file (or drop the file onto viper.exe)
  viper --no-mods               run your original copy, unmodified
  viper --runtime <victory.exe> run the game with another VIctory build instead of the built-in
                                one (or: runtime = \"<path>\" under [viper] in viper.toml)
  viper patch [<game.exe>]      only make the modded copy (after changing the mods folder)
  viper ... -- <arguments>      pass arguments to the game
  viper --license               licenses, and where the source code is

viper.exe is VIper (LGPL-2.1-or-later) linked with VIctory (GPL-3.0-or-later); as a whole it is
GPL-3.0-or-later. Settings: viper.toml next to the game. Logs: %LOCALAPPDATA%\\VIper\\launcher.log
(starting the game), viper.log next to the game (the mods, once the game runs).
";

/// The AnyXboxX commit whose VIctory is built in (the rev in Cargo.toml).
const AX_REV: &str = "3e258c88205db6dd0a5db30cd65ce326d7aa4b10";

/// `viper --license`: what the GPL asks to go with the program, since it ships as viper.exe alone.
fn license() -> String {
    format!(
        "viper.exe {version}: VIper (LGPL-2.1-or-later) linked with VIctory (GPL-3.0-or-later); as a whole\n\
         it is licensed under the GNU General Public License, version 3 or (at your option) any later\n\
         version, without any warranty. Complete source code:\n\
         \x20 VIper:   https://github.com/viper-community/viper/tree/v{version}\n\
         \x20 VIctory, as AnyXboxX builds it: https://github.com/LooperSalty/AnyXboxX/tree/{AX_REV}\n\
         \x20          (third_party/victory, unmodified; VIctory: https://github.com/Marvisak/VIctory)\n\
         The menu font is DejaVu Sans (license below).\n\n\
         ==== GNU General Public License, version 3 ====\n\n{gpl}\n\
         ==== VIper: GNU Lesser General Public License, version 2.1 ====\n\n{lgpl}\n\
         ==== DejaVu fonts ====\n\n{dejavu}",
        version = env!("CARGO_PKG_VERSION"),
        gpl = include_str!("../LICENSE-GPL-3.0"),
        lgpl = include_str!("../../../LICENSE"),
        dejavu = include_str!("../../viper/menu/DejaVu-LICENSE"),
    )
}

/// Set by VIctory when the game restarts itself through this program.
const RELAUNCH_ENV: &str = "VICTORY_RELAUNCHED_FROM";

/// Internal: `viper --play <exe> [-- <game arguments>]` runs the game with the built-in VIctory in
/// this process. The launcher starts itself this way, so that its window outlives the game and can
/// say why it stopped; VIctory restarts the game with the same arguments.
const PLAY_ARG: &str = "--play";

/// Internal: `viper --warm <game folder>` warms VIctory's shader cache (see `warm`), printing
/// `progress <n>` lines for the launcher.
#[cfg_attr(not(windows), allow(dead_code))]
const WARM_ARG: &str = "--warm";

fn main() {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    // Asked by the updater before it installs this program: can it start and update itself?
    if std::env::args().nth(1).as_deref() == Some(viper_patch::update::SELF_TEST_ARG) {
        match viper_patch::update::self_test(env!("CARGO_PKG_VERSION")) {
            Ok(line) => {
                println!("{line}");
                exit(0)
            }
            Err(e) => {
                eprintln!("self-test failed: {e}");
                exit(1)
            }
        }
    }
    let first = args.first().and_then(|a| a.to_str()).unwrap_or("");
    #[cfg(windows)]
    if first == WARM_ARG {
        let Some(dir) = args.get(1) else {
            exit(2);
        };
        victory_core::logging::init("warn");
        exit(match warm::run(std::path::Path::new(dir)) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("error: {e:#}");
                1
            }
        });
    }
    if first == PLAY_ARG {
        let Some(exe) = args.get(1) else {
            exit(2);
        };
        exit(match play(std::path::Path::new(exe)) {
            Ok(code) => code,
            Err(e) => {
                eprintln!("error: {e}");
                1
            }
        });
    }
    // Command-line uses print into the console they were started from.
    let cli = matches!(first, "mods" | "store" | "update" | "patch")
        || args.iter().any(|a| matches!(a.to_str(), Some("-h" | "--help" | "--license")));
    if cli {
        #[cfg(windows)]
        ui::attach_console();
        if args.iter().any(|a| a == "--license") {
            print!("{}", license());
            exit(0);
        }
        if args.iter().any(|a| matches!(a.to_str(), Some("-h" | "--help"))) {
            print!("{HELP}\n{}", viper_patch::cli::HELP);
            exit(0);
        }
        if first == "patch" {
            exit(patch_only(args.get(1).map(PathBuf::from)));
        }
        // `viper mods`, `viper store ...`, `viper update`.
        let text: Vec<String> = args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
        if let Some(code) = viper_patch::cli::dispatch(&text) {
            exit(code);
        }
    }
    exit(launcher(&args))
}

/// `viper patch [<game.exe>]`: makes the modded copy and stops.
fn patch_only(game: Option<PathBuf>) -> i32 {
    let result = game.map_or_else(find::game, Ok).and_then(|g| easy::ensure_patched(&g));
    match result {
        Ok(p) => {
            println!("modded copy ready: {}", p.display());
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

/// What the launcher does, step by step, as the window (or the console) shows it.
const STEPS: [&str; 5] = [
    "Checking for updates",
    "Finding your game",
    "Adding your mods",
    "Preparing shaders (first start only)",
    "Starting the game",
];
const STEP_UPDATE: usize = 0;
const STEP_FIND: usize = 1;
const STEP_MODS: usize = 2;
const STEP_WARM: usize = 3;
const STEP_START: usize = 4;

/// Where the launcher reports its progress.
trait Report {
    fn step(&self, i: usize);
    fn skip(&self, i: usize);
    fn status(&self, text: &str);
    /// The game is starting in process `pid`.
    #[cfg_attr(not(windows), allow(dead_code))]
    fn started(&self, pid: u32);
    /// Play, or play without mods: offered for a few seconds, then Play.
    fn choose(&self, text: &str, mods_dir: &std::path::Path) -> Choice;
}

/// What the player picked before the game starts.
#[cfg(windows)]
use ui::Choice;
#[cfg(not(windows))]
#[derive(Clone, Copy, PartialEq)]
enum Choice {
    Play,
    #[allow(dead_code)]
    WithoutMods,
}

/// How long the choices stay up before the game starts by itself.
#[cfg_attr(not(windows), allow(dead_code))]
const CHOOSE_SECONDS: u32 = 3;

#[cfg(windows)]
impl Report for ui::Progress {
    fn step(&self, i: usize) {
        ui::Progress::step(self, i);
        println!("== {}", STEPS[i]);
    }
    fn skip(&self, i: usize) {
        ui::Progress::skip(self, i);
    }
    fn status(&self, text: &str) {
        ui::Progress::status(self, text);
        println!("{text}");
    }
    fn started(&self, pid: u32) {
        ui::Progress::ready(self, pid);
    }
    fn choose(&self, text: &str, mods_dir: &std::path::Path) -> Choice {
        let c = ui::Progress::choose(self, text, CHOOSE_SECONDS, mods_dir);
        println!("choice: {c:?}");
        c
    }
}

/// Without a window (other systems): the steps as lines.
#[cfg(not(windows))]
struct Lines;
#[cfg(not(windows))]
impl Report for Lines {
    fn step(&self, i: usize) {
        println!("== {}", STEPS[i]);
    }
    fn skip(&self, _: usize) {}
    fn status(&self, text: &str) {
        println!("{text}");
    }
    fn started(&self, _: u32) {}
    fn choose(&self, _: &str, _: &std::path::Path) -> Choice {
        Choice::Play
    }
}

#[cfg(windows)]
fn launcher(args: &[OsString]) -> i32 {
    let log = ui::log_to_file();
    let since = std::time::SystemTime::now();
    let window = ui::Progress::open("VIper", &STEPS, &log);
    match run(args, &window) {
        // The window closed itself when the game's window came up; the game has ended now.
        Ok(0) => 0,
        Ok(code) => {
            window.fail(system::explain_stop(code, since, &log));
            code
        }
        Err(e) => {
            window.fail(format!("{e}\n\nDetails: {}", log.display()));
            1
        }
    }
}

#[cfg(not(windows))]
fn launcher(args: &[OsString]) -> i32 {
    match run(args, &Lines) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

fn run(args: &[OsString], r: &dyn Report) -> Result<i32, String> {
    let ours: Vec<&OsString> = args.iter().take_while(|a| *a != "--").collect();
    let game_args: Vec<&OsString> = args.iter().skip_while(|a| *a != "--").collect();
    let mut game: Option<PathBuf> = None;
    let mut runtime: Option<PathBuf> = None;
    let mut no_mods = false;
    let mut it = ours.into_iter();
    while let Some(a) = it.next() {
        match a.to_str() {
            Some("--no-mods") => no_mods = true,
            Some("--runtime") => {
                runtime = Some(it.next().ok_or("--runtime needs the path of a victory.exe")?.into());
            }
            Some(s) if s.starts_with('-') => return Err(format!("Unknown option {s}. Run \"viper --help\" for the options.")),
            _ if game.is_some() => return Err("More than one game file was given.".into()),
            _ => game = Some(PathBuf::from(a)),
        }
    }

    if std::env::var_os(RELAUNCH_ENV).is_none() {
        r.step(STEP_UPDATE);
        r.status("Looking for a newer VIper...");
        if let Some(code) = update(args)? {
            return Ok(code);
        }
    } else {
        // The game restarting itself: no update in between.
        r.skip(STEP_UPDATE);
    }

    r.step(STEP_FIND);
    r.status("Looking for your copy of the game...");
    let already_patched = game.as_ref().is_some_and(|p| std::fs::read(p).is_ok_and(|b| inspect(&b).is_ok()));
    let game = match game {
        Some(p) => p,
        None => find::game()?,
    };
    let game = std::path::absolute(&game).unwrap_or(game);
    let game_dir = game.parent().map(PathBuf::from).unwrap_or_default();
    r.status(&format!("Found {}", game.display()));

    // Double-clicked (no options, not a restart): Play / Without mods / Mods folder, then Play.
    if args.is_empty() && std::env::var_os(RELAUNCH_ENV).is_none() {
        #[cfg_attr(not(windows), allow(unused_mut))]
        let mut text = vec![format!("Ready: {}", game.file_name().unwrap_or_default().to_string_lossy())];
        #[cfg(windows)]
        text.push(system::controls());
        if r.choose(&text.join("\n"), &game_dir.join("mods")) == Choice::WithoutMods {
            no_mods = true;
        }
    }

    let exe = if no_mods || already_patched {
        // Without mods, or already the modded copy (how the game names itself when it restarts).
        r.skip(STEP_MODS);
        game
    } else {
        r.step(STEP_MODS);
        r.status("Linking the mods in your mods folder into a copy of the game...\nYour original file is not changed.");
        let patched = easy::ensure_patched(&game)?;
        std::path::absolute(&patched).unwrap_or(patched)
    };

    let runtime = runtime.or_else(|| runtime_setting(&game_dir));
    // The built-in VIctory's shader cache, once (another runtime keeps its own).
    #[cfg(windows)]
    if runtime.is_none() && warm::needed() {
        r.step(STEP_WARM);
        warm_up(&game_dir, r);
    } else {
        r.skip(STEP_WARM);
    }
    #[cfg(not(windows))]
    r.skip(STEP_WARM);

    r.step(STEP_START);
    let mut notes = Vec::new();
    #[cfg(windows)]
    notes.extend(system::preflight(runtime.is_some()));
    notes.push(match &runtime {
        Some(rt) => format!("Starting the game with {}...", rt.display()),
        None => "Starting the game...".into(),
    });
    r.status(&notes.join("\n"));
    println!("running {}", exe.display());

    // The game runs in a process of its own: when it stops, this one is still here to say why.
    let mut cmd = match &runtime {
        Some(rt) => {
            let mut c = std::process::Command::new(rt);
            c.arg("run").arg(&exe).arg("--execute");
            // A VIctory build is a console program: no console window on the player's screen
            // (its output goes to the launcher's log).
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
            }
            c
        }
        None => {
            let me = std::env::current_exe().map_err(|e| format!("cannot find this program: {e}"))?;
            let mut c = std::process::Command::new(me);
            c.arg(PLAY_ARG).arg(&exe);
            c
        }
    };
    cmd.args(game_args).current_dir(&game_dir);
    // VIctory's step-by-step messages fill gigabytes over a session: warnings and errors only,
    // unless the player asks for more (VICTORY_LOG=info).
    if std::env::var_os("VICTORY_LOG").is_none() && std::env::var_os("RUST_LOG").is_none() {
        cmd.env("VICTORY_LOG", "warn");
    }
    #[cfg(windows)]
    if runtime.is_none() {
        tuned::apply(&mut cmd);
    }
    let mut child = cmd.spawn().map_err(|e| match &runtime {
        Some(rt) => format!("Cannot start the runtime {}: {e}", rt.display()),
        None => format!("Cannot start the game: {e}"),
    })?;
    r.started(child.id());
    let status = child.wait().map_err(|e| format!("lost the game's process: {e}"))?;
    // All 32 bits of the Windows process status.
    Ok(status.code().unwrap_or(1))
}

/// `runtime = "<path>"` under `[viper]` in the game folder's viper.toml, if set.
fn runtime_setting(game_dir: &std::path::Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(game_dir.join("viper.toml")).ok()?;
    let (cfg, _) = viper_rt::config::Config::parse(&text);
    let v = cfg.get("viper.runtime")?.trim();
    (!v.is_empty()).then(|| {
        let p = PathBuf::from(v);
        if p.is_absolute() { p } else { game_dir.join(p) }
    })
}

/// Installs a newer signed release (and store mod updates) into the folder of this program.
/// When this program itself was replaced, runs the new one with the same arguments and returns
/// its exit code. A failed check is reported and the installed version runs.
fn update(args: &[OsString]) -> Result<Option<i32>, String> {
    use viper_patch::update::{check_and_apply, Options, Outcome};
    let dir = viper_patch::cli::program_dir();
    let opts = Options {
        ask: viper_patch::prompt::ask,
        ..Options::default()
    };
    match check_and_apply(&dir, &opts) {
        Ok(Outcome::Updated { version, restart: true }) => {
            println!("VIper {version} installed; starting it");
            let exe = std::env::current_exe().map_err(|e| format!("cannot find this program: {e}"))?;
            // The updater set VIPER_NO_UPDATE, so the new program doesn't check again.
            let status = std::process::Command::new(exe)
                .args(args)
                .status()
                .map_err(|e| format!("cannot start the updated VIper: {e}"))?;
            Ok(Some(status.code().unwrap_or(1)))
        }
        Ok(Outcome::Updated { version, restart: false }) => {
            println!("VIper {version} installed");
            Ok(None)
        }
        Ok(Outcome::UpToDate | Outcome::Disabled | Outcome::Skipped) => Ok(None),
        Err(e) => {
            eprintln!("VIper: no update installed: {e}");
            Ok(None)
        }
    }
}

/// Runs `viper --warm` for `game_dir`, showing its progress. A failed warm-up is reported and the
/// game starts anyway (it then translates its shaders while it plays, as without one).
#[cfg(windows)]
fn warm_up(game_dir: &std::path::Path, r: &dyn Report) {
    use std::io::{BufRead, BufReader};
    const NOTE: &str = "The first start translates the game's shaders for your graphics card: \
                        about 5 to 10 minutes, once. Later starts skip this.";
    r.status(NOTE);
    if let Some(free) = system::free_cache_gib() {
        if free < 15 {
            r.status(&format!("Skipped: only {free} GB free for the shader cache (it needs up to 15 GB)."));
            println!("warm-up skipped: {free} GiB free");
            return;
        }
    }
    let started = std::time::Instant::now();
    let me = match std::env::current_exe() {
        Ok(me) => me,
        Err(e) => {
            println!("warm-up skipped: {e}");
            return;
        }
    };
    let child = std::process::Command::new(me)
        .arg(WARM_ARG)
        .arg(game_dir)
        .stdout(std::process::Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => {
            println!("warm-up skipped: {e}");
            return;
        }
    };
    if let Some(out) = child.stdout.take() {
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            println!("{line}");
            if let Some(n) = line.strip_prefix("progress ") {
                let mins = started.elapsed().as_secs() / 60;
                r.status(&format!("{NOTE}\n{n} shaders prepared ({mins} min so far)."));
            }
        }
    }
    match child.wait() {
        Ok(s) if s.success() => println!("warm-up done in {} s", started.elapsed().as_secs()),
        Ok(s) => println!("warm-up stopped (code {:?}); the game translates the rest while it plays", s.code()),
        Err(e) => println!("warm-up lost: {e}"),
    }
}

/// `--play`: the game, with the built-in VIctory, in this process.
#[cfg(windows)]
fn play(exe: &std::path::Path) -> Result<i32, String> {
    // As VIctory's own front end starts (AnyXboxX's build).
    victory_core::heapcount::enable(std::env::var_os("VICTORY_HEAP_COUNT").is_some_and(|v| v == "1"));
    victory_core::logging::init("info");
    launch::run(exe, launch::Unimplemented::Trap, false, true, launch::Console::SeriesX, &|| {})
        .map_err(|e| format!("{e:#}"))?;
    Ok(0)
}

#[cfg(not(windows))]
fn play(_: &std::path::Path) -> Result<i32, String> {
    Err("running the game needs Windows; the patched file is ready".into())
}
