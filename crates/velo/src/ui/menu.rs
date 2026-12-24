//! The menu of the right mouse button: everything the player can do that is
//! worth finding without knowing its key.

use velo_render::ui::{Icon, Painter, Rect};

use super::panel::tab;
use super::theme::*;
use super::{Hit, Osd};
use crate::lang::t;

const WIDTH: f32 = 268.0;
const INSET: f32 = 6.0;
const ITEM_H: f32 = 32.0;
const LINE_H: f32 = 9.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Do {
    Open,
    NewWindow,
    /// Opens a tab of the settings.
    Tab(u8),
    List,
    Range,
    Shot,
    Fullscreen,
    Info,
    Keys,
    Quit,
}

struct Item {
    act: Do,
    icon: Icon,
    key: &'static str,
    /// A line above it.
    apart: bool,
}

const fn item(act: Do, icon: Icon, key: &'static str, apart: bool) -> Item {
    Item { act, icon, key, apart }
}

const ITEMS: [Item; 13] = [
    item(Do::Open, Icon::Folder, "Ctrl+O", false),
    item(Do::NewWindow, Icon::Maximize, "Ctrl+N", false),
    item(Do::Tab(tab::PLAYBACK), Icon::Speed, "", true),
    item(Do::Tab(tab::PICTURE), Icon::Picture, "", false),
    item(Do::Tab(tab::SOUND), Icon::VolumeHigh, "", false),
    item(Do::Tab(tab::SUBTITLES), Icon::Subtitles, "", false),
    item(Do::List, Icon::List, "Tab", true),
    item(Do::Range, Icon::Range, "B", false),
    item(Do::Shot, Icon::Camera, "C", false),
    item(Do::Fullscreen, Icon::Fullscreen, "F", true),
    item(Do::Info, Icon::Info, "I", false),
    item(Do::Keys, Icon::Keyboard, "F1", false),
    item(Do::Quit, Icon::Close, "Q", false),
];

fn name(d: Do) -> &'static str {
    match d {
        Do::Open => t().open_video,
        Do::NewWindow => t().new_window,
        Do::Tab(tab::PLAYBACK) => t().tab_playback,
        Do::Tab(tab::PICTURE) => t().tab_picture,
        Do::Tab(tab::SOUND) => t().tab_sound,
        Do::Tab(_) => t().tab_subtitles,
        Do::List => t().menu_list,
        Do::Range => t().menu_range,
        Do::Shot => t().menu_shot,
        Do::Fullscreen => t().menu_fullscreen,
        Do::Info => t().menu_info,
        Do::Keys => t().keys,
        Do::Quit => t().quit,
    }
}

/// An open menu.
#[derive(Clone, Copy, Debug)]
pub struct Menu {
    /// Where it was asked for.
    at: (f32, f32),
    /// The item chosen with the arrow keys.
    pub chosen: Option<usize>,
}

/// The menu itself and its items.
fn layout((w, h): (f32, f32), at: (f32, f32)) -> (Rect, [Rect; ITEMS.len()]) {
    let lines = ITEMS.iter().filter(|i| i.apart).count() as f32;
    let full = ITEMS.len() as f32 * ITEM_H + lines * LINE_H + 2.0 * INSET;
    // Low windows squeeze it.
    let k = ((h - 16.0) / full).min(1.0);
    let (mw, mh) = (WIDTH.min(w - 16.0), full * k);
    // To the left of the pointer when there is no room on its right.
    let x = if at.0 + mw + 8.0 <= w { at.0 } else { at.0 - mw };
    let menu = Rect::new(x.clamp(8.0, (w - mw - 8.0).max(8.0)), at.1.clamp(8.0, (h - mh - 8.0).max(8.0)), mw, mh);
    let mut y = menu.y + INSET * k;
    let items = std::array::from_fn(|i| {
        if ITEMS[i].apart {
            y += LINE_H * k;
        }
        y += ITEM_H * k;
        Rect::new(menu.x + INSET, y - ITEM_H * k, menu.w - 2.0 * INSET, ITEM_H * k)
    });
    (menu, items)
}

impl Osd {
    pub fn open_menu(&mut self, at: (f32, f32)) {
        self.close_panels();
        self.menu = Some(Menu { at, chosen: None });
    }

    /// Moves the choice made with the keys.
    pub fn step_menu(&mut self, down: bool) {
        if let Some(m) = &mut self.menu {
            let n = ITEMS.len();
            m.chosen = Some(match (m.chosen, down) {
                (None, true) => 0,
                (None, false) => n - 1,
                (Some(i), true) => (i + 1) % n,
                (Some(i), false) => (i + n - 1) % n,
            });
        }
    }

    /// What item `i` does.
    pub fn menu_item(i: usize) -> Option<Do> {
        ITEMS.get(i).map(|i| i.act)
    }

    pub(super) fn hit_menu(&self, m: &Menu, x: f32, y: f32) -> Option<Hit> {
        let (menu, items) = layout(self.size, m.at);
        match items.iter().position(|r| r.contains(x, y)) {
            Some(i) => Some(Hit::Menu(i)),
            None => menu.contains(x, y).then_some(Hit::Panel),
        }
    }

    pub(super) fn paint_menu(&self, p: &mut Painter, m: &Menu, a: f32) {
        let (menu, rects) = layout(self.size, m.at);
        card(p, menu, a);
        for (i, (item, r)) in ITEMS.iter().zip(&rects).enumerate() {
            if item.apart {
                let gap = r.y - rects[i - 1].y - rects[i - 1].h;
                p.rect(Rect::new(r.x + 8.0, r.y - gap / 2.0 - 0.5, r.w - 16.0, 1.0), 0.0, white(0.1 * a));
            }
            if self.hover == Hit::Menu(i) || m.chosen == Some(i) {
                p.rect(*r, 8.0, white(0.11 * a));
            }
            let size = (r.h * 0.42).min(13.5);
            let base = r.center().1 + size * 0.36;
            p.icon(item.icon, (r.x + 18.0, r.center().1), r.h * 0.56, white(0.8 * a));
            let end = r.x + r.w - 10.0;
            let right = if item.key.is_empty() {
                p.icon(Icon::More, (end - 5.0, r.center().1), r.h * 0.5, white(0.45 * a));
                18.0
            } else {
                let tw = p.measure(item.key, size * 0.9);
                p.text(end - tw, base, item.key, size * 0.9, white(0.45 * a));
                tw + 10.0
            };
            let x = r.x + 38.0;
            p.text_fit(x, base, name(item.act), size, end - right - x, white(0.94 * a));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_menu_stays_on_screen_and_its_items_are_hit() {
        for size in [(1280.0, 720.0), (640.0, 360.0), (240.0, 135.0)] {
            for at in [(0.0, 0.0), (size.0 / 2.0, size.1 / 2.0), (size.0, size.1)] {
                let mut o = Osd::new();
                o.size = size;
                o.open_menu(at);
                let (menu, items) = layout(size, at);
                assert!(
                    menu.x >= 0.0 && menu.x + menu.w <= size.0 && menu.y >= 0.0 && menu.y + menu.h <= size.1 + 0.01
                );
                for (i, r) in items.iter().enumerate() {
                    assert_eq!(o.hit(r.center().0, r.center().1), Hit::Menu(i));
                    assert!(Osd::menu_item(i).is_some());
                }
                assert!(r_inside(menu, items[ITEMS.len() - 1]));
            }
        }
    }

    fn r_inside(o: Rect, i: Rect) -> bool {
        i.y + i.h <= o.y + o.h + 0.01
    }

    #[test]
    fn arrow_keys_go_round() {
        let mut o = Osd::new();
        o.open_menu((0.0, 0.0));
        o.step_menu(false);
        assert_eq!(o.menu.unwrap().chosen, Some(ITEMS.len() - 1));
        o.step_menu(true);
        assert_eq!(o.menu.unwrap().chosen, Some(0));
        assert!(o.close_panels() && o.menu.is_none());
    }
}
