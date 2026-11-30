//! The shader warm-up: translates every shader in the game folder into VIctory's shader cache, and
//! makes the compute pipelines, before the game's first start. Without it the first start
//! translates them while it plays (well under 1 fps for minutes) and can fail while loading.
//! It runs once: a marker in the cache folder records the VIctory build it was made for.
//!
//! Adapted from VIctory's command-line front end as AnyXboxX builds it
//! (`third_party/victory/apps/victory/src/translate.rs`, `warm`, and `shader.rs`, `sources`, at
//! commit 3e258c88205db6dd0a5db30cd65ce326d7aa4b10 of https://github.com/LooperSalty/AnyXboxX),
//! which is Copyright the VIctory and AnyXboxX contributors and licensed GPL-3.0-or-later; so is
//! this file. Changes: it walks one folder, reports progress as `progress <n>` lines for the
//! launcher, and the marker.

use std::borrow::Cow;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use anyhow::Result;
use victory_game::sgd5;
use victory_shader::{native_programs, Container, FourCC, HwStage};

/// Files above this size are skipped (read whole into memory).
const MAX_FILE: u64 = 2 << 30;

/// The build the cache is warm for: the VIctory commit and this program's version.
pub fn build_tag() -> String {
    format!("{} {}", crate::AX_REV, env!("CARGO_PKG_VERSION"))
}

/// The marker that says the warm-up is done for [`build_tag`].
fn marker() -> Result<PathBuf> {
    Ok(victory_core::Config::load()?.cache_subdir("shaders")?.with_file_name("viper-warm.txt"))
}

/// Whether the warm-up is still to do.
pub fn needed() -> bool {
    marker().map_or(true, |m| std::fs::read_to_string(m).map_or(true, |t| t.trim() != build_tag()))
}

/// A shader container in a file: as is, or packed in an SGD5 record.
enum Source<'a> {
    Raw { data: &'a [u8] },
    Packed(sgd5::Record<'a>),
}

impl Source<'_> {
    /// The container bytes; `None` if a packed record is corrupt.
    fn bytes(&self) -> Option<Cow<'_, [u8]>> {
        match self {
            Source::Raw { data } => Some(Cow::Borrowed(data)),
            Source::Packed(r) => r.unpack().map(Cow::Owned),
        }
    }
}

/// The packed records of SGD5 data, and every container stored as is, found by its magic.
fn sources(data: &[u8]) -> Vec<Source<'_>> {
    let mut out: Vec<Source<'_>> = Vec::new();
    if sgd5::is_sgd5(data) {
        out.extend(sgd5::records(data).map(Source::Packed));
    }
    let raw = memchr::memmem::find_iter(data, b"DXBC")
        .filter(|&offset| Container::parse(&data[offset..]).is_ok())
        .map(|offset| Source::Raw { data: &data[offset..] });
    out.extend(raw);
    out
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Warms the cache from every file under `game_dir`, then writes the marker.
pub fn run(game_dir: &Path) -> Result<()> {
    let cfg = victory_core::Config::load()?;
    victory_hle::modules::d3d12x::use_shader_cache(cfg.cache_subdir("shaders")?);
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    let seen = Mutex::new(HashSet::new());
    let [done, refused, made, unmade] = [const { AtomicUsize::new(0) }; 4];
    let started = std::time::Instant::now();
    for entry in walkdir::WalkDir::new(game_dir).into_iter().filter_map(Result::ok) {
        if !entry.file_type().is_file() || entry.metadata().map_or(0, |m| m.len()) > MAX_FILE {
            continue;
        }
        let Ok(data) = std::fs::read(entry.path()) else {
            continue;
        };
        let jobs = sources(&data);
        let next = AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..threads.min(jobs.len()) {
                s.spawn(|| {
                    while let Some(job) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
                        let Some(bytes) = job.bytes() else { continue };
                        let Ok(container) = Container::parse(&bytes) else { continue };
                        // As the title passes it: no more than the container.
                        let Some(total) = bytes.get(0x18..0x1c).and_then(|b| b.try_into().ok()) else { continue };
                        let total = u32::from_le_bytes(total) as usize;
                        let bytes = &bytes[..total.min(bytes.len())];
                        let Some(dxil) = container.part(FourCC::DXIL).map(|p| p.data) else { continue };
                        if !lock(&seen).insert(blake3::hash(bytes)) {
                            continue;
                        }
                        let Ok(programs) = native_programs(dxil) else { continue };
                        let stage = programs.iter().find_map(|p| match p.stage {
                            HwStage::Vs => Some("vertex"),
                            HwStage::Ps => Some("pixel"),
                            HwStage::Ms => Some("mesh"),
                            HwStage::Cs => Some("compute"),
                            _ => None,
                        });
                        let Some(stage) = stage else { continue };
                        let (translated, pipeline) = victory_hle::modules::d3d12x::warm(stage, bytes, stage == "compute");
                        let count = if translated { &done } else { &refused };
                        count.fetch_add(1, Ordering::Relaxed);
                        match pipeline {
                            Some(true) => made.fetch_add(1, Ordering::Relaxed),
                            Some(false) => unmade.fetch_add(1, Ordering::Relaxed),
                            None => 0,
                        };
                        let n = done.load(Ordering::Relaxed) + refused.load(Ordering::Relaxed);
                        if n.is_multiple_of(250) {
                            println!("progress {n}");
                        }
                    }
                });
            }
        });
    }
    victory_hle::modules::d3d12x::save_pipeline_cache();
    println!(
        "warm         {} translated, {} refused; {} compute pipelines, {} refused; {:.0} s",
        done.into_inner(),
        refused.into_inner(),
        made.into_inner(),
        unmade.into_inner(),
        started.elapsed().as_secs_f64()
    );
    std::fs::write(marker()?, build_tag())?;
    Ok(())
}
