//! Films in pieces are the same as those in one.

use std::path::Path;

use velo_core::{Codec, Demuxer, Micros, Packet, StreamKind};
use velo_demux::Net;
use velo_net::testing::{Server, Way};

const FOLDER: &str = "/var/tmp/velo-fixtures/hls";

/// A server with everything that is in a folder of the clips.
fn server(name: &str, way: Way) -> Option<Server> {
    let files = std::fs::read_dir(Path::new(FOLDER).join(name)).ok()?;
    let server = Server::new(0, way);
    for f in files.flatten() {
        server.put(&format!("/{}", f.file_name().to_string_lossy()), std::fs::read(f.path()).unwrap());
    }
    Some(server)
}

fn open(server: &Server, name: &str) -> (Box<dyn Demuxer>, Net) {
    let (d, net) = velo_demux::open_media(server.url(name).to_string().as_ref()).unwrap();
    (d, net.unwrap())
}

fn all(d: &mut dyn Demuxer) -> Vec<Packet> {
    std::iter::from_fn(|| d.read_packet().unwrap()).collect()
}

/// Times of one kind of packets, ascending.
fn times(d: &dyn Demuxer, packets: &[Packet], kind: StreamKind) -> Vec<Micros> {
    let mut t: Vec<_> = packets.iter().filter(|p| d.streams()[p.stream].kind == kind).map(|p| p.pts).collect();
    t.sort_unstable();
    t
}

/// Ten seconds of pictures and sound without a hole, from `from` on.
fn check(name: &str, d: &dyn Demuxer, packets: &[Packet], from: Micros) {
    let video = times(d, packets, StreamKind::Video);
    let audio = times(d, packets, StreamKind::Audio);
    assert_eq!(video.len() as i64, (10_000_000 - from) * 30 / 1_000_000, "{name}");
    assert!(
        (video[0] - from).abs() < 100_000 && (audio[0] - from).abs() < 100_000,
        "{name}: {} {}",
        video[0],
        audio[0]
    );
    for (t, step) in [(&video, 33_333), (&audio, 21_333)] {
        let hole = t.windows(2).find(|w| (w[1] - w[0] - step).abs() >= 1500);
        assert!(hole.is_none(), "{name}: from {from}, every {step}: a hole or a jump at {hole:?}");
    }
    assert!((audio.last().unwrap() - 10_000_000).abs() < 100_000, "{name}: {:?}", audio.last());
    assert!(packets.iter().find(|p| d.streams()[p.stream].kind == StreamKind::Video).unwrap().keyframe);
}

#[test]
fn every_kind_of_piece() {
    let kinds = [("ts", "list"), ("one", "list"), ("mp4", "master"), ("two", "master"), ("locked", "list")];
    for (name, list) in kinds {
        for way in [Way::default(), Way { cut_after: Some(50_000), ..Way::default() }] {
            let Some(server) = server(name, way) else { return };
            let (mut d, net) = open(&server, &format!("/{list}.m3u8"));
            assert_eq!(d.duration(), Some(10_000_000), "{name}");
            assert!(!net.is_live() && d.streams().len() == 2);
            assert_eq!((d.streams()[0].codec, d.streams()[1].codec), (Codec::H264, Codec::Aac), "{name}");
            let packets = all(&mut *d);
            check(name, &*d, &packets, 0);
            for (to, from) in [(5_500_000, 4_000_000), (0, 0), (9_999_999, 8_000_000), (99_000_000, 8_000_000)] {
                assert_eq!(d.seek(to).unwrap(), from, "{name}");
                let packets = all(&mut *d);
                // If all of it was there, it starts with the last keyframe.
                let first = times(&*d, &packets, StreamKind::Video)[0];
                let nearest = (to.min(9_900_000) / 1_000_000) * 1_000_000;
                let from = if (first - from).abs() < 100_000 { from } else { nearest };
                check(name, &*d, &packets, from);
            }
            // Now that is so for certain.
            let asked = server.requests();
            assert_eq!(d.seek(9_500_000).unwrap(), 8_000_000);
            let packets = all(&mut *d);
            check(name, &*d, &packets, 9_000_000);
            assert_eq!(server.requests(), asked, "{name}");
        }
    }
}

/// The same bytes as in one file.
#[test]
fn nothing_is_added_or_lost() {
    let Some(server) = server("ts", Way::default()) else { return };
    let whole: Vec<u8> = (0..5).flat_map(|i| std::fs::read(format!("{FOLDER}/ts/{i}.ts")).unwrap()).collect();
    let path = std::env::temp_dir().join(format!("velo-hls-{}.ts", std::process::id()));
    std::fs::write(&path, whole).unwrap();
    let ours = all(&mut *velo_demux::open(&path).unwrap());
    std::fs::remove_file(&path).unwrap();
    let packets = all(&mut *open(&server, "/list.m3u8").0);
    assert_eq!(ours.len(), packets.len());
    let of = |v: &[Packet], s| v.iter().filter(|p| p.stream == s).map(|p| p.data.clone()).collect::<Vec<_>>();
    assert!((0..2).all(|s| of(&ours, s) == of(&packets, s)));
}

/// Sound without a container, whose time is in a tag before each piece.
#[test]
fn sound_without_a_container() {
    let Some(server) = server("packed", Way::default()) else { return };
    // ffmpeg starts its transport streams at 1.4 s.
    let (mut d, _) = open(&server, "/video.m3u8");
    let first = all(&mut *d).len();
    assert_eq!(first, 300);
    let list = std::fs::read_to_string(format!("{FOLDER}/packed/sound.m3u8")).unwrap();
    let mut at = 1.4;
    let seconds = list.lines().filter_map(|l| l.strip_prefix("#EXTINF:")?.trim_end_matches(',').parse::<f64>().ok());
    for (i, len) in seconds.enumerate() {
        const OWNER: &[u8] = b"com.apple.streaming.transportStreamTimestamp\0";
        let body = [&b"PRIV"[..], &[0, 0, 0, 53, 0, 0], OWNER, &((at * 90_000.0) as i64).to_be_bytes()].concat();
        let tag = [&b"ID3\x04\0\0"[..], &[0, 0, 0, body.len() as u8], &body].concat();
        let name = format!("a{i}.aac");
        let sound = std::fs::read(format!("{FOLDER}/packed/{name}")).unwrap();
        server.put(&format!("/{name}"), [tag, sound].concat());
        at += len;
    }
    let (mut d, _) = open(&server, "/master.m3u8");
    assert_eq!(d.streams()[1].title.as_deref(), Some("Sound"));
    let packets = all(&mut *d);
    check("packed", &*d, &packets, 0);
    assert_eq!(d.seek(4_100_000).unwrap(), 4_000_000);
    let packets = all(&mut *d);
    check("packed", &*d, &packets, 4_000_000);
}

/// Advertisements have times of their own; the film goes on after them.
#[test]
fn times_go_on_behind_pieces_of_another_origin() {
    let Some(server) = server("ts", Way::default()) else { return };
    let mut list = "#EXTM3U\n#EXT-X-TARGETDURATION:2\n".to_string();
    for (i, piece) in [0, 1, 0, 1, 2].into_iter().enumerate() {
        list += &format!("{}#EXTINF:2,\n{piece}.ts\n", if i == 2 { "#EXT-X-DISCONTINUITY\n" } else { "" });
    }
    server.put("/ads.m3u8", list + "#EXT-X-ENDLIST\n");
    let (mut d, _) = open(&server, "/ads.m3u8");
    let packets = all(&mut *d);
    let video = times(&*d, &packets, StreamKind::Video);
    assert_eq!(video.len(), 300);
    assert!(video.windows(2).all(|w| (w[1] - w[0] - 33_333).abs() < 30_000), "{video:?}");
    assert_eq!(d.seek(7_000_000).unwrap(), 6_000_000);
    let packets = all(&mut *d);
    let video = times(&*d, &packets, StreamKind::Video);
    assert!((video[0] - 6_000_000).abs() < 50_000 && video.len() == 120, "{} {}", video[0], video.len());
}

/// A broadcast that is joined while it goes on.
#[test]
fn a_broadcast() {
    let Some(server) = server("ts", Way::default()) else { return };
    let list = |first: usize, n: usize| {
        let pieces: String = (first..first + n).map(|i| format!("#EXTINF:2,\n{i}.ts\n")).collect();
        format!("#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXT-X-MEDIA-SEQUENCE:{first}\n{pieces}")
    };
    server.put("/live.m3u8", list(0, 4));
    let (mut d, net) = open(&server, "/live.m3u8");
    assert!(net.is_live() && d.duration().is_none() && d.seek(0).is_err());
    server.put("/live.m3u8", list(1, 4) + "#EXT-X-ENDLIST\n");
    // It began with the second one, which counts as the start.
    let packets = all(&mut *d);
    let video = times(&*d, &packets, StreamKind::Video);
    assert_eq!(video.len(), 240);
    assert!((0..100_000).contains(&video[0]), "{}", video[0]);
    assert!(video.windows(2).all(|w| (w[1] - w[0] - 33_333).abs() < 1500), "{video:?}");
}

#[test]
fn what_cannot_be_played_is_told() {
    let server = Server::new(0, Way::default());
    let say = |text: &str| {
        server.put("/a.m3u8", text);
        let e = velo_demux::open(server.url("/a.m3u8").to_string().as_ref()).err();
        e.map(|e| e.to_string()).unwrap_or_default()
    };
    let locked =
        "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"x\"\n#EXTINF:2,\na\n#EXT-X-ENDLIST";
    assert_eq!(say(locked), "unsupported: protected with SAMPLE-AES");
    assert!(say("#EXTM3U\n#EXT-X-ENDLIST").contains("empty playlist"));
    server.put("/a", "<html>");
    assert!(say("#EXTM3U\n#EXTINF:2,\na\n#EXT-X-ENDLIST").contains("unknown kind"));
}
