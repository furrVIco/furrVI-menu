//! The saved looks of the FurrVI launcher's Studio, as the launcher writes them for the menu (`looks.txt`): one fact a
//! line, tab between the fields. Lines and fields this version doesn't know are skipped; a look that can't be read is
//! left out, never guessed. Plain text to data: nothing here touches the game.

use alloc::string::String;
use alloc::vec::Vec;

/// The newest format this menu reads.
pub const VERSION: u32 = 1;
const MAX_LOOKS: usize = 500;
const MAX_ITEMS: usize = 96;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Look {
    pub id: String,
    pub name: String,
    /// joaat of the character's model name
    pub who: u32,
    pub who_name: String,
    /// A VicePeds package filename (the live loader provides its archetype key).
    pub custom_body: Option<String>,
    /// the look of the character's own table it starts from (0: the launcher could not tell)
    pub base: u32,
    /// items of that look that stay on
    pub keep: Vec<u32>,
    /// items of that look that come off
    pub off: Vec<u32>,
    /// items that go on: (item, variant)
    pub on: Vec<(u32, u32)>,
    /// Workshop garments it wears (their names)
    pub needs: Vec<String>,
    /// what the game cannot show of it, in plain words
    pub cannot: Vec<String>,
    /// pieces of it that have no item: it never counts as complete
    pub lacks: Vec<String>,
    /// what the launcher calls its pieces: (item, name)
    pub called: Vec<(u32, String)>,
    /// pieces defined in another character's files: (item, joaat of that character's model name). The game finds them only
    /// while those files are loaded
    pub kits: Vec<(u32, u32)>,
    /// everything the game puts on with the base look, hidden parts included: (item, variant)
    pub whole: Vec<(u32, u32)>,
    /// it wears a print that only comes with the base look
    pub printed: bool,
    /// hair and beard the player did not choose in the launcher: each a list of every item that can be it. The ones worn
    /// when the look goes on stay
    pub own: Vec<Vec<u32>>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Unread {
    /// not the launcher's list
    NotLooks,
    /// written by a newer launcher, in a format this menu doesn't know
    Newer,
}

fn hex(s: &str) -> Option<u32> {
    let s = s.trim();
    if s.is_empty() || s.len() > 8 { None } else { u32::from_str_radix(s, 16).ok() }
}

/// Every item of a comma list, or nothing when one of them is unreadable.
fn items(s: &str) -> Option<Vec<u32>> {
    let v: Option<Vec<u32>> = s.split(',').filter(|x| !x.trim().is_empty()).map(hex).collect();
    v.filter(|v| v.len() <= MAX_ITEMS && !v.contains(&0))
}

pub fn custom_body_filename(name: &str) -> bool {
    name.len() > 10
        && name.len() <= 180
        && name.as_bytes().get(name.len().saturating_sub(10)..).is_some_and(|s| s.eq_ignore_ascii_case(b".character"))
        && !name.chars().any(|c| c.is_control() || matches!(c, '/' | '\\' | ':'))
}

/// One Custom Body as the Custom Bodies page lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct RosterBody {
    pub key: u64,
    pub name: String,
    pub file: String,
}

/// Generated or intermediate packages a Studio build leaves beside the finished one: never listed.
fn intermediate(name: &str, file: &str) -> bool {
    let low = |s: &str| s.to_ascii_lowercase();
    let (n, f) = (low(name), low(file));
    f.starts_with('.') || f.starts_with('~') || ["preview", ".tmp", ".bak", ".part", "intermediate", "-build-", "_build_", "(copy)", " - copy"].iter().any(|w| f.contains(w) || n.contains(w))
}

/// The bodies of VicePeds' published roster (`key \t version \t name \t file` a line), once each: a package listed twice
/// (two keys for one file) is ambiguous and left out, as `custom_body_key` refuses it; builds that share a display name
/// are one body, the one with the highest version; generated intermediates are never listed. Sorted by name.
pub fn roster_bodies(roster: &str) -> Vec<RosterBody> {
    let mut rows: Vec<(RosterBody, f32)> = Vec::new();
    for line in roster.lines() {
        let mut f = line.split('\t');
        let (Some(key), Some(ver), Some(name), Some(file)) = (f.next(), f.next(), f.next(), f.next()) else { continue };
        let name = name.trim();
        if key.len() != 16 || !custom_body_filename(file) || name.is_empty() || intermediate(name, file) { continue; }
        let Some(key) = u64::from_str_radix(key, 16).ok().filter(|k| *k != 0) else { continue };
        rows.push((RosterBody { key, name: String::from(name), file: String::from(file) }, ver.trim().parse::<f32>().unwrap_or(0.0)));
    }
    let twice = |file: &str, rows: &[(RosterBody, f32)]| rows.iter().filter(|r| r.0.file == file).count() > 1;
    let mut out: Vec<(RosterBody, f32)> = Vec::new();
    for (b, v) in rows.iter().filter(|r| !twice(&r.0.file, &rows)) {
        match out.iter_mut().find(|o| o.0.name.eq_ignore_ascii_case(&b.name)) {
            Some(o) if *v > o.1 => *o = (b.clone(), *v),
            Some(_) => {}
            None => out.push((b.clone(), *v)),
        }
    }
    out.sort_by(|a, b| a.0.name.to_ascii_lowercase().cmp(&b.0.name.to_ascii_lowercase()));
    out.into_iter().map(|o| o.0).take(200).collect()
}

/// Only accept the requested package as it was named in VicePeds' published roster.
pub fn custom_body_key(roster: &str, file: &str) -> Option<u64> {
    if !custom_body_filename(file) { return None; }
    let mut keys = roster.lines().filter_map(|line| {
        let mut fields = line.split('\t');
        let key = fields.next()?;
        let name = fields.nth(2)?;
        if name != file || key.len() != 16 { return None; }
        u64::from_str_radix(key, 16).ok().filter(|value| *value != 0)
    });
    let key = keys.next()?;
    if keys.next().is_some() { return None; }
    Some(key)
}

pub fn parse(text: &str) -> Result<Vec<Look>, Unread> {
    let mut lines = text.trim_start_matches('\u{feff}').lines();
    let mut head = lines.next().unwrap_or("").split('\t');
    if head.next() != Some("furrvi-looks") {
        return Err(Unread::NotLooks);
    }
    match head.next().and_then(|v| v.trim().parse::<u32>().ok()) {
        Some(1..=VERSION) => {}
        Some(v) if v > VERSION => return Err(Unread::Newer),
        _ => return Err(Unread::NotLooks),
    }
    let mut out: Vec<Look> = Vec::new();
    // the look being read, and whether every line of it was readable
    let mut now: Option<(Look, bool)> = None;
    for l in lines {
        let mut f = l.split('\t');
        let key = f.next().unwrap_or("");
        let a = f.next().unwrap_or("").trim();
        let b = f.next().unwrap_or("").trim();
        if key == "look" {
            now = Some((Look { id: String::from(a), ..Look::default() }, !a.is_empty()));
            continue;
        }
        // a look without its `end` was cut off: it is not taken
        if key == "end" {
            if let Some((look, true)) = now.take() {
                if !look.name.is_empty() && out.len() < MAX_LOOKS {
                    out.push(look);
                }
            }
            continue;
        }
        let Some((look, ok)) = now.as_mut() else { continue };
        match key {
            "name" => look.name = String::from(a),
            "custombody" if custom_body_filename(a) && b.is_empty() && look.custom_body.is_none() => look.custom_body = Some(String::from(a)),
            "custombody" => *ok = false,
            "who" => {
                look.who_name = String::from(b);
                match hex(a) {
                    Some(h) => look.who = h,
                    None => *ok = false,
                }
            }
            "base" => match hex(a) {
                Some(h) => look.base = h,
                None => *ok = false,
            },
            "own" => match items(a) {
                Some(v) => look.own.push(v),
                None => *ok = false,
            },
            "keep" | "off" => match items(a) {
                Some(v) if key == "keep" => look.keep = v,
                Some(v) => look.off = v,
                None => *ok = false,
            },
            "printed" => look.printed = a == "1",
            "on" | "whole" => {
                let v: Option<Vec<(u32, u32)>> = a
                    .split(',')
                    .filter(|x| !x.trim().is_empty())
                    .map(|x| x.split_once(':').and_then(|(i, v)| Some((hex(i)?, hex(v)?))).filter(|p| p.0 != 0))
                    .collect();
                match v {
                    Some(v) if v.len() <= MAX_ITEMS && key == "whole" => look.whole = v,
                    Some(v) if v.len() <= MAX_ITEMS => look.on = v,
                    _ => *ok = false,
                }
            }
            "needs" if !b.is_empty() => look.needs.push(String::from(b)),
            "cannot" if !a.is_empty() => {
                // a list of the first version names a left out piece only here
                if let Some((piece, _)) = a.split_once(": ").filter(|s| s.1.ends_with("the game has no item for it.")) {
                    look.lacks.push(String::from(piece));
                }
                look.cannot.push(String::from(a));
            }
            "lacks" if !a.is_empty() => look.lacks.push(String::from(a)),
            "kit" => look.kits.extend(hex(a).zip(hex(b)).filter(|k| k.0 != 0 && k.1 != 0)),
            "called" if !b.is_empty() => look.called.extend(hex(a).map(|h| (h, String::from(b)))),
            _ => {}
        }
    }
    Ok(out)
}

impl Look {
    /// Everything that is on when this look is, if the launcher wrote what its base look is made of.
    pub fn target(&self) -> Option<Vec<(u32, u32)>> {
        // a list that doesn't hold what has to stay is not this base look's
        if self.whole.is_empty() || !self.keep.iter().all(|k| self.whole.iter().any(|w| w.0 == *k)) {
            return None;
        }
        Some(wanted(&self.whole, self, &[]))
    }
    /// Pieces by the launcher's names; one it has no name for (a body part) by its item.
    pub fn names(&self, items: impl Iterator<Item = u32>) -> String {
        let mut v: Vec<String> = Vec::new();
        for i in items {
            let n = self.called.iter().find(|c| c.0 == i).map_or_else(|| alloc::format!("item {i:08x}"), |c| c.1.clone());
            if !v.contains(&n) {
                v.push(n);
            }
        }
        if v.len() > 4 {
            let more = v.len() - 3;
            v.truncate(3);
            v.push(alloc::format!("{more} more"));
        }
        v.join(", ")
    }
}

/// What takes a ped from wearing `have` to wearing `want`: (to take off, to put on). Items are (item, variant); one worn
/// in another variant comes off and goes on again.
pub fn change(have: &[(u32, u32)], want: &[(u32, u32)]) -> (Vec<u32>, Vec<(u32, u32)>) {
    let off = have.iter().filter(|h| !want.contains(h)).map(|h| h.0).collect();
    let on = want.iter().filter(|w| !have.contains(w)).copied().collect();
    (off, on)
}

/// `want` with the hair (and beard) worn now in place of the look's, where the player did not choose one for it. The same
/// one stays as the look wears it, and with none the menu knows the look's own goes on.
pub fn with_own(mut want: Vec<(u32, u32)>, now: &[(u32, u32)], own: &[Vec<u32>]) -> Vec<(u32, u32)> {
    for group in own {
        let mine: Vec<(u32, u32)> = now.iter().filter(|n| group.contains(&n.0)).copied().collect();
        if !mine.is_empty() && !mine.iter().any(|m| want.iter().any(|w| w.0 == m.0)) {
            want.retain(|w| !group.contains(&w.0));
            want.extend(mine);
        }
    }
    want
}

/// What should be on once the look's own changes are made to `base` (everything worn with the game's look on, its hidden
/// body parts included). `put`: the single pieces an earlier look added to this ped; one still on is no part of this look.
pub fn wanted(base: &[(u32, u32)], look: &Look, put: &[u32]) -> Vec<(u32, u32)> {
    let stray = |h: u32| put.contains(&h) && !look.keep.contains(&h);
    let mut v: Vec<(u32, u32)> = base.iter().filter(|b| !look.off.contains(&b.0) && !stray(b.0) && !look.on.iter().any(|o| o.0 == b.0)).copied().collect();
    v.extend(look.on.iter().copied());
    v
}

#[cfg(test)]
mod custom_body_tests {
    use super::*;

    #[test]
    fn roster_lists_each_body_once_without_intermediates() {
        let text = "27483936ea4e7a9c\t1.65\t2B Original HQ\t2B Original HQ.character\n\
                    0123456789abcdef\t1.9\tShrek\tshrek.character\n\
                    fedcba9876543210\t2.0\tShrek\tshrek-v2.character\n\
                    1111111111111111\t1.0\tAmber preview\tamber.preview.character\n\
                    2222222222222222\t1.0\tLara\tlara.character\n\
                    3333333333333333\t1.0\tLara again\tlara.character\n\
                    0000000000000000\t1.0\tZero\tzero.character\n\
                    nothex\t1.0\tBad\tbad.character\n\
                    4444444444444444\t1.0\tEscape\t..\\x.character\n";
        let b = roster_bodies(text);
        let names: Vec<&str> = b.iter().map(|x| x.name.as_str()).collect();
        assert_eq!(names, ["2B Original HQ", "Shrek"]);
        assert_eq!(b[1].file, "shrek-v2.character");
        assert_eq!(b[1].key, 0xfedcba9876543210);
        // every listed body resolves through the same lookup the Outfits path uses
        for x in &b { assert_eq!(custom_body_key(text, &x.file), Some(x.key)); }
    }

    #[test]
    fn resolves_the_exact_package_without_truncating_its_key() {
        let text = "0123456789abcdef\t1.9\tShrek\tshrek.character\r\nfedcba9876543210\t2.0\tShrek\tshrek-v2.character\r\n";
        assert_eq!(custom_body_key(text, "shrek-v2.character"), Some(0xfedcba9876543210));
        assert_eq!(custom_body_key(text, "missing.character"), None);
        assert_eq!(custom_body_key(text, "../shrek.character"), None);
        assert_eq!(custom_body_key(&text.repeat(2), "shrek-v2.character"), None);
    }

    #[test]
    fn preserves_stock_and_custom_outfits() {
        let text = "furrvi-looks\t1\nlook\t1\nname\tSwamp\nwho\t0\tShrek\ncustombody\tshrek-v2.character\nend\nlook\t2\nname\tStock\nwho\tabcdef\tJason\nbase\t5\nkeep\taa,bb\nend\n";
        let looks = parse(text).unwrap();
        assert_eq!(looks.len(), 2);
        assert_eq!(looks[0].custom_body.as_deref(), Some("shrek-v2.character"));
        assert_eq!(looks[1].custom_body, None);
        assert_eq!(looks[1].keep, [0xaa, 0xbb]);
        assert!(parse(&text.replace("custombody\tshrek-v2.character", "custombody\t..\\shrek.character")).unwrap().iter().all(|l| l.custom_body.is_none()));
    }
}
