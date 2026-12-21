//! Custom Bodies: the bodies VicePeds registered for this game, listed once each by display name, put on with the
//! same handler as an Outfits look that names a body ([`outfits::apply_custom_body`]), and Stock body back.
//! VicePeds stays the loader underneath; its own popup, console and F3 menu are switched off by the launcher
//! (vice_ui.rs), so this page is where bodies are chosen.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use viper::menu::{Page, Row};
use viper::{Game, Result};

use crate::looks::{self, RosterBody};
use crate::{character, clothing, outfits};

pub const PAGE: u32 = 881;
/// the status line of the Stock body row
pub const STOCK: &str = "body:stock";

pub fn main_row() -> Row {
    Row::submenu("Custom Bodies").description("Bodies you made or installed in the launcher's Studio, and back to the stock body.")
}

fn list() -> Vec<RosterBody> {
    outfits::custom_roster().map(|r| looks::roster_bodies(&r)).unwrap_or_default()
}

pub fn id_of(b: &RosterBody) -> String {
    format!("body:{}", b.file)
}

pub fn page(g: &Game<'_>, st: &outfits::Shared) -> Page {
    Page::new(PAGE, "Custom Bodies", rows(g, st))
}

pub fn rows(g: &Game<'_>, st: &outfits::Shared) -> Vec<Row> {
    let me = g.player().map_or(0, |p| p.address());
    let on = outfits::worn_id(st, me);
    let loading = outfits::loading_id(st);
    let bodies = list();
    let mut rows: Vec<Row> = bodies
        .iter()
        .map(|b| {
            let id = id_of(b);
            if loading.as_deref() == Some(id.as_str()) {
                // the name comes back when the body is on (or failed); presses meanwhile change nothing
                return Row::action("Loading…").description(format!("{} is loading. It can take a little while.", b.name));
            }
            let worn = on.as_deref() == Some(id.as_str());
            let about = outfits::note_of(st, &id).unwrap_or_else(|| String::from("Put this body on. Your current look stays if it can't load."));
            Row::action(b.name.clone()).detail(if worn { "on" } else { "" }).description(about)
        })
        .collect();
    if rows.is_empty() {
        let why = if outfits::custom_roster().is_none() {
            "No Custom Bodies for this game. Install one in the launcher's Studio, then start the game from the launcher."
        } else {
            "No finished Custom Bodies are registered yet. Build one in the launcher's Studio."
        };
        rows.push(Row::action("No Custom Bodies").description(why));
    }
    let about = outfits::note_of(st, STOCK).unwrap_or_else(|| String::from("Back to the character you were before the first Custom Body."));
    rows.push(Row::action("Stock body").description(about));
    rows
}

pub fn selected(g: &Game<'_>, st: &outfits::Shared, chars: &character::Shared, cl: &clothing::Shared, row: usize) -> Result<()> {
    let bodies = list();
    if let Some(b) = bodies.get(row) {
        return outfits::apply_custom_body(g, st, chars, cl, id_of(b), &b.file);
    }
    if row == bodies.len().max(1) {
        outfits::stock_body(g, st, chars, cl);
    }
    Ok(())
}
