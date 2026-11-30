use std::path::PathBuf;
use std::process::exit;
use std::sync::atomic::{AtomicBool, Ordering};

use viper_layout::game::SUPPORTED;
use viper_patch::easy::{default_config, default_mod, default_out, merge_config};
use viper_patch::{check_game, config_text, find, inspect, patch, resolve_imports};
use viper_rt::config::Config;

const HELP: &str = "\
viper-patch: link a VIper mod into your own copy of the game executable

USAGE:
  viper-patch                        (or double-click it) find the game and patch it
  viper-patch [<game.exe>] [-o <out.exe>] [--mod <mod.dll>] [--config <viper.toml>] [--set KEY=VALUE]...
  viper-patch --info <game.exe or patched.exe>

Supports Xbox Series game_scarlett_master.exe 1.0.2.1. The input file is never modified.

Without <game.exe>, the patcher looks for the supported build (by its contents, whatever the file
is called) next to itself, in the current folder, in its parent folder and in their subfolders; if
it finds none, it asks you to pick the file. You can also drop the game executable onto viper-patch.exe.

OPTIONS:
  -o, --out FILE       Where to write the patched executable. Default: <game>.viper next to
                       the game
  --mod DLL            The mod to link in (a cdylib built with the viper SDK for
                       x86_64-pc-windows-msvc). Default: the example trainer, if this
                       patcher was built with it
  --config FILE        Embed settings from a viper.toml file. Default: the example trainer's
                       settings (its hotkeys), when the built-in mod is used
  --set KEY=VALUE      Embed one setting, e.g. --set keys.spawn_vehicle=Ctrl+F5
                       (applied after --config)
  --info FILE          For an original executable: check it is the supported build.
                       For a patched one: show what it carries

At run time, a viper.toml next to the game (if the loader lets the game read it) overrides the
embedded settings. VIper logs to viper.log there.
";

/// Set when started without arguments (double-clicked): keep the window open at the end.
static PAUSE: AtomicBool = AtomicBool::new(false);

fn pause() {
    if PAUSE.load(Ordering::Relaxed) {
        eprint!("\nPress Enter to close.");
        let _ = std::io::stdin().read_line(&mut String::new());
    }
}

fn fail(m: impl std::fmt::Display) -> ! {
    eprintln!("error: {m}");
    pause();
    exit(1)
}

fn usage(m: impl std::fmt::Display) -> ! {
    eprintln!("error: {m}\n\n{HELP}");
    pause();
    exit(2)
}

fn read(p: &PathBuf) -> Vec<u8> {
    std::fs::read(p).unwrap_or_else(|e| fail(format!("cannot read {}: {e}", p.display())))
}

fn info(path: &PathBuf) {
    let exe = read(path);
    match inspect(&exe) {
        Ok(i) => {
            println!("{}: patched with VIper", path.display());
            println!("  game timestamp  {:#010x}", i.game_timestamp);
            println!(
                "  .viper section  RVA {:#x}; mod image at {:#x}, {:#x} bytes",
                i.section_rva, i.mod_rva, i.mod_size
            );
            println!(
                "  hook resumes at RVA {:#x} (VIper hooks the game's cheat-input handler)",
                i.hook_resume
            );
            println!("  imports         {} borrowed from the game", i.imports.len());
            for (name, slot) in &i.imports {
                println!("    {name:<60} slot RVA {slot:#x}");
            }
            if i.config.is_empty() {
                println!("  config          (none embedded)");
            } else {
                println!("  config:");
                for l in i.config.lines() {
                    println!("    {l}");
                }
            }
        }
        Err(_) => {
            let pe = check_game(&exe, &SUPPORTED).unwrap_or_else(|e| fail(format!("{}: {e}", path.display())));
            let imports = resolve_imports(&pe, &exe).unwrap_or_else(|e| fail(e));
            println!(
                "{}: {} (all {} signatures match, {} imports found)",
                path.display(),
                SUPPORTED.name,
                SUPPORTED.sites.iter().filter(|s| s.is_known()).count(),
                imports.len()
            );
            println!(
                "  hook: {} at RVA {:#x}",
                SUPPORTED.input_dispatch.site.name, SUPPORTED.input_dispatch.site.rva
            );
            let pending: Vec<&str> = std::iter::once(&SUPPORTED.input_dispatch.site)
                .chain(SUPPORTED.sites)
                .filter(|s| !s.is_known())
                .map(|s| s.name)
                .collect();
            if !pending.is_empty() {
                println!("  not identified yet in this build: {}", pending.join(", "));
            }
        }
    }
}

fn main() {
    let all: Vec<String> = std::env::args().skip(1).collect();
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
    if let Some(code) = viper_patch::cli::dispatch(&all) {
        exit(code);
    }
    PAUSE.store(std::env::args_os().len() == 1, Ordering::Relaxed);
    run();
    pause();
}

fn run() {
    let mut args = std::env::args().skip(1);
    let (mut input, mut out, mut mod_path, mut info_path): (Option<PathBuf>, Option<PathBuf>, Option<PathBuf>, Option<PathBuf>) =
        (None, None, None, None);
    let mut cfg = Config::default();
    let mut has_config = false;
    let mut sets: Vec<(String, String)> = Vec::new();
    while let Some(a) = args.next() {
        let mut val = |n: &str| args.next().unwrap_or_else(|| usage(format!("{n} needs a value")));
        match a.as_str() {
            "-h" | "--help" => {
                print!("{HELP}\n{}", viper_patch::cli::HELP);
                return;
            }
            "-o" | "--out" => out = Some(val("--out").into()),
            "--mod" => mod_path = Some(val("--mod").into()),
            "--info" => info_path = Some(val("--info").into()),
            "--config" => {
                let p = PathBuf::from(val("--config"));
                let text = String::from_utf8(read(&p)).unwrap_or_else(|_| fail(format!("{} is not UTF-8", p.display())));
                merge_config(&mut cfg, &text, &p.display().to_string()).unwrap_or_else(|e| fail(e));
                has_config = true;
            }
            "--set" => {
                let kv = val("--set");
                let (k, v) = kv.split_once('=').unwrap_or_else(|| usage("--set takes KEY=VALUE"));
                sets.push((k.trim().into(), v.trim().into()));
            }
            s if s.starts_with('-') => usage(format!("unknown option {s}")),
            _ if input.is_none() => input = Some(a.into()),
            _ => usage("more than one input file"),
        }
    }
    if let Some(p) = info_path {
        info(&p);
        return;
    }
    let input = input.unwrap_or_else(|| match find::game() {
        Ok(p) => {
            println!("found the game: {}", p.display());
            p
        }
        Err(e) => fail(e),
    });
    let out = match out {
        Some(o) => o,
        None => {
            let o = default_out(&input);
            // Only replace a file this patcher wrote.
            if o.exists() && std::fs::read(&o).map_or(true, |b| inspect(&b).is_err()) {
                fail(format!(
                    "{} already exists and is not a VIper-patched executable; pass -o",
                    o.display()
                ));
            }
            o
        }
    };
    if out.canonicalize().ok().is_some_and(|o| Some(o) == input.canonicalize().ok()) {
        fail("the output would overwrite the input; write to a new file");
    }
    if !has_config && mod_path.is_none() {
        let mut c = default_config().unwrap_or_else(|e| fail(e));
        c.merge(cfg);
        cfg = c;
    }
    for (k, v) in sets {
        let key = if k.contains('.') { k } else { format!("viper.{k}") };
        cfg.set(&key, &v);
    }
    let config = config_text(&cfg).unwrap_or_else(|e| fail(e));
    let exe = read(&input);
    let dll = match &mod_path {
        Some(p) => read(p),
        None => default_mod()
            .map(<[u8]>::to_vec)
            .unwrap_or_else(|| usage("no --mod given and no default mod built into this patcher")),
    };
    let (bytes, r) = patch(&exe, &dll, &config, &SUPPORTED).unwrap_or_else(|e| fail(e));
    std::fs::write(&out, &bytes).unwrap_or_else(|e| fail(format!("cannot write {}: {e}", out.display())));
    println!(
        "wrote {} ({} bytes): run this one instead of the original",
        out.display(),
        bytes.len()
    );
    println!(
        "  mod: {}",
        mod_path
            .as_ref()
            .map_or("built-in example trainer".into(), |p| p.display().to_string())
    );
    println!(
        "  .viper section at RVA {:#x} ({:#x} bytes; mod image {:#x})",
        r.section_rva, r.section_size, r.mod_size
    );
    println!(
        "  hook: {} (RVA {:#x}) -> hook entry {:#x}, resuming at {:#x}",
        SUPPORTED.input_dispatch.site.name, r.hook_site, r.hook_entry, r.hook_resume
    );
    if let Some(t) = r.trampoline {
        println!(
            "  trampoline at {:#x}: {} relocated bytes{}",
            t.rva,
            t.relocated,
            if t.unwind { ", with the function's unwind data" } else { "" }
        );
    }
    println!(
        "  {} imports borrowed, {} relocations and {} unwind entries added",
        r.imports.len(),
        r.relocs_added,
        r.unwind_entries_added
    );
}
