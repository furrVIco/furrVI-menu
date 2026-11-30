//! The VIctory settings the game starts with: AnyXboxX's launcher set (`tools/lancer_victory.ps1`
//! at the pinned commit), measured there at about 14 fps in the world against about 5 without,
//! on a 16 GB card. The card-memory sizes are scaled down for smaller cards, as its notes advise.
//! A setting already in the environment wins, so any of them can be changed per start.

use std::process::Command;

/// AnyXboxX's set (its comments abridged).
const SET: &[(&str, &str)] = &[
    // Discord status stays off; the ocean's height maps come back to the game's CPU (boats float).
    ("VICTORY_DISCORD", "0"),
    ("VICTORY_OCEAN_READBACK", "1"),
    ("VICTORY_CARD_WINDOWS_MB", "1536"), // draw data on the card (sized for 16 GB; scaled below)
    ("VICTORY_BAKE_TEXTURES_MS", "10000"),
    ("VICTORY_EARLY_TEXTURES_MS", "40"),
    ("VICTORY_WIDE_MERGE", "1"),
    ("VICTORY_RELAY_OWN_QUEUE", "1"),
    ("VICTORY_UNDER_WRITES_WORDS", "1"),
    ("VICTORY_UNDER_WRITES_RUNS", "100000"),
    ("VICTORY_UNDER_WRITES_MASKS", "1"),
    ("VICTORY_RELAY", "2"),
    ("VICTORY_WIDE_REFRESH", "1"),
    ("VICTORY_ASK_ONCE", "1"),
    ("VICTORY_TEXTURE_NO_WAIT", "1"),
    ("VICTORY_CARD_REHASH_RUNS", "1"),
    ("VICTORY_JOIN_COPIES", "1"),
    ("VICTORY_D3D12_BACKGROUND", "0"),
    ("VICTORY_LATE_WAIT_LISTS", "1024"),
    ("VICTORY_WINDOW_TAILS", "1"),
    ("VICTORY_TEXTURE_STAGE_MB", "512"),
    ("VICTORY_CARD_BUFFERS_MIN_KB", "64"),
    ("VICTORY_ASK_QUIET", "8"),
    ("VICTORY_COPY_CHANGED", "1"),
    ("VICTORY_QUIET_BACK", "1"),
    ("VICTORY_LIST_POOL_MOST", "2048"),
    ("VICTORY_LIST_POOL_MB", "512"),
    ("VICTORY_WIDE_THREADS", "12"),
    ("VICTORY_UNDER_WRITES_MASKS_LEAST", "1"),
    ("VICTORY_INDIRECT_RAW", "2"),
    ("VICTORY_TEXTURE_HASH_EVERY", "32"),
    ("VICTORY_LEVELS_ON_DEMAND", "1"),
    ("VICTORY_WINDOW_KB", "1024"),
    ("VICTORY_CARD_BUFFERS_MB", "1536"), // sized for 16 GB; scaled below
    ("VICTORY_CARD_WINDOW_UPLOAD", "1"),
    ("VICTORY_DROP_DXIL", "1"),
    ("VICTORY_DESC_DATA", "1"),
    ("VICTORY_VRAM_IDLE_MS", "8000,2000,1000"),
    ("VICTORY_PIPELINE_WAIT_MS", "2500"),
    ("VICTORY_TEXTURE_ROOM_PERCENT", "93"),
    ("VICTORY_HEAP_PASS_DIRTY", "1"),
    ("VICTORY_COPY_COALESCE", "256"),
];

/// Card-memory sizes for a card with `vram_mb` (AnyXboxX: 1536 MB fits 16 GB; 4096 spilled on 12 GB).
fn card_mb(vram_mb: u64) -> &'static str {
    match vram_mb {
        14_000.. => "1536",
        10_000.. => "1024",
        _ => "512",
    }
}

/// Adds the set to `cmd`, leaving settings the environment already has alone.
pub fn apply(cmd: &mut Command) {
    let card = crate::system::first_adapter_vram_mb().map_or("1536", card_mb);
    for &(name, value) in SET {
        if std::env::var_os(name).is_some() {
            continue;
        }
        let value = match name {
            "VICTORY_CARD_WINDOWS_MB" | "VICTORY_CARD_BUFFERS_MB" => card,
            _ => value,
        };
        cmd.env(name, value);
    }
    println!("VIctory settings: AnyXboxX's tuned set (card memory {card} MB)");
}
