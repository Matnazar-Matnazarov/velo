//! Pictures of the interface, for looking at it without opening a window:
//!
//! ```sh
//! VELO_UI_SHOTS=/tmp/ui cargo test --release -p velo gallery -- --ignored
//! ```
//!
//! `VELO_UI_LANG=en` chooses the language, and `VELO_UI_BACKDROP=frame.png`
//! (8-bit RGB, 1475x830) puts a real picture behind the controls.

use super::*;
use crate::lang::{self, Lang, t};
use velo_render::ui::{Icon, TILE};
use velo_subs::{Fonts, Screen, Stage, Subtitles};

const MIN: Micros = 60_000_000;

/// Subtitles that use what SubStation has to offer.
const SIGNS: &str = "[Script Info]
PlayResX: 1280
PlayResY: 720
ScaledBorderAndShadow: yes

[V4+ Styles]
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Alignment, \
        Outline, Shadow, BorderStyle, MarginL, MarginR, MarginV
Style: Default,,52,&H00FFFFFF,&H0000D7FF,&H00301808,&H90000000,-1,2,3,2,1,60,60,40
Style: Song,,40,&H0080FFFF,&H00FFFFFF,&H00602060,&H90000000,0,8,2,0,1,60,60,30

[Events]
Format: Layer, Start, End, Style, Text
Dialogue: 0,0:00:00.00,0:00:09.00,Default,The {\\i1}oldest{\\i0} road leads\\Nto the {\\c&H40A0FF&}lighthouse{\\r}.
Dialogue: 0,0:00:00.00,0:00:09.00,Song,{\\k40}Far {\\kf120}away {\\k60}from here
Dialogue: 1,0:00:00.00,0:00:09.00,Default,{\\an7\\pos(130,250)\\p1\\frz8\\c&H4060A0&\\3c&H203050&}\
        m 0 0 l 300 0 340 45 300 90 0 90{\\p0}
Dialogue: 2,0:00:00.00,0:00:09.00,Default,{\\an7\\pos(165,262)\\org(130,250)\\frz8\\fs46\\bord0\\shad0}To the sea
Dialogue: 1,0:00:00.00,0:00:09.00,Default,{\\an5\\pos(1030,330)\\fry-40\\blur6\\bord5\\3c&HC06020&}Open
";

/// Size and RGBA pixels.
type Pixels = ((u32, u32), Vec<u8>);

/// The picture to lay behind the controls, as large as it is.
fn film() -> Option<&'static Pixels> {
    static FILM: std::sync::OnceLock<Option<Pixels>> = std::sync::OnceLock::new();
    FILM.get_or_init(read_film).as_ref()
}

fn read_film() -> Option<Pixels> {
    let path = std::env::var_os("VELO_UI_BACKDROP")?;
    let mut r = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(path).unwrap())).read_info().unwrap();
    let mut rgb = vec![0; r.output_buffer_size().unwrap()];
    let info = r.next_frame(&mut rgb).unwrap();
    let rgba = rgb.as_chunks::<3>().0.iter().flat_map(|&[r, g, b]| [r, g, b, 255]).collect();
    Some(((info.width, info.height), rgba))
}

/// [`film`] at another size, or a drawn one without it.
fn backdrop((w, h): (u32, u32)) -> Vec<u8> {
    let Some(&((fw, fh), ref rgba)) = film() else { return drawn((w, h)) };
    let at = |x: u32, y: u32| ((y * fh / h * fw + x * fw / w) * 4) as usize;
    (0..h).flat_map(|y| (0..w).map(move |x| (x, y))).flat_map(|(x, y)| rgba[at(x, y)..][..4].to_vec()).collect()
}

/// Something like a film: bright, dark and colourful parts.
fn drawn((w, h): (u32, u32)) -> Vec<u8> {
    let mut v = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let (fx, fy) = (x as f32 / w as f32, y as f32 / h as f32);
            let hill = 0.62 + 0.08 * (fx * 9.0).sin() + 0.05 * (fx * 23.0).sin();
            let sun = (1.0 - ((fx - 0.7) * 1.8).hypot(fy - 0.35) * 2.2).max(0.0);
            let c = if fy > hill {
                [0.10 + 0.1 * fx, 0.16, 0.20 - 0.1 * fy]
            } else {
                [0.95 * fy + 0.25 + sun, 0.45 + 0.25 * fy + sun * 0.8, 0.62 - 0.2 * fy + sun * 0.4]
            };
            v.extend(c.map(|c| (c.clamp(0.0, 1.0) * 255.0) as u8));
            v.push(255);
        }
    }
    v
}

fn save(name: &str, p: &mut Painter, (w, h): (f32, f32)) {
    let dir = std::path::PathBuf::from(std::env::var_os("VELO_UI_SHOTS").expect("VELO_UI_SHOTS=folder"));
    std::fs::create_dir_all(&dir).unwrap();
    let size = ((w * p.scale) as u32, (h * p.scale) as u32);
    match velo_render::draw_offscreen(p, size) {
        Some(s) => write(&dir.join(format!("{name}.png")), &s),
        None => eprintln!("skip: no GPU"),
    }
}

fn write(path: &std::path::Path, s: &velo_render::Shot) {
    let mut e = png::Encoder::new(std::fs::File::create(path).unwrap(), s.width, s.height);
    e.set_color(png::ColorType::Rgb);
    e.write_header().unwrap().write_image_data(&s.rgb).unwrap();
}

/// Draws the controls over the backdrop after `set` has arranged them.
fn shot(name: &str, size: (f32, f32), set: impl FnOnce(&mut Osd, &mut View)) {
    shot_with(name, size, "", set);
}

/// The same with `subtitles`, as they are after a second.
fn shot_with(name: &str, size: (f32, f32), subtitles: &str, set: impl FnOnce(&mut Osd, &mut View)) {
    let subs = Subtitles::parse(subtitles);
    let mut fonts = Fonts::new(velo_render::ui::FONT, crate::desktop::fonts());
    let mut stage = Stage::default();
    let (w, h) = (size.0 * 1.25, size.1 * 1.25);
    let video = [0.0, 0.0, w, h];
    let screen = Screen { window: (w, h), video, source: (1920, 1080), scale: 1.25, size: 1.0, boxed: false };
    let mut captions = |p: &mut Painter, lift: f32| {
        paint_captions(p, &stage.show(&subs, 1_000_000, &screen, lift * 1.25, &mut fonts));
    };
    let names: Vec<String> =
        (1..=40).map(|i| format!("Journey into space {i:02} - Towards the far stars 1080p.mkv")).collect();
    let chapters = [0, 14, 33, 61].map(|m| Chapter { start: m * MIN, title: format!("Chapter {m}") });
    let painter = || {
        let mut p = Painter::new();
        p.scale = 1.25;
        p.set_preview((512, 288), backdrop((512, 288)));
        p.set_tile(0, backdrop(TILE));
        p
    };
    let whole = Rect::new(0.0, 0.0, size.0, size.1);
    let mut o = Osd::new();
    let mut v = View {
        size,
        position: 27 * MIN + 14_000_000,
        duration: Some(83 * MIN),
        volume: 0.7,
        title: &names[2],
        subtitle: "1920\u{00d7}1080  \u{00b7}  H264  \u{00b7}  GPU  \u{00b7}  3 / 40",
        skip: 5,
        list: &names,
        list_at: Some(2),
        chapters: &chapters,
        speed: 1.0,
        waits: None,
        live: false,
        ..Default::default()
    };
    set(&mut o, &mut v);
    o.arrange(size, true, names.len(), &v.rows);
    let n = o.visible_items().len();
    v.covers = (0..n)
        .map(|i| Cover {
            tile: (i != 3).then_some(0),
            broken: i == 3,
            duration: Some(83 * MIN),
            size: Some((1920, 1080)),
        })
        .collect();
    let Some(&((w, h), ref film)) = film().filter(|(s, _)| *s == ((size.0 * 1.25) as u32, (size.1 * 1.25) as u32)) else {
        let mut p = painter();
        p.preview(whole, 0.0, 1.0);
        o.paint(&mut p, &v, captions);
        return save(name, &mut p, size);
    };
    // Pictures for the drawing are small, so a sharp film is put behind it
    // afterwards: what differs between black and white below is see-through.
    let mut over = |behind| {
        let mut p = painter();
        p.rect(whole, 0.0, behind);
        o.paint(&mut p, &v, &mut captions);
        velo_render::draw_offscreen(&mut p, (w, h))
    };
    let (Some(mut dark), Some(light)) = (over([0.0, 0.0, 0.0, 1.0]), over(white(1.0))) else { return eprintln!("skip: no GPU") };
    let behind = film.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]);
    for ((d, l), f) in dark.rgb.iter_mut().zip(&light.rgb).zip(behind) {
        let through = l.saturating_sub(*d) as u32;
        *d = (*d as u32 + through * f as u32 / 255).min(255) as u8;
    }
    let dir = std::path::PathBuf::from(std::env::var_os("VELO_UI_SHOTS").expect("VELO_UI_SHOTS=folder"));
    std::fs::create_dir_all(&dir).unwrap();
    write(&dir.join(format!("{name}.png")), &dark);
}

fn over(o: &mut Osd, r: Rect) {
    o.pointer = Some(r.center());
}

#[test]
#[ignore = "writes pictures to look at"]
fn gallery() {
    let chosen = std::env::var("VELO_UI_LANG").unwrap_or_default();
    lang::set(Lang::ALL.into_iter().find(|l| l.key() == chosen).or(Some(Lang::Uz)));
    let hd = (1180.0, 664.0);
    shot_with("bar", hd, "00:00.000 --> 00:09.000\nThis land is full of dragons.", |o, v| {
        over(o, layout(hd, true).seek);
        v.peek = Some((0, 16.0 / 9.0));
    });
    shot_with("subtitles", hd, SIGNS, |o, _| o.shown = 0.0);
    shot("bar-paused-tooltip", hd, |o, v| {
        (v.paused, v.speed, v.muted, v.subtitles_on, v.remaining) = (true, 1.25, true, true, true);
        over(o, layout(hd, true).shot);
    });
    let shapes = [t().aspect_fit, t().aspect_fill, t().aspect_stretch, "16:9", "4:3"];
    let picture = || {
        let mut v = turn_items();
        v.push(Item::new(Do::Title, t().aspect_row.split("  ").next().unwrap(), "Z").apart());
        v.extend((0u8..).zip(shapes).map(|(i, n)| Item::new(Do::Choose(Setting::Aspect, i), n, "").on(i == 0)));
        v.push(Item::new(Do::Zoom(1), t().zoom_in, "Ctrl +").icon(Icon::ZoomIn).apart());
        v.push(Item::new(Do::Zoom(-1), t().zoom_out, "Ctrl \u{2212}").icon(Icon::ZoomOut));
        v.push(Item::new(Do::Reset, t().picture_reset, "").icon(Icon::Picture));
        v
    };
    for (name, size, at) in [
        ("menu", hd, (300.0, 70.0)),
        ("menu-at-the-edge", hd, (1000.0, 500.0)),
        ("menu-low", (700.0, 360.0), (60.0, 60.0)),
        ("menu-narrow", (430.0, 400.0), (60.0, 30.0)),
    ] {
        shot(name, size, |o, _| {
            o.size = size;
            o.open_menu(at);
            o.fill_menu(first_menu(true, false), Vec::new());
            o.open_more(tab::PICTURE);
            o.fill_menu(first_menu(true, false), picture());
            o.enter_more();
        });
    }
    shot("bar-turned", hd, |o, v| {
        over(o, layout(hd, true).seek);
        (v.peek, v.turn) = (Some((0, 16.0 / 9.0)), Turn::RIGHT);
        v.loop_ab = Some((20 * MIN, Some(70 * MIN)));
        v.strip = [Some(0); STRIP];
    });
    shot("list", hd, |o, v| {
        (o.size, v.shuffle, v.repeat) = (hd, true, Repeat::One);
        o.toggle_list(Some(2), 40);
        o.pointer = Some((900.0, 250.0));
        v.preview = Some((1, (512, 288)));
    });
    let choices = |id, title: &str, names: &[&str], at| Row {
        id,
        title: title.into(),
        kind: Kind::Choices { names: names.iter().map(|s| s.to_string()).collect(), selected: Some(at) },
    };
    let slider = |id, title: &str, at, value: &str| Row {
        id,
        title: title.into(),
        kind: Kind::Slider { at, neutral: 0.5, value: value.into() },
    };
    shot("settings-picture", hd, |o, v| {
        o.toggle_tab(tab::PICTURE);
        v.rows = vec![
            choices(
                Setting::Aspect,
                t().aspect_row,
                &shapes,
                0,
            ),
            choices(Setting::Rotation, t().rotation_row, &["0°", "90°", "180°", "270°"], 0),
            choices(Setting::Mirror, t().mirror_row, &[t().off, t().on], 0),
            slider(Setting::Brightness, t().brightness, 0.62, "+12"),
            slider(Setting::Contrast, t().contrast, 0.5, "100"),
            slider(Setting::Saturation, t().saturation, 0.3, "60"),
        ];
    });
    shot("settings-playback", hd, |o, v| {
        o.toggle_tab(tab::PLAYBACK);
        let speeds = ["0.5×", "0.75×", "1×", "1.25×", "1.5×", "1.75×", "2×", "3×"];
        v.rows = vec![
            choices(Setting::Speed, t().speed_row, &speeds, 2),
            choices(
                Setting::Repeat,
                t().when_over,
                &[t().repeat_next, t().repeat_all, t().repeat_one, t().repeat_stop],
                0,
            ),
            choices(Setting::Shuffle, t().order_row, &[t().in_order, t().shuffle], 0),
        ];
    });
    shot("range", hd, |_, v| {
        v.loop_ab = Some((20 * MIN, Some(40 * MIN)));
        v.strip = [Some(0); STRIP];
        v.info = vec!["Video: 1920×1080 H264, h264/vaapi, zero-copy".into(), "GPU: Intel(R) UHD Graphics".into()];
    });
    shot("loading", hd, |_, v| v.waits = Some(1.3));
    shot("live", hd, |_, v| (v.live, v.duration, v.chapters) = (true, None, &[]));
    shot("help", hd, |o, _| o.toggle_help());
    shot("volume", hd, |o, v| {
        v.volume = 1.3;
        o.flash(Flash::Level(Icon::VolumeHigh, 1.3));
    });
    shot("narrow", (430.0, 300.0), |_, _| {});
    shot("smallest", (240.0, 135.0), |_, _| {});

    for (name, size, n) in
        [("welcome", (1180.0, 720.0), 7), ("welcome-empty", (900.0, 560.0), 0), ("welcome-small", (520.0, 480.0), 8)]
    {
        let mut p = Painter::new();
        p.scale = 1.25;
        p.set_tile(0, backdrop(TILE));
        let recent = (0..n)
            .map(|i| welcome::Entry {
                path: format!("/home/me/Videos/Journey into space {i}.mkv").into(),
                resume: (i % 2 == 0).then_some((i + 1) * 9 * MIN),
            })
            .collect();
        let w = welcome::Welcome { recent, hover: Some(welcome::Hit::Recent(1)), ..Default::default() };
        let covers = vec![Cover { tile: Some(0), duration: Some(83 * MIN), ..Default::default() }; 8];
        w.paint(&mut p, size, &covers, true, false);
        save(name, &mut p, size);
    }
    let mut p = Painter::new();
    p.scale = 1.25;
    let since = Instant::now() - Duration::from_millis(700);
    welcome::Welcome { opening: Some(("Journey into space.mkv".into(), since)), ..Default::default() }.paint(
        &mut p,
        (900.0, 560.0),
        &[],
        true,
        false,
    );
    save("welcome-opening", &mut p, (900.0, 560.0));
    // All icons, large.
    let mut p = Painter::new();
    p.scale = 2.0;
    p.rect(Rect::new(0.0, 0.0, 640.0, 420.0), 0.0, ink(1.0));
    for (i, icon) in Icon::ALL.into_iter().enumerate() {
        let at = ((i % 8) as f32 * 78.0 + 45.0, (i / 8) as f32 * 80.0 + 45.0);
        p.icon(icon, at, 56.0, white(0.95));
    }
    save("icons", &mut p, (640.0, 420.0));
}
