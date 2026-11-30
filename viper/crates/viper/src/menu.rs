//! A trainer menu in the style of the game's own menus: a vertical list with a title, a subtitle
//! with the position ("3/25"), one highlighted row, toggles with a check box, submenus marked "›",
//! and an optional search field at the top of a page.
//!
//! This module is only the menu's state: it turns key presses into [`Input`], keeps the pages,
//! selection, scrolling and search text, reports what the player chose as [`Event`]s, and
//! describes what to show as a [`View`]. Drawing the view is separate.

use alloc::string::String;
use alloc::vec::Vec;

use viper_rt::keys::Key;

use crate::{Game, Result};

/// A mod's menu, registered with [`Mod::menu`](crate::Mod::menu). VIper opens and closes the menu
/// with its key, feeds it the player's key presses while it is open, and shows it on screen.
pub trait MenuHandler {
    /// The first page, when the player opens the menu.
    fn open(&mut self, g: &Game<'_>) -> Result<Page>;
    /// Reacts to what the player chose: run something, [`Menu::push`] a page, update rows after a
    /// search, or [`Menu::close`].
    fn event(&mut self, g: &Game<'_>, menu: &mut Menu, event: Event) -> Result<()>;
    /// Called every home-thread tick while the menu is open (texture uploads, live row refresh).
    fn tick(&mut self, _g: &Game<'_>, _menu: &mut Menu) {}
}

/// What the player did in the menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    Up,
    Down,
    PageUp,
    PageDown,
    Select,
    /// Back one page (closes the menu on the first page).
    Back,
    /// Left: lowers a value row; elsewhere the same as [`Input::Back`].
    Left,
    /// Right: raises a value row; elsewhere the same as [`Input::Select`].
    Right,
    /// A character typed into the page's search field.
    Char(char),
    /// Deletes the last character of the search field, or goes back if it is empty.
    Erase,
}

impl Input {
    /// The menu input for a key press, if the key means one. Letters, digits, space, `-` (Minus or
    /// NumpadSubtract), `.` (Period or NumpadDecimal) and `,` type into the search field.
    pub fn from_key(key: Key, shift: bool) -> Option<Input> {
        Some(match key {
            // Shift+W / Shift+S type W and S (plain W/S move the selection), so names with them can be
            // searched (the search ignores case).
            Key::W if shift => Input::Char('W'),
            Key::S if shift => Input::Char('S'),
            // W/S: menu nav that still works when Arrow Up is filtered from GameInput
            // (phone bind). Numpad still works too.
            Key::Up | Key::Numpad8 | Key::W => Input::Up,
            Key::Down | Key::Numpad2 | Key::S => Input::Down,
            Key::Left => Input::Left,
            Key::Right => Input::Right,
            Key::PageUp => Input::PageUp,
            Key::PageDown => Input::PageDown,
            Key::Enter | Key::Numpad5 => Input::Select,
            Key::Escape | Key::Numpad0 => Input::Back,
            Key::Backspace => Input::Erase,
            Key::Space => Input::Char(' '),
            Key::Minus if shift => Input::Char('_'),
            Key::Minus | Key::NumpadSubtract => Input::Char('-'),
            Key::Period | Key::NumpadDecimal => Input::Char('.'),
            Key::Comma => Input::Char(','),
            k => {
                let vk = k.vk();
                match vk {
                    b'0'..=b'9' => Input::Char(vk as char),
                    // W/S already handled above as nav (won't type into search).
                    b'A'..=b'Z' => Input::Char(if shift { vk as char } else { vk.to_ascii_lowercase() as char }),
                    _ => return None,
                }
            }
        })
    }
}

/// What a row does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowKind {
    /// Selecting it runs something.
    Action,
    /// Selecting it opens another page.
    Submenu,
    /// An on/off setting, shown with a check box.
    Toggle(bool),
    /// A value changed with Left / Right in place (the detail shows it); Enter selects it.
    Value,
}

/// One row of a page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub label: String,
    /// Shown on the right of the row (e.g. a vehicle's make).
    pub detail: String,
    pub kind: RowKind,
    /// Shown under the list while the row is highlighted.
    pub description: String,
}

impl Row {
    pub fn action(label: impl Into<String>) -> Self {
        Self::new(label, RowKind::Action)
    }
    pub fn submenu(label: impl Into<String>) -> Self {
        Self::new(label, RowKind::Submenu)
    }
    pub fn toggle(label: impl Into<String>, on: bool) -> Self {
        Self::new(label, RowKind::Toggle(on))
    }
    /// A row whose value Left / Right change, shown as `< value >`.
    pub fn value(label: impl Into<String>, value: impl Into<String>) -> Self {
        let mut r = Self::new(label, RowKind::Value);
        r.detail = alloc::format!("< {} >", value.into());
        r
    }
    fn new(label: impl Into<String>, kind: RowKind) -> Self {
        Self {
            label: label.into(),
            detail: String::new(),
            kind,
            description: String::new(),
        }
    }
    pub fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = detail.into();
        self
    }
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = description.into();
        self
    }
}

/// A page: a titled list of rows, optionally with a search field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    /// Identifies the page to the code that owns the menu.
    pub id: u32,
    pub title: String,
    pub rows: Vec<Row>,
    /// `Some` for a page with a search field (the text typed so far).
    pub search: Option<String>,
    selected: usize,
    top: usize,
}

impl Page {
    pub fn new(id: u32, title: impl Into<String>, rows: Vec<Row>) -> Self {
        Self {
            id,
            title: title.into(),
            rows,
            search: None,
            selected: 0,
            top: 0,
        }
    }

    /// Gives the page a search field.
    pub fn with_search(mut self) -> Self {
        self.search = Some(String::new());
        self
    }

    /// Replaces the rows (e.g. after the search changed), keeping the selection in range.
    pub fn set_rows(&mut self, rows: Vec<Row>) {
        self.rows = rows;
        self.selected = self.selected.min(self.rows.len().saturating_sub(1));
        self.fit();
    }

    /// Scrolls so the selection is visible and the window is as full as the rows allow.
    fn fit(&mut self) {
        if self.selected < self.top {
            self.top = self.selected;
        } else if self.selected >= self.top + VISIBLE_ROWS {
            self.top = self.selected + 1 - VISIBLE_ROWS;
        }
        self.top = self.top.min(self.rows.len().saturating_sub(VISIBLE_ROWS));
    }

    pub fn selected(&self) -> usize {
        self.selected
    }
}

/// What the player chose.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// Selected an action or submenu row (`page` id, row index). For a submenu the owner pushes the
    /// next page with [`Menu::push`].
    Selected { page: u32, row: usize },
    /// Flipped a toggle row; the row already shows the new state.
    Toggled { page: u32, row: usize, on: bool },
    /// Pressed Left (`-1`) or Right (`+1`) on a value row; the owner updates the row.
    Adjusted { page: u32, row: usize, delta: i32 },
    /// The search text of a page changed; the owner updates its rows with [`Page::set_rows`].
    Search { page: u32, text: String },
    /// The menu was closed.
    Closed,
}

/// How many rows a page shows at once; more scroll.
pub const VISIBLE_ROWS: usize = 10;
/// The longest search text.
pub const MAX_SEARCH: usize = 40;

/// The menu: a stack of pages, open or closed.
#[derive(Clone, Debug, Default)]
pub struct Menu {
    pages: Vec<Page>,
    /// Runtime `img://dict/tex` banner (empty = drawn chrome only). Not embedded in the gfx.
    banner: String,
}

impl Menu {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_open(&self) -> bool {
        !self.pages.is_empty()
    }

    /// Opens the menu on `page`, closing whatever was open.
    pub fn open(&mut self, page: Page) {
        self.pages.clear();
        self.pages.push(page);
    }

    pub fn close(&mut self) {
        self.pages.clear();
        self.banner.clear();
    }

    /// Sets the banner texture path (`img://…`) loaded at runtime into the movie (not `@:bitmap`).
    pub fn set_banner(&mut self, path: impl Into<String>) {
        self.banner = path.into();
    }

    pub fn banner(&self) -> &str {
        &self.banner
    }

    /// Opens a page on top of the current one.
    pub fn push(&mut self, page: Page) {
        self.pages.push(page);
    }

    /// The page being shown.
    pub fn page(&self) -> Option<&Page> {
        self.pages.last()
    }

    pub fn page_mut(&mut self) -> Option<&mut Page> {
        self.pages.last_mut()
    }

    /// Applies one input.
    pub fn input(&mut self, input: Input) -> Option<Event> {
        let page = self.pages.last_mut()?;
        let n = page.rows.len();
        let on_value = page.rows.get(page.selected).is_some_and(|r| r.kind == RowKind::Value);
        let input = match input {
            Input::Left | Input::Right if on_value => {
                let delta = if input == Input::Left { -1 } else { 1 };
                return Some(Event::Adjusted { page: page.id, row: page.selected, delta });
            }
            Input::Left => Input::Back,
            Input::Right => Input::Select,
            other => other,
        };
        match input {
            Input::Up if n > 0 => page.selected = (page.selected + n - 1) % n,
            Input::Down if n > 0 => page.selected = (page.selected + 1) % n,
            Input::PageUp => page.selected = page.selected.saturating_sub(VISIBLE_ROWS),
            Input::PageDown if n > 0 => page.selected = (page.selected + VISIBLE_ROWS).min(n - 1),
            Input::Select if n > 0 => {
                let (id, row) = (page.id, page.selected);
                let r = &mut page.rows[row];
                return Some(match r.kind {
                    RowKind::Toggle(on) => {
                        r.kind = RowKind::Toggle(!on);
                        Event::Toggled { page: id, row, on: !on }
                    }
                    RowKind::Action | RowKind::Submenu | RowKind::Value => Event::Selected { page: id, row },
                });
            }
            Input::Char(c) => {
                let search = page.search.as_mut()?;
                if search.chars().count() >= MAX_SEARCH || (c == ' ' && search.is_empty()) {
                    return None;
                }
                search.push(c);
                page.selected = 0;
                page.top = 0;
                return Some(Event::Search { page: page.id, text: search.clone() });
            }
            Input::Erase if page.search.as_ref().is_some_and(|s| !s.is_empty()) => {
                let search = page.search.as_mut()?;
                search.pop();
                page.selected = 0;
                page.top = 0;
                return Some(Event::Search { page: page.id, text: search.clone() });
            }
            Input::Back | Input::Erase => {
                self.pages.pop();
                return (!self.is_open()).then_some(Event::Closed);
            }
            _ => return None,
        }
        page.fit();
        None
    }

    /// What to draw, or `None` while the menu is closed.
    pub fn view(&self) -> Option<View> {
        let page = self.pages.last()?;
        let end = (page.top + VISIBLE_ROWS).min(page.rows.len());
        let rows = page.rows[page.top..end].to_vec();
        Some(View {
            title: page.title.clone(),
            search: page.search.clone(),
            highlighted: (!rows.is_empty()).then(|| page.selected - page.top),
            position: if page.rows.is_empty() { 0 } else { page.selected + 1 },
            count: page.rows.len(),
            description: page.rows.get(page.selected).map(|r| r.description.clone()).unwrap_or_default(),
            banner: self.banner.clone(),
            rows,
        })
    }
}

/// What the menu shows right now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct View {
    pub title: String,
    /// The search field's text, for a page with one.
    pub search: Option<String>,
    /// The visible rows (at most [`VISIBLE_ROWS`]).
    pub rows: Vec<Row>,
    /// Which of `rows` is highlighted.
    pub highlighted: Option<usize>,
    /// The highlighted row's position in the whole page (1-based; 0 when empty) and the row count,
    /// for the "3/25" counter.
    pub position: usize,
    pub count: usize,
    /// The highlighted row's description.
    pub description: String,
    /// Runtime banner `img://…` path (empty = none).
    pub banner: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::format;
    use alloc::vec;

    fn rows(n: usize) -> Vec<Row> {
        (0..n).map(|i| Row::action(format!("row {i}"))).collect()
    }

    #[test]
    fn keys_map_to_inputs() {
        assert_eq!(Input::from_key(Key::Down, false), Some(Input::Down));
        assert_eq!(Input::from_key(Key::Numpad5, false), Some(Input::Select));
        assert_eq!(Input::from_key(Key::B, false), Some(Input::Char('b')));
        assert_eq!(Input::from_key(Key::B, true), Some(Input::Char('B')));
        assert_eq!(Input::from_key(Key::D9, false), Some(Input::Char('9')));
        assert_eq!(Input::from_key(Key::F5, false), None);
    }

    #[test]
    fn moving_wraps_and_scrolls() {
        let mut m = Menu::new();
        m.open(Page::new(1, "Main", rows(25)));
        assert_eq!(m.input(Input::Up), None);
        let v = m.view().unwrap();
        assert_eq!((v.position, v.count, v.highlighted), (25, 25, Some(9)), "wrapped to the last row");
        assert_eq!(v.rows[0].label, "row 15");
        m.input(Input::Down);
        let v = m.view().unwrap();
        assert_eq!((v.position, v.highlighted, v.rows[0].label.as_str()), (1, Some(0), "row 0"));
        m.input(Input::PageDown);
        m.input(Input::PageDown);
        let v = m.view().unwrap();
        assert_eq!((v.position, v.highlighted), (21, Some(9)));
        m.input(Input::PageDown);
        assert_eq!(m.view().unwrap().position, 25, "page down stops at the end");
    }

    #[test]
    fn select_toggle_and_submenu() {
        let mut m = Menu::new();
        m.open(Page::new(1, "Main", vec![Row::submenu("Spawn vehicle"), Row::toggle("Invincible", false)]));
        assert_eq!(m.input(Input::Select), Some(Event::Selected { page: 1, row: 0 }));
        m.input(Input::Down);
        assert_eq!(m.input(Input::Select), Some(Event::Toggled { page: 1, row: 1, on: true }));
        assert_eq!(m.view().unwrap().rows[1].kind, RowKind::Toggle(true));
        assert_eq!(m.input(Input::Select), Some(Event::Toggled { page: 1, row: 1, on: false }));
    }

    #[test]
    fn search_typing_and_erasing() {
        let mut m = Menu::new();
        m.open(Page::new(1, "Main", rows(3)));
        m.push(Page::new(2, "Spawn vehicle", rows(30)).with_search());
        m.input(Input::Down);
        m.input(Input::Down);
        assert_eq!(m.input(Input::Char(' ')), None, "no leading space");
        assert_eq!(m.input(Input::Char('b')), Some(Event::Search { page: 2, text: "b".into() }));
        assert_eq!(m.view().unwrap().position, 1, "typing returns to the first match");
        assert_eq!(m.input(Input::Char('a')), Some(Event::Search { page: 2, text: "ba".into() }));
        m.page_mut().unwrap().set_rows(rows(2));
        assert_eq!(m.view().unwrap().search.as_deref(), Some("ba"));
        assert_eq!(m.input(Input::Erase), Some(Event::Search { page: 2, text: "b".into() }));
        assert_eq!(m.input(Input::Erase), Some(Event::Search { page: 2, text: String::new() }));
        assert_eq!(m.input(Input::Erase), None, "empty search: back to the first page");
        assert_eq!(m.page().unwrap().id, 1);
        assert_eq!(m.input(Input::Char('x')), None, "the first page has no search field");
        assert_eq!(m.input(Input::Back), Some(Event::Closed));
        assert!(!m.is_open() && m.view().is_none());
    }

    #[test]
    fn empty_pages_and_shrinking_rows() {
        let mut m = Menu::new();
        m.open(Page::new(1, "Spawn vehicle", rows(20)).with_search());
        for _ in 0..15 {
            m.input(Input::Down);
        }
        m.page_mut().unwrap().set_rows(rows(4));
        let v = m.view().unwrap();
        assert_eq!((v.position, v.count, v.highlighted), (4, 4, Some(3)));
        m.page_mut().unwrap().set_rows(Vec::new());
        let v = m.view().unwrap();
        assert_eq!((v.position, v.count, v.highlighted), (0, 0, None));
        assert_eq!(m.input(Input::Select), None);
        assert_eq!(m.input(Input::Down), None);
    }

    #[test]
    fn left_right_adjust_value_rows_and_navigate_elsewhere() {
        let mut m = Menu::new();
        m.open(Page::new(1, "Main", rows(2)));
        m.push(Page::new(2, "Time", vec![Row::value("Hour", "12"), Row::action("Apply")]));
        assert_eq!(m.view().unwrap().rows[0].detail, "< 12 >");
        assert_eq!(m.input(Input::Right), Some(Event::Adjusted { page: 2, row: 0, delta: 1 }));
        assert_eq!(m.input(Input::Left), Some(Event::Adjusted { page: 2, row: 0, delta: -1 }));
        assert_eq!(m.input(Input::Select), Some(Event::Selected { page: 2, row: 0 }));
        m.input(Input::Down);
        assert_eq!(m.input(Input::Right), Some(Event::Selected { page: 2, row: 1 }), "Right selects a plain row");
        assert_eq!(m.input(Input::Left), None, "Left goes back on a plain row");
        assert_eq!(m.page().unwrap().id, 1);
        assert_eq!(Input::from_key(Key::Left, false), Some(Input::Left));
    }

    #[test]
    fn description_follows_the_highlight() {
        let mut m = Menu::new();
        m.open(Page::new(1, "Main", vec![Row::action("a").description("first"), Row::action("b")]));
        assert_eq!(m.view().unwrap().description, "first");
        m.input(Input::Down);
        assert_eq!(m.view().unwrap().description, "");
    }
}
