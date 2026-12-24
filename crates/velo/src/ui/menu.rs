//! The menu of the right mouse button: everything the player can do that is
//! worth finding without knowing its key.
//!
//! What belongs together opens beside its item (in windows too narrow for
//! that, in place of the menu), and every item does its work right there.
//! What the items are is up to the player; here is where they go.

use velo_render::Turn;
use velo_render::ui::{Icon, Painter, Rect};

use super::theme::*;
use super::{Hit, Osd, Setting};
use crate::lang::t;

const WIDTH: f32 = 272.0;
const INSET: f32 = 6.0;
const ITEM_H: f32 = 31.0;
const TITLE_H: f32 = 25.0;
const LINE_H: f32 = 9.0;
/// How far low windows squeeze the items before the menu scrolls.
const SQUEEZE: f32 = 0.78;
/// Distance to the edge of the window.
const EDGE: f32 = 8.0;
/// How far the second menu lies over the first.
const OVERLAP: f32 = 4.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Do {
    Open,
    NewWindow,
    /// Opens the menu of what a tab of the settings is about.
    More(u8),
    /// Back from there, where it took the place of the menu.
    Back,
    /// Nothing: the words over a group of items.
    Title,
    Choose(Setting, u8),
    Turn(Turn),
    /// Closer (1), farther (-1).
    Zoom(i8),
    /// The picture as the file has it.
    Reset,
    Mute,
    /// Subtitles later by this many milliseconds.
    Delay(i64),
    List,
    Range,
    Shot,
    Fullscreen,
    Info,
    Keys,
    Settings,
    Quit,
}

impl Do {
    /// Done several times in a row, so the menu stays open.
    pub fn stays(self) -> bool {
        matches!(self, Do::Turn(_) | Do::Zoom(_) | Do::Reset | Do::Delay(_))
    }
}

#[derive(Clone, Debug)]
pub struct Item {
    pub act: Do,
    pub name: String,
    pub key: &'static str,
    pub icon: Option<Icon>,
    /// It is what is on now.
    pub on: bool,
    /// A line above it.
    pub apart: bool,
}

impl Item {
    pub fn new(act: Do, name: impl Into<String>, key: &'static str) -> Self {
        Self { act, name: name.into(), key, icon: None, on: false, apart: false }
    }

    pub fn icon(self, icon: Icon) -> Self {
        Self { icon: Some(icon), ..self }
    }

    pub fn on(self, on: bool) -> Self {
        Self { on, ..self }
    }

    pub fn apart(self) -> Self {
        Self { apart: true, ..self }
    }

    /// Something to click on.
    fn live(&self) -> bool {
        self.act != Do::Title
    }

    fn height(&self) -> f32 {
        (if self.live() { ITEM_H } else { TITLE_H }) + if self.apart { LINE_H } else { 0.0 }
    }
}

/// One list of items on screen.
#[derive(Clone, Debug, Default)]
struct Sheet {
    items: Vec<Item>,
    /// The item under the pointer or chosen with the arrow keys.
    chosen: Option<usize>,
    /// First item shown, when there is no room for all.
    first: usize,
}

/// Where a sheet is.
struct Place {
    card: Rect,
    /// The items shown, by number.
    rows: Vec<(usize, Rect)>,
}

impl Place {
    fn row(&self, i: usize) -> Option<Rect> {
        self.rows.iter().find(|r| r.0 == i).map(|r| r.1)
    }
}

impl Sheet {
    fn full(&self) -> f32 {
        self.items.iter().map(Item::height).sum()
    }

    /// Squeeze of the items, and the room there is for them.
    fn fit(&self, h: f32) -> (f32, f32) {
        let room = (h - 2.0 * EDGE - 2.0 * INSET).max(ITEM_H);
        ((room / self.full().max(1.0)).clamp(SQUEEZE, 1.0), room)
    }

    /// The items from `first` that there is room for.
    fn shown(&self, first: usize, h: f32) -> std::ops::Range<usize> {
        let (k, room) = self.fit(h);
        let mut y = 0.0;
        let n = self.items[first..].iter().take_while(|i| {
            y += i.height() * k;
            y <= room + 0.01
        });
        first..first + n.count()
    }

    fn scrolls(&self, h: f32) -> bool {
        self.shown(0, h).end < self.items.len()
    }

    /// The last item it can start with.
    fn last_first(&self, h: f32) -> usize {
        (0..self.items.len()).find(|&i| self.shown(i, h).end == self.items.len()).unwrap_or(0)
    }

    fn scroll(&mut self, by: isize, h: f32) {
        self.first = self.first.saturating_add_signed(by).min(self.last_first(h));
    }

    /// Moves the choice to the next item that does something, and shows it.
    fn step(&mut self, down: bool, h: f32) {
        let n = self.items.len();
        let from = match (self.chosen, down) {
            (Some(i), _) => i,
            (None, true) => n.wrapping_sub(1),
            (None, false) => 0,
        };
        let next = (1..=n).map(|d| if down { (from + d) % n } else { (from + n - d) % n });
        self.chosen = next.into_iter().find(|&i| self.items[i].live());
        let Some(at) = self.chosen else { return };
        if at < self.first {
            // With the title over it, if there is one.
            self.first = if at > 0 && !self.items[at - 1].live() { at - 1 } else { at };
        }
        while self.shown(self.first, h).end <= at && self.first < at {
            self.first += 1;
        }
    }

    /// `x` and `y` are where its corner should be.
    fn place(&self, (w, h): (f32, f32), x: f32, y: f32) -> Place {
        let (k, room) = self.fit(h);
        let first = self.first.min(self.items.len());
        let height = (self.full() * k).min(room) + 2.0 * INSET;
        let width = WIDTH.min(w - 2.0 * EDGE);
        let keep = |v: f32, size: f32, all: f32| v.clamp(EDGE, (all - size - EDGE).max(EDGE));
        let card = Rect::new(keep(x, width, w), keep(y, height, h), width, height);
        let mut y = card.y + INSET;
        let rows = self
            .shown(first, h)
            .map(|i| {
                let whole = self.items[i].height() * k;
                y += whole;
                let own = whole - if self.items[i].apart { LINE_H * k } else { 0.0 };
                (i, Rect::new(card.x + INSET, y - own, card.w - 2.0 * INSET, own))
            })
            .collect();
        Place { card, rows }
    }
}

/// An open menu.
#[derive(Clone, Debug)]
pub struct Menu {
    /// Where it was asked for.
    at: (f32, f32),
    /// Where the pointer was last.
    pointer: (f32, f32),
    main: Sheet,
    /// What it is about, the number of its item, and what it offers.
    more: Option<(u8, usize, Sheet)>,
}

impl Menu {
    /// Which second menu is open.
    pub fn about(&self) -> Option<u8> {
        self.more.as_ref().map(|m| m.0)
    }

    /// Whether the second menu takes the place of the first.
    fn in_place(size: (f32, f32)) -> bool {
        size.0 < 2.0 * WIDTH + 2.0 * EDGE
    }

    fn places(&self, size: (f32, f32)) -> (Option<Place>, Option<Place>) {
        // To the left of the pointer when there is no room on its right.
        let width = WIDTH.min(size.0 - 2.0 * EDGE);
        let x = if self.at.0 + width + EDGE <= size.0 { self.at.0 } else { self.at.0 - width };
        let main = self.main.place(size, x, self.at.1);
        let Some((_, of, sheet)) = &self.more else { return (Some(main), None) };
        if Self::in_place(size) {
            return (None, Some(sheet.place(size, main.card.x, main.card.y)));
        }
        let (left, right) = (main.card.x, main.card.x + main.card.w);
        // On the side with more room, unless it fits on the right.
        let on_right = right - OVERLAP + WIDTH + EDGE <= size.0 || size.0 - right >= left;
        let x = if on_right { right - OVERLAP } else { left + OVERLAP - WIDTH };
        let y = main.row(*of).map_or(main.card.y, |r| r.y - INSET);
        let more = sheet.place(size, x, y);
        (Some(main), Some(more))
    }

    /// The pointer is on its way to the second menu, over items between.
    fn heading_there(&self, to: Rect, (x, y): (f32, f32)) -> bool {
        let (px, py) = self.pointer;
        let edge = if to.center().0 > px { to.x } else { to.x + to.w };
        let far = (edge - px) / (x - px);
        if !far.is_finite() || far < 0.0 {
            return false;
        }
        let meets = py + (y - py) * far;
        (to.y - 12.0..to.y + to.h + 12.0).contains(&meets)
    }
}

impl Osd {
    /// Opens the menu; [`Osd::fill_menu`] then says what is in it.
    pub fn open_menu(&mut self, at: (f32, f32)) {
        self.close_panels();
        self.menu = Some(Menu { at, pointer: at, main: Sheet::default(), more: None });
    }

    /// Opens the second menu beside the item it belongs to.
    pub fn open_more(&mut self, tab: u8) {
        if let Some(m) = &mut self.menu {
            let of = m.main.items.iter().position(|i| i.act == Do::More(tab)).unwrap_or(0);
            m.main.chosen = Some(of);
            m.more = Some((tab, of, Sheet::default()));
        }
    }

    /// Closes the second menu; `false` if there is none.
    pub fn close_more(&mut self) -> bool {
        self.menu.as_mut().is_some_and(|m| m.more.take().is_some())
    }

    /// The items as they are now.
    pub fn fill_menu(&mut self, main: Vec<Item>, more: Vec<Item>) {
        let size = self.size;
        let Some(m) = &mut self.menu else { return };
        m.main.items = main;
        m.main.scroll(0, size.1);
        if let Some((_, of, sheet)) = &mut m.more {
            sheet.items = more;
            if Menu::in_place(size)
                && let Some(name) = m.main.items.get(*of).map(|i| i.name.clone())
            {
                sheet.items.insert(0, Item::new(Do::Back, name, "").icon(Icon::More));
                if let Some(second) = sheet.items.get_mut(1) {
                    second.apart = true;
                }
            }
            sheet.scroll(0, size.1);
        }
    }

    /// Moves the choice made with the keys.
    pub fn step_menu(&mut self, down: bool) {
        let h = self.size.1;
        if let Some(m) = &mut self.menu {
            match &mut m.more {
                Some((_, _, sheet)) if sheet.chosen.is_some() || Menu::in_place(self.size) => sheet.step(down, h),
                _ => {
                    m.more = None;
                    m.main.step(down, h);
                }
            }
        }
    }

    /// Goes from the first menu into the open second one.
    pub fn enter_more(&mut self) {
        let h = self.size.1;
        if let Some((_, _, sheet)) = self.menu.as_mut().and_then(|m| m.more.as_mut())
            && sheet.chosen.is_none()
        {
            sheet.step(true, h);
        }
    }

    /// What the chosen item does.
    pub fn menu_choice(&self) -> Option<Do> {
        let m = self.menu.as_ref()?;
        let of = |s: &Sheet| s.items.get(s.chosen?).map(|i| i.act);
        m.more.as_ref().and_then(|m| of(&m.2)).or_else(|| of(&m.main))
    }

    /// What was hit does.
    pub fn menu_item(&self, more: bool, i: usize) -> Option<Do> {
        let m = self.menu.as_ref()?;
        let sheet = if more { &m.more.as_ref()?.2 } else { &m.main };
        sheet.items.get(i).map(|i| i.act)
    }

    /// The pointer moved: the item under it is chosen, and what belongs to it
    /// opens beside it.
    pub fn point_menu(&mut self, at: (f32, f32)) {
        let size = self.size;
        let hit = self.hit(at.0, at.1);
        let Some(m) = &mut self.menu else { return };
        let mut open = None;
        match hit {
            Hit::Menu(true, i) => {
                if let Some((_, of, sheet)) = &mut m.more {
                    sheet.chosen = Some(i);
                    m.main.chosen = Some(*of);
                }
            }
            Hit::Menu(false, i) => {
                let there = m.more.is_some() && m.places(size).1.is_some_and(|to| m.heading_there(to.card, at));
                let act = m.main.items[i].act;
                if !there {
                    m.main.chosen = Some(i);
                    match act {
                        Do::More(tab) if m.about() == Some(tab) => {}
                        Do::More(tab) if !Menu::in_place(size) => open = Some(tab),
                        _ => m.more = None,
                    }
                }
                if let Some((_, _, sheet)) = &mut m.more {
                    sheet.chosen = None;
                }
            }
            _ => match &mut m.more {
                Some((_, _, sheet)) => sheet.chosen = None,
                None => m.main.chosen = None,
            },
        }
        m.pointer = at;
        if let Some(tab) = open {
            self.open_more(tab);
        }
    }

    /// Scrolls the menu under the pointer, if it is too long for the window.
    pub fn scroll_menu(&mut self, by: isize) {
        let Some((x, y)) = self.pointer else { return };
        let Some(m) = &mut self.menu else { return };
        let on_more = m.places(self.size).1.is_some_and(|p| p.card.contains(x, y));
        match &mut m.more {
            Some((_, _, sheet)) if on_more => sheet.scroll(by, self.size.1),
            Some(_) => {}
            None => m.main.scroll(by, self.size.1),
        }
    }

    pub(super) fn hit_menu(&self, m: &Menu, x: f32, y: f32) -> Option<Hit> {
        let (main, more) = m.places(self.size);
        for (place, sheet, second) in
            [(more, m.more.as_ref().map(|m| &m.2), true), (main, Some(&m.main), false)]
        {
            let (Some(p), Some(sheet)) = (place, sheet) else { continue };
            if !p.card.contains(x, y) {
                continue;
            }
            let row = p.rows.iter().find(|(i, r)| r.contains(x, y) && sheet.items[*i].live());
            return Some(row.map_or(Hit::Panel, |r| Hit::Menu(second, r.0)));
        }
        None
    }

    pub(super) fn paint_menu(&self, p: &mut Painter, m: &Menu, a: f32) {
        let (main, more) = m.places(self.size);
        if let Some(place) = main {
            self.paint_sheet(p, &m.main, &place, a);
        }
        if let (Some(place), Some((_, _, sheet))) = (more, &m.more) {
            self.paint_sheet(p, sheet, &place, a);
        }
    }

    fn paint_sheet(&self, p: &mut Painter, sheet: &Sheet, place: &Place, a: f32) {
        card(p, place.card, a);
        // One column for icons and ticks, if there are any.
        let marked = sheet.items.iter().any(|i| i.icon.is_some() || i.on);
        for &(i, r) in &place.rows {
            let item = &sheet.items[i];
            let k = r.h / if item.live() { ITEM_H } else { TITLE_H };
            let (mid, end) = (r.center().1, r.x + r.w - 10.0);
            if item.apart && place.rows[0].0 != i {
                p.rect(Rect::new(r.x + 8.0, r.y - LINE_H * k / 2.0 - 0.5, r.w - 16.0, 1.0), 0.0, white(0.1 * a));
            }
            let key = |p: &mut Painter, size: f32| {
                let tw = p.measure(item.key, size);
                p.text(end - tw, mid + size * 0.36, item.key, size, white(0.45 * a));
                if tw > 0.0 { tw + 10.0 } else { 0.0 }
            };
            if !item.live() {
                let right = key(p, 11.5 * k);
                p.text_fit(r.x + 10.0, mid + 4.0 * k, &item.name, 11.5 * k, end - right - r.x - 10.0, white(0.5 * a));
                continue;
            }
            if sheet.chosen == Some(i) {
                p.rect(r, 8.0, white(0.11 * a));
            }
            let size = 13.0 * k;
            let mark = (r.x + 18.0, mid);
            if item.on {
                p.icon(Icon::Check, mark, 17.0 * k, accent(a));
            } else if item.act == Do::Back {
                // Points back.
                p.triangle(Rect::new(mark.0 - 4.0, mid - 5.0, 8.0, 10.0), -1.0, white(0.8 * a));
            } else if let Some(icon) = item.icon {
                p.icon(icon, mark, 17.5 * k, white(0.8 * a));
            }
            let right = if matches!(item.act, Do::More(_)) {
                p.icon(Icon::More, (end - 5.0, mid), 15.0 * k, white(0.5 * a));
                18.0
            } else {
                key(p, size * 0.9)
            };
            let x = r.x + if marked { 38.0 } else { 12.0 };
            p.text_fit(x, mid + size * 0.36, &item.name, size, end - right - x, white(0.94 * a));
        }
        if sheet.scrolls(self.size.1) {
            let (n, c) = (sheet.items.len() as f32, place.card);
            let (track, y) = (c.h - 20.0, c.y + 10.0);
            let from = track * place.rows.first().map_or(0.0, |r| r.0 as f32 / n);
            let to = track * place.rows.last().map_or(0.0, |r| (r.0 + 1) as f32 / n);
            p.rect(Rect::new(c.x + c.w - 5.0, y + from, 3.0, to - from), 1.5, white(0.3 * a));
        }
    }
}

/// The items of the first menu.
pub fn first(info: bool, fullscreen: bool) -> Vec<Item> {
    use super::panel::tab;
    let more = |tab, name: &str, icon| Item::new(Do::More(tab), name, "").icon(icon);
    let (full, full_icon) =
        if fullscreen { (t().menu_windowed, Icon::Windowed) } else { (t().menu_fullscreen, Icon::Fullscreen) };
    vec![
        Item::new(Do::Open, t().open_video, "Ctrl+O").icon(Icon::Folder),
        Item::new(Do::NewWindow, t().new_window, "Ctrl+N").icon(Icon::Maximize),
        more(tab::PLAYBACK, t().tab_playback, Icon::Speed).apart(),
        more(tab::PICTURE, t().tab_picture, Icon::Picture),
        more(tab::SOUND, t().tab_sound, Icon::VolumeHigh),
        more(tab::SUBTITLES, t().tab_subtitles, Icon::Subtitles),
        Item::new(Do::List, t().menu_list, "Tab").icon(Icon::List).apart(),
        Item::new(Do::Range, t().menu_range, "B").icon(Icon::Range),
        Item::new(Do::Shot, t().menu_shot, "C").icon(Icon::Camera),
        Item::new(Do::Fullscreen, full, "F").icon(full_icon).apart(),
        Item::new(Do::Info, t().menu_info, "I").icon(Icon::Info).on(info),
        Item::new(Do::Keys, t().keys, "F1").icon(Icon::Keyboard),
        Item::new(Do::Settings, t().menu_settings, "S").icon(Icon::Settings),
        Item::new(Do::Quit, t().quit, "Q").icon(Icon::Close).apart(),
    ]
}

/// The items that turn the picture.
pub fn turns() -> Vec<Item> {
    let turn = |turn, name: &str, key, icon| Item::new(Do::Turn(turn), name, key).icon(icon);
    vec![
        turn(Turn::RIGHT, t().turn_right, "T", Icon::TurnRight),
        turn(Turn::LEFT, t().turn_left, "Shift+T", Icon::TurnLeft),
        turn(Turn::HALF, t().turn_half, "", Icon::HalfTurn),
        turn(Turn::MIRROR, t().mirror_sides, "E", Icon::MirrorSides),
        turn(Turn::FLIP, t().mirror_top, "Shift+E", Icon::MirrorTop),
    ]
}

#[cfg(test)]
mod tests {
    use super::super::panel::tab;
    use super::*;

    const SIZES: [(f32, f32); 5] = [(1280.0, 720.0), (700.0, 500.0), (640.0, 360.0), (430.0, 300.0), (240.0, 135.0)];

    fn long() -> Vec<Item> {
        let mut v = vec![Item::new(Do::Title, "Speed", "[ ]")];
        v.extend((0..30).map(|i| Item::new(Do::Choose(Setting::Speed, i), format!("{i}"), "").on(i == 3)));
        v
    }

    fn open(size: (f32, f32), at: (f32, f32)) -> Osd {
        let mut o = Osd::new();
        o.size = size;
        o.open_menu(at);
        o.fill_menu(first(false, false), Vec::new());
        o
    }

    fn with_more(size: (f32, f32), at: (f32, f32)) -> Osd {
        let mut o = open(size, at);
        o.open_more(tab::PICTURE);
        o.fill_menu(first(false, false), long());
        o
    }

    fn inside(c: Rect, (w, h): (f32, f32)) -> bool {
        c.x >= 0.0 && c.y >= 0.0 && c.x + c.w <= w + 0.01 && c.y + c.h <= h + 0.01
    }

    #[test]
    fn menus_stay_on_screen_and_their_items_are_hit() {
        for size in SIZES {
            for at in [(0.0, 0.0), (size.0 / 2.0, size.1 / 2.0), size] {
                for o in [open(size, at), with_more(size, at)] {
                    let m = o.menu.as_ref().unwrap();
                    let (main, more) = m.places(size);
                    assert_eq!(main.is_none(), more.is_some() && Menu::in_place(size));
                    let top = more.is_some();
                    let (place, sheet) =
                        if let Some(p) = more { (p, &m.more.as_ref().unwrap().2) } else { (main.unwrap(), &m.main) };
                    assert!(inside(place.card, size), "{size:?} {at:?}");
                    assert!(!place.rows.is_empty());
                    for (i, r) in &place.rows {
                        assert!(r.y + r.h <= place.card.y + place.card.h + 0.01);
                        let live = sheet.items[*i].live();
                        let want = if live { Hit::Menu(top, *i) } else { Hit::Panel };
                        assert_eq!(o.hit(r.center().0, r.center().1), want, "{size:?} {at:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn every_item_is_reached_by_the_wheel_and_by_the_keys() {
        for size in SIZES {
            let mut o = with_more(size, (10.0, 10.0));
            let n = o.menu.as_ref().unwrap().more.as_ref().unwrap().2.items.len();
            let c = o.menu.as_ref().unwrap().places(size).1.unwrap().card;
            o.pointer = Some(c.center());
            let shown = |o: &Osd| {
                let rows = o.menu.as_ref().unwrap().places(size).1.unwrap().rows;
                (rows[0].0, rows[rows.len() - 1].0)
            };
            assert_eq!(shown(&o).0, 0);
            o.scroll_menu(1000);
            assert_eq!(shown(&o).1, n - 1);
            o.scroll_menu(-1000);
            o.enter_more();
            for _ in 0..n {
                let at = o.menu.as_ref().unwrap().more.as_ref().unwrap().2.chosen.unwrap();
                assert!((shown(&o).0..=shown(&o).1).contains(&at), "{size:?}: {at}");
                o.step_menu(true);
            }
        }
    }

    #[test]
    fn arrow_keys_go_round_and_in_and_out() {
        let mut o = open((1280.0, 720.0), (0.0, 0.0));
        o.step_menu(false);
        assert_eq!(o.menu_choice(), Some(Do::Quit));
        o.step_menu(true);
        assert_eq!(o.menu_choice(), Some(Do::Open));
        o.open_more(tab::PICTURE);
        o.fill_menu(first(false, false), long());
        assert_eq!(o.menu_choice(), Some(Do::More(tab::PICTURE)));
        o.enter_more();
        // Past the title.
        assert_eq!(o.menu_choice(), Some(Do::Choose(Setting::Speed, 0)));
        o.step_menu(false);
        assert_eq!(o.menu_choice(), Some(Do::Choose(Setting::Speed, 29)));
        assert!(o.close_more() && !o.close_more());
        assert_eq!(o.menu_choice(), Some(Do::More(tab::PICTURE)));
        assert!(o.close_panels() && o.menu.is_none());
    }

    #[test]
    fn the_pointer_opens_what_belongs_to_an_item() {
        let size = (1280.0, 720.0);
        let mut o = open(size, (100.0, 100.0));
        let row = |o: &Osd, i| o.menu.as_ref().unwrap().places(size).0.unwrap().row(i).unwrap();
        o.point_menu(row(&o, 3).center());
        assert_eq!(o.menu.as_ref().unwrap().about(), Some(tab::PICTURE));
        o.fill_menu(first(false, false), long());
        let to = o.menu.as_ref().unwrap().places(size).1.unwrap();
        // Slanting over the item below on the way there keeps it open.
        let below = row(&o, 4);
        o.point_menu((below.center().0 + 60.0, below.y + 3.0));
        assert_eq!(o.menu.as_ref().unwrap().about(), Some(tab::PICTURE));
        o.point_menu(to.row(3).unwrap().center());
        assert_eq!(o.menu_choice(), Some(Do::Choose(Setting::Speed, 2)));
        // Going back to another item closes it.
        o.point_menu(row(&o, 9).center());
        assert_eq!((o.menu.as_ref().unwrap().about(), o.menu_choice()), (None, Some(Do::Fullscreen)));
        // Straight down to the next one changes it.
        o.point_menu(row(&o, 3).center());
        o.fill_menu(first(false, false), long());
        o.point_menu(row(&o, 4).center());
        assert_eq!(o.menu.as_ref().unwrap().about(), Some(tab::SOUND));
    }

    /// No item only leads to the settings but the one that says so.
    #[test]
    fn items_do_their_work_themselves() {
        let settings = first(false, false).into_iter().filter(|i| i.act == Do::Settings).count();
        assert_eq!(settings, 1);
        assert!(turns().iter().all(|i| i.act.stays()));
    }
}
