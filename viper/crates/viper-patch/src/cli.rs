//! The `mods`, `store` and `update` commands, shared by `viper.exe` and `viper-patch`.
//!
//! ```text
//! mods                       list the mods in the mods folder, in link order
//! store list                 every mod in the store
//! store search <words>       mods whose name, id, author or description match
//! store info <id>            one mod in detail
//! store install <id>...      download into the mods folder (checked against the signed index)
//! store remove <id>...       delete a mod the store installed
//! store upgrade              update every mod the store installed
//! update                     install a newer signed VIper release, if there is one
//! ```
//!
//! They work on the VIper folder: the folder of the running program (the game folder), or the one
//! given with `--dir`.

use std::path::{Path, PathBuf};

use crate::{mods, store, update};

pub const HELP: &str = "\
MODS (every .dll in the mods folder next to the game is linked into the game; delete it to remove it):
  mods                       list the mods in the mods folder
  store list                 list the mods in the VIper mod store
  store search WORDS         find mods in the store
  store info ID              show one mod
  store install ID...        download mods into the mods folder
  store remove ID...         delete mods the store installed
  store upgrade              update the mods the store installed
  update                     install the newest VIper release (signed; checked before every start
                             unless viper.toml says `update = false`)
  --dir DIR                  the game folder, if not this program's
";

/// The folder of the running program.
pub fn program_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Runs a command if `args` starts with one. `None`: not one of these commands. `Some(code)`:
/// done, with this exit code.
pub fn dispatch(args: &[String]) -> Option<i32> {
    let cmd = args.first()?.as_str();
    if !matches!(cmd, "mods" | "store" | "update") {
        return None;
    }
    let mut rest: Vec<&str> = Vec::new();
    let mut dir = None;
    let mut it = args[1..].iter();
    while let Some(a) = it.next() {
        if a == "--dir" {
            match it.next() {
                Some(d) => dir = Some(PathBuf::from(d)),
                None => return Some(fail("--dir needs a folder")),
            }
        } else {
            rest.push(a);
        }
    }
    let dir = dir.unwrap_or_else(program_dir);
    let r = match cmd {
        "mods" => list_mods(&dir),
        "update" => run_update(&dir),
        _ => run_store(&dir, &rest),
    };
    Some(match r {
        Ok(()) => 0,
        Err(e) => fail(&e),
    })
}

fn fail(m: &str) -> i32 {
    eprintln!("error: {m}");
    1
}

fn list_mods(dir: &Path) -> Result<(), String> {
    let found = mods::scan(dir)?;
    let state = store::State::load(dir).unwrap_or_default();
    if found.is_empty() {
        println!("no mods in {} (the built-in trainer is used)", mods::dir(dir).display());
        return Ok(());
    }
    println!("mods in {}, in link order:", mods::dir(dir).display());
    for m in found {
        let file = m.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let from = state
            .installed
            .iter()
            .find(|(_, i)| i.file.eq_ignore_ascii_case(&file))
            .map_or(String::new(), |(id, i)| format!("  (store: {id} {})", i.version));
        let settings = if m.config.is_empty() { "" } else { "  + settings" };
        println!("  {file:<32} {:>7} KiB{settings}{from}", m.dll.len().div_ceil(1024));
    }
    Ok(())
}

fn run_update(dir: &Path) -> Result<(), String> {
    // Asked for explicitly: ignore `update = false` and an inherited VIPER_NO_UPDATE.
    std::env::remove_var(update::NO_UPDATE_ENV);
    let opts = update::Options::default();
    println!("this computer's A/B test group: {:04x}", update::ab_group(dir));
    match update::check_and_apply_forced(dir, &opts)? {
        update::Outcome::Updated { version, .. } => println!("updated to VIper {version}"),
        update::Outcome::UpToDate => println!("VIper {} is the newest release", opts.current_version),
        update::Outcome::Disabled => println!("updates are turned off"),
        update::Outcome::Skipped => println!("update skipped"),
    }
    Ok(())
}

fn run_store(dir: &Path, args: &[&str]) -> Result<(), String> {
    let log: fn(&str) = |l| println!("{l}");
    match args {
        [] | ["list"] => show(&store::list(dir)?, None),
        ["search", words @ ..] if !words.is_empty() => {
            let q = words.join(" ");
            show(&store::list(dir)?, Some(&q))
        }
        ["info", id] => {
            let all = store::list(dir)?;
            let l = all
                .iter()
                .find(|l| l.m.id == *id)
                .ok_or_else(|| format!("the store has no mod `{id}`"))?;
            let m = &l.m;
            println!("{} ({}) {} by {}", m.name, m.id, m.version, m.author);
            println!("  {}", m.description);
            println!("  file     mods/{} ({} KiB, sha256 {})", m.file, m.size.div_ceil(1024), m.sha256);
            if !m.source.is_empty() {
                println!("  source   {}", m.source);
            }
            if !m.license.is_empty() {
                println!("  license  {}", m.license);
            }
            println!(
                "  status   {}{}",
                l.installed
                    .as_deref()
                    .map_or("not installed".into(), |v| format!("installed ({v})")),
                if l.compatible { "" } else { "; built for another VIper version" }
            );
            Ok(())
        }
        ["install", ids @ ..] if !ids.is_empty() => {
            for id in ids {
                store::install(dir, id, log)?;
            }
            println!("the game picks up the change the next time VIper starts it");
            Ok(())
        }
        ["remove", ids @ ..] if !ids.is_empty() => {
            for id in ids {
                let p = store::remove(dir, id)?;
                println!("removed {id} ({})", p.display());
            }
            Ok(())
        }
        ["upgrade"] => {
            let done = store::upgrade_all(dir, log)?;
            if done.is_empty() {
                println!("store mods are up to date");
            }
            Ok(())
        }
        _ => Err(format!("unknown store command\n\n{HELP}")),
    }
}

fn show(all: &[store::Listing], query: Option<&str>) -> Result<(), String> {
    let rows: Vec<_> = all.iter().filter(|l| query.is_none_or(|q| store::matches(&l.m, q))).collect();
    if rows.is_empty() {
        println!("{}", if query.is_some() { "no mod matches" } else { "the store is empty" });
        return Ok(());
    }
    for l in rows {
        let status = match (&l.installed, l.compatible) {
            (_, false) => " [needs another VIper version]".to_string(),
            (Some(v), _) if v != &l.m.version => format!(" [installed {v}, update available]"),
            (Some(_), _) => " [installed]".to_string(),
            (None, _) => String::new(),
        };
        println!("{:<20} {:<10} {}{status}", l.m.id, l.m.version, l.m.name);
        println!("{:<20} {}", "", l.m.description);
    }
    println!("\ninstall one with: store install <id>");
    Ok(())
}
