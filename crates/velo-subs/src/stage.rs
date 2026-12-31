//! What is on the screen at the moment. Pictures of cues are drawn once and
//! kept while they stay the same; moving and fading is done without drawing
//! them again.

use velo_core::Micros;

use crate::cue::{Cue, Subtitles};
use crate::draw::{Drawn, Layout, Picture, draw, new_id};
use crate::fonts::{Fonts, Wanted};
use crate::shape::point;
use crate::style::{Event, Fade, Look, Path, Style, read};

/// The next cue is drawn this long before it is seen, when there is time.
const AHEAD: Micros = 700_000;
/// No picture is larger on any side: more than graphics cards can take, and
/// more than anyone sees.
pub const LARGEST: f32 = 4096.0;
/// The size of the screen in files that do not say.
const OLD_SCREEN: (f32, f32) = (384.0, 288.0);

/// What subtitles are drawn on. All but `source` is in pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Screen {
    pub window: (f32, f32),
    /// The video in the window: left, top, right and bottom.
    pub video: [f32; 4],
    /// The size of the video itself.
    pub source: (u32, u32),
    /// Pixels in a unit of the interface.
    pub scale: f32,
    /// How large the viewer wants the text, 1 for as it is.
    pub size: f32,
    /// Whether the viewer wants a dark box behind it.
    pub boxed: bool,
}

/// A picture and how it is to be shown.
#[derive(Clone, Copy)]
pub struct Shown<'a> {
    pub picture: &'a Picture,
    /// Its left upper corner in the window, in pixels.
    pub at: (f32, f32),
    /// How many times larger it is shown than it is.
    pub scale: f32,
    pub alpha: f32,
    /// The only part of the window it may be seen in.
    pub within: Option<[f32; 4]>,
}

/// How a cue looks at a time: always the same between two changes.
#[derive(Clone, Copy, PartialEq)]
enum Phase {
    After(usize),
    /// In the middle of a change, at this many microseconds.
    At(Micros),
}

/// A cue that has been drawn.
struct Held {
    cue: u64,
    phase: Phase,
    changes: Vec<(f32, f32)>,
    drawn: Drawn,
    path: Option<Path>,
    fade: Option<Fade>,
    /// 0 at the bottom, 1 in the middle, 2 at the top.
    height: u8,
    layer: i32,
    unit: (f32, f32),
    /// How far it has made room for others, once it is on.
    moved: Option<f32>,
}

#[derive(Default)]
pub struct Stage {
    screen: Option<Screen>,
    held: Vec<Held>,
}

fn phase(changes: &[(f32, f32)], t: Micros) -> Phase {
    let ms = t as f32 / 1000.0;
    if changes.iter().any(|c| c.0 <= ms && ms < c.1) {
        return Phase::At(t);
    }
    Phase::After(changes.iter().filter(|c| c.1 <= ms).count())
}

/// How text looks that does not say so itself.
fn plain(s: &Screen) -> (Style, Layout) {
    // As large as is easy to read from where one sits.
    let size = (s.window.1 / s.scale * 0.042).clamp(16.0, 46.0) * s.size * s.scale;
    let border = if s.boxed {
        size * 0.32
    } else {
        (size * 0.055).max(s.scale)
    };
    let base = Style::default();
    let style = Style {
        look: Look {
            font: Wanted {
                family: "".into(),
                weight: 400,
                italic: false,
            },
            size: size * 1.21,
            colors: [
                [1.0; 4],
                [1.0; 4],
                [0.0, 0.0, 0.0, if s.boxed { 0.62 } else { 0.85 }],
                [0.0; 4],
            ],
            border: if s.boxed { (border, 0.0) } else { (border, border) },
            shadow: (0.0, 0.0),
            boxed: s.boxed,
            ..base.look
        },
        margins: [
            s.window.0 * 0.07,
            s.window.0 * 0.07,
            (s.window.1 * 0.055).max(18.0 * s.scale),
        ],
        ..base
    };
    let layout = Layout {
        origin: point(0.0, 0.0),
        unit: (1.0, 1.0),
        pen: 1.0,
        room: [0.0, 0.0, s.window.0, s.window.1],
        window: s.window,
        leading: size * 0.055,
        radius: size * 0.18,
    };
    (style, layout)
}

/// What the viewer likes, for text that is not a part of the picture.
fn adjust(event: &mut Event, s: &Screen) {
    if event.path.is_some() || event.center.is_some() || event.clip.is_some() {
        return;
    }
    for look in event
        .runs
        .iter_mut()
        .map(|r| &mut r.look)
        .filter(|l| l.shapes.is_none())
    {
        look.size *= s.size;
        look.spacing *= s.size;
        for side in [
            &mut look.border.0,
            &mut look.border.1,
            &mut look.shadow.0,
            &mut look.shadow.1,
        ] {
            *side *= s.size;
        }
        if s.boxed {
            look.boxed = true;
            look.colors[2] = [0.0, 0.0, 0.0, 0.62];
            (look.border, look.shadow) = ((look.size * 0.26, 0.0), (0.0, 0.0));
        }
    }
}

fn hold(cue: &Cue, subs: &Subtitles, at: Micros, screen: &Screen, fonts: &mut Fonts) -> Held {
    if let Some(image) = &cue.line.image {
        let drawn = image.draw(screen, new_id());
        let middle = screen.video[1] + screen.video[3];
        return Held {
            cue: cue.id,
            phase: Phase::After(0),
            changes: Vec::new(),
            path: None,
            fade: None,
            // Up from the controls, or not.
            height: if drawn.block[1] + drawn.block[3] > middle { 0 } else { 2 },
            layer: 0,
            unit: (1.0, 1.0),
            // It is where the file wants it.
            moved: Some(0.0),
            drawn,
        };
    }
    let (t, long) = (at as f32 / 1000.0, (cue.end - cue.start) as f32 / 1000.0);
    let (event, margins, layout, layer) = match &cue.line.ass {
        None => {
            let (style, layout) = plain(screen);
            let margins = style.margins;
            (
                read(&cue.line.text, &Default::default(), style, t, long),
                margins,
                layout,
                0,
            )
        }
        Some(ass) => {
            let script = &subs.script;
            let size = script.size.unwrap_or(OLD_SCREEN);
            let v = screen.video;
            let unit = ((v[2] - v[0]) / size.0, (v[3] - v[1]) / size.1);
            let pen = if script.scaled_border || screen.source.1 == 0 {
                unit.1
            } else {
                (v[3] - v[1]) / screen.source.1 as f32
            };
            let style = script.style(&ass.style);
            let margins = [0, 1, 2].map(|i| {
                if ass.margins[i] != 0.0 {
                    ass.margins[i]
                } else {
                    style.margins[i]
                }
            });
            let layout = Layout {
                origin: point(v[0], v[1]),
                unit,
                pen,
                // Only what of the video is in the window.
                room: [
                    v[0].max(0.0),
                    v[1].max(0.0),
                    v[2].min(screen.window.0),
                    v[3].min(screen.window.1),
                ],
                window: screen.window,
                leading: 0.0,
                radius: 0.0,
            };
            let mut event = read(&cue.line.text, script, style, t, long);
            adjust(&mut event, screen);
            (event, margins, layout, ass.layer)
        }
    };
    Held {
        cue: cue.id,
        phase: phase(&event.changes, at),
        drawn: draw(&event, margins, t, &layout, fonts),
        changes: event.changes,
        path: event.path,
        fade: event.fade,
        height: (event.align.clamp(1, 9) - 1) / 3,
        layer,
        unit: layout.unit,
        moved: None,
    }
}

impl Stage {
    /// Draws what is to be seen at `t`. Text at the bottom goes up as far as
    /// it has to for `lift` pixels to stay free there.
    pub fn show(
        &mut self,
        subs: &Subtitles,
        t: Micros,
        screen: &Screen,
        lift: f32,
        fonts: &mut Fonts,
    ) -> Vec<Shown<'_>> {
        let k = (LARGEST / screen.window.0.max(screen.window.1)).min(1.0);
        let screen = &Screen {
            window: (screen.window.0 * k, screen.window.1 * k),
            video: screen.video.map(|v| v * k),
            scale: screen.scale * k,
            ..*screen
        };
        let lift = lift * k;
        if self.screen != Some(*screen) {
            self.screen = Some(*screen);
            self.held.clear();
        }
        let cues = subs.at(t);
        let next = subs.next(t).filter(|c| c.start - t < AHEAD);
        self.held
            .retain(|h| cues.iter().copied().chain(next).any(|c| c.id == h.cue));
        let mut drew = false;
        for cue in &cues {
            let at = t - cue.start;
            let old = self.held.iter().position(|h| h.cue == cue.id);
            if old.is_none_or(|i| self.held[i].phase != phase(&self.held[i].changes, at)) {
                let mut new = hold(cue, subs, at, screen, fonts);
                drew = true;
                match old {
                    Some(i) => {
                        new.moved = self.held[i].moved;
                        self.held[i] = new;
                    }
                    None => self.held.push(new),
                }
            }
        }
        if let Some(c) = next.filter(|c| !drew && !self.held.iter().any(|h| h.cue == c.id)) {
            self.held.push(hold(c, subs, 0, screen, fonts));
        }
        for cue in &cues {
            self.make_room(cue.id);
        }

        // Up from the controls, all together so that they stay apart.
        let free = screen.window.1 - lift;
        let low = |h: &&Held| h.moved.is_some() && h.path.is_none() && h.height == 0;
        let up = if lift > 0.0 {
            self.held
                .iter()
                .filter(low)
                .map(|h| h.drawn.block[3] + h.moved.unwrap_or(0.0) - free)
                .fold(0.0, f32::max)
                .round()
        } else {
            0.0
        };
        let held = |c: &&Cue| self.held.iter().find(|h| h.cue == c.id).map(|h| (h, t - c.start));
        let shown = cues
            .iter()
            .filter_map(held)
            .filter_map(|(h, at)| h.shown(at as f32 / 1000.0, up));
        shown
            .map(|s| Shown {
                at: (s.at.0 / k, s.at.1 / k),
                scale: 1.0 / k,
                within: s.within.map(|b| b.map(|v| v / k)),
                ..s
            })
            .collect()
    }

    /// Moves a new cue out of the way of those that are there already.
    fn make_room(&mut self, id: u64) {
        let Some(i) = self.held.iter().position(|h| h.cue == id && h.moved.is_none()) else {
            return;
        };
        let new = &self.held[i];
        let mut by = 0.0;
        if new.path.is_none() {
            let b = new.drawn.block;
            let others: Vec<[f32; 4]> = self
                .held
                .iter()
                .filter(|h| h.path.is_none() && h.layer == new.layer)
                .filter_map(|h| {
                    h.moved.map(|m| {
                        [
                            h.drawn.block[0],
                            h.drawn.block[1] + m,
                            h.drawn.block[2],
                            h.drawn.block[3] + m,
                        ]
                    })
                })
                .collect();
            for _ in 0..others.len() {
                // A pixel is not much of an overlap.
                let meets =
                    |o: &&[f32; 4]| o[0] < b[2] && b[0] < o[2] && o[1] + 1.0 < b[3] + by && b[1] + by + 1.0 < o[3];
                let Some(o) = others.iter().find(meets) else { break };
                by = if new.height == 2 { o[3] - b[1] } else { o[1] - b[3] };
            }
        }
        self.held[i].moved = Some(by.round());
    }
}

impl Held {
    fn shown(&self, t: f32, up: f32) -> Option<Shown<'_>> {
        let picture = self.drawn.picture.as_ref()?;
        let (mut x, mut y) = (
            picture.area.x0 as f32,
            picture.area.y0 as f32 + self.moved.unwrap_or(0.0),
        );
        match self.path {
            Some(p) if p.from != p.to => {
                let part = ((t - p.when.0) / (p.when.1 - p.when.0).max(1e-3)).clamp(0.0, 1.0);
                x += (p.to.x - p.from.x) * part * self.unit.0;
                y += (p.to.y - p.from.y) * part * self.unit.1;
            }
            None if self.height == 0 => y -= up,
            _ => {}
        }
        let alpha = self.fade.map_or(1.0, |f| f.alpha(t).clamp(0.0, 1.0));
        (alpha > 0.0).then_some(Shown {
            picture,
            at: (x, y),
            scale: 1.0,
            alpha,
            within: self.drawn.within,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fonts::tests::OWN_FONT;

    const SCREEN: Screen = Screen {
        window: (640.0, 360.0),
        video: [0.0, 0.0, 640.0, 360.0],
        source: (1280, 720),
        scale: 1.0,
        size: 1.0,
        boxed: false,
    };

    /// A script for a screen of 320 by 180 with these cues, all of them on
    /// for ten seconds.
    fn script(cues: &[&str]) -> Subtitles {
        let mut s =
            "[Script Info]\nPlayResX: 320\nPlayResY: 180\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, Outline, \
                     Shadow, MarginL, MarginR, MarginV, Alignment\nStyle: Default,,20,1,0,10,10,10,2\n[Events]\n\
                     Format: Layer, Start, End, Style, Text\n"
                .to_string();
        for (i, c) in cues.iter().enumerate() {
            s.push_str(&format!("Dialogue: 0,0:00:0{i}.00,0:00:10.00,Default,{c}\n"));
        }
        Subtitles::parse(&s)
    }

    /// Left, top, right and bottom of what is seen at `t` seconds.
    fn seen(stage: &mut Stage, subs: &Subtitles, t: f64, screen: &Screen, lift: f32) -> Vec<[f32; 4]> {
        let mut fonts = Fonts::new(OWN_FONT, Vec::new());
        let shown = stage.show(subs, (t * 1e6) as Micros, screen, lift, &mut fonts);
        shown
            .iter()
            .map(|s| {
                let a = s.picture.area;
                assert_eq!(s.picture.rgba.len(), a.width() * a.height() * 4);
                [
                    s.at.0,
                    s.at.1,
                    s.at.0 + a.width() as f32 * s.scale,
                    s.at.1 + a.height() as f32 * s.scale,
                ]
            })
            .collect()
    }

    #[test]
    fn pictures_make_room_for_the_controls() {
        use crate::image::{Bitmap, Image};
        let at = |y| {
            let map = Bitmap::of(&[0; 800], 40, 20).unwrap().into();
            let image = Image { screen: Some((1280, 720)), square: true, at: (600, y), map, colors: [[255; 4]].into() };
            crate::Cue::image(0, 5_000_000, image)
        };
        let mut subs = Subtitles::pictures(String::new());
        subs.add(at(20));
        subs.add(at(680));
        let mut stage = Stage::default();
        let still = seen(&mut stage, &subs, 1.0, &SCREEN, 0.0);
        assert_eq!(still, [[300.0, 10.0, 320.0, 20.0], [300.0, 340.0, 320.0, 350.0]]);
        let lifted = seen(&mut stage, &subs, 1.0, &SCREEN, 50.0);
        assert_eq!(lifted[0], [300.0, 10.0, 320.0, 20.0]);
        assert!(lifted[1][3] <= 310.0, "{lifted:?}");
    }

    fn near(a: f32, b: f32) -> bool {
        (a - b).abs() <= 4.0
    }

    #[test]
    fn text_is_where_the_script_says() {
        let at = |text: &str| seen(&mut Stage::default(), &script(&[text]), 1.0, &SCREEN, 0.0)[0];
        // The middle of the bottom, 10 of 180 lines above it. Letters do not
        // go down all the way.
        let b = at("HHHH");
        assert!(near(b[0] + b[2], 640.0) && b[3] < 341.0 && b[3] > 325.0, "{b:?}");
        let b = at("{\\an7}HHHH");
        assert!(near(b[0], 20.0) && b[1] > 18.0 && b[1] < 32.0, "{b:?}");
        let b = at("{\\an9\\pos(200,90)}HHHH");
        assert!(near(b[2], 400.0) && b[1] > 178.0, "{b:?}");
        // Shapes are as large as they say, and turn around their place.
        let shape = "{\\p1\\bord0\\an7\\pos(50,60)TURN}m 0 0 l 40 0 40 10 0 10";
        let b = at(&shape.replace("TURN", ""));
        assert!(
            b.iter()
                .zip([100.0, 120.0, 180.0, 140.0])
                .all(|(b, to)| (b - to).abs() <= 1.0),
            "{b:?}"
        );
        let b = at(&shape.replace("TURN", "\\frz90"));
        assert!(
            near(b[0], 100.0) && near(b[1], 40.0) && near(b[2], 120.0) && near(b[3], 120.0),
            "{b:?}"
        );
    }

    #[test]
    fn lines_that_are_on_together_stay_apart() {
        let subs = script(&["first", "second", "{\\an8}up", "{\\pos(160,170)}sign", "{\\an8}third"]);
        let mut stage = Stage::default();
        let before = seen(&mut stage, &subs, 0.5, &SCREEN, 0.0);
        let all = seen(&mut stage, &subs, 4.5, &SCREEN, 0.0);
        assert_eq!((before.len(), all.len(), before[0]), (1, 5, all[0]));
        assert!(all[1][3] <= all[0][1] + 6.0, "{all:?}");
        assert!(all[4][1] >= all[2][3] - 6.0 && all[4][1] < 100.0, "{all:?}");
        // Up from the controls, but only what is at the bottom.
        let up = seen(&mut stage, &subs, 4.5, &SCREEN, 100.0);
        assert!(up[0][3] < 262.0 && up[1][3] < up[0][1] + 6.0, "{up:?}");
        assert_eq!(up[2..], all[2..]);
    }

    #[test]
    fn movement_and_fading_need_no_new_pictures() {
        let subs = script(&["{\\move(50,50,150,50,0,4000)\\fad(0,1000)}x", "{\\k100}a{\\k100}b"]);
        let (mut stage, mut fonts) = (Stage::default(), Fonts::new(OWN_FONT, Vec::new()));
        let mut look = |t: f64| {
            let s = stage.show(&subs, (t * 1e6) as Micros, &SCREEN, 0.0, &mut fonts);
            s.iter().map(|s| (s.picture.id, s.at.0, s.alpha)).collect::<Vec<_>>()
        };
        let (a, b, c) = (look(1.0), look(2.0), look(9.5));
        assert!(a[0].0 == b[0].0 && b[0].0 == c[0].0);
        assert!(
            (b[0].1 - a[0].1 - 50.0).abs() < 0.1 && (c[0].2 - 0.5).abs() < 0.01,
            "{a:?} {b:?} {c:?}"
        );
        // Syllables change once each.
        let ids: Vec<u64> = [1.5, 1.9, 2.1, 2.9, 3.1, 8.0].iter().map(|t| look(*t)[1].0).collect();
        assert!(ids[0] == ids[1] && ids[1] != ids[2] && ids[2] == ids[3], "{ids:?}");
    }

    #[test]
    fn text_that_has_no_looks_is_drawn_as_the_viewer_likes() {
        let long =
            "00:00.000 --> 00:09.000\nA line that is much too long for a window that is only this wide, so it is cut\n";
        let subs = Subtitles::parse(long);
        let high = |screen: &Screen| {
            let b = seen(&mut Stage::default(), &subs, 1.0, screen, 0.0);
            assert_eq!(b.len(), 1);
            assert!(
                b[0][0] >= 0.0 && b[0][2] <= screen.window.0 && b[0][3] <= screen.window.1 - 16.0,
                "{b:?}"
            );
            b[0][3] - b[0][1]
        };
        let (usual, large) = (high(&SCREEN), high(&Screen { size: 1.5, ..SCREEN }));
        assert!(usual > 36.0 && usual < 60.0 && large > usual * 1.4, "{usual} {large}");
        high(&Screen { boxed: true, ..SCREEN });
        // More pixels than a picture may have.
        let huge = Screen {
            window: (8192.0, 4608.0),
            scale: 2.0,
            ..SCREEN
        };
        high(&huge);
    }

    #[test]
    fn damaged_scripts_do_no_harm() {
        let marks = [
            "\\an5",
            "\\pos(100,50)",
            "\\move(0,0,300,100,0,500)",
            "\\org(9,9)",
            "\\frz33",
            "\\frx70",
            "\\fry-80",
            "\\fax1",
            "\\bord9",
            "\\shad5",
            "\\blur3",
            "\\be2",
            "\\fscx300",
            "\\fsp9",
            "\\fs90",
            "\\t(0,900,\\fs5\\frz900)",
            "\\clip(1,1,99,99)",
            "\\p2",
            "\\p0",
            "\\iclip(2,m 0 0 l 99 0 9 99)",
            "\\k20",
            "\\kf90",
            "\\ko10",
            "\\q1",
            "\\q2",
            "\\u1\\s1",
            "\\b1",
            "\\i1",
            "\\r",
            "\\c&H12345678&",
            "\\alpha&H80&",
            "\\fad(100,100)",
            "\\pbo-20",
            "\\xbord7\\ybord0",
        ];
        let words = [
            "Salom ",
            "дунё",
            "\\N",
            "\\h",
            "m 0 0 l 50 0 50 50 b 1 2 3 4 5 6",
            " s 1 2 3 4 5 6 7 8 c",
            "{",
            "}",
            "日本",
            "a long line of words ",
        ];
        let mut seed = 3u32;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as usize % n
        };
        let mut fonts = Fonts::new(OWN_FONT, Vec::new());
        for _ in 0..300 {
            let mut text = String::new();
            for _ in 0..next(12) {
                match next(3) {
                    0 => text.push_str(words[next(words.len())]),
                    _ => text.push_str(&format!("{{{}}}", marks[next(marks.len())])),
                }
            }
            let mut bytes = text.into_bytes();
            for _ in 0..next(4) {
                if !bytes.is_empty() {
                    let (at, any) = (next(bytes.len()), b"0123456789-.,()\\{}&HmlN ");
                    bytes[at] = any[next(any.len())];
                }
            }
            let subs = script(&[&String::from_utf8_lossy(&bytes)]);
            let mut stage = Stage::default();
            for t in [0, 400_000, 9_950_000] {
                for s in stage.show(&subs, t, &SCREEN, 20.0, &mut fonts) {
                    assert!(
                        s.at.0.is_finite()
                            && s.at.1.is_finite()
                            && s.picture.rgba.len() == s.picture.area.width() * s.picture.area.height() * 4
                    );
                }
            }
        }
    }
}
