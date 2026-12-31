//! "Open video" dialog through the XDG desktop portal (D-Bus), so the
//! desktop's own file chooser is used and no GUI toolkit is linked in.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use futures_util::StreamExt;
use crate::lang::t;
use zbus::message::Type;
use zbus::{Connection, MatchRule, MessageStream};
use zbus::{OwnedVariant as OwnedValue, Variant as Value};

static TOKEN: AtomicU32 = AtomicU32::new(0);

/// Shows the chooser on a background thread; `done` gets the picked files
/// (empty if cancelled or the portal is missing).
pub fn pick_videos(done: impl FnOnce(Vec<PathBuf>) + Send + 'static) {
    std::thread::Builder::new()
        .name("velo-open".into())
        .spawn(move || {
            let files = pollster::block_on(open_file()).unwrap_or_else(|e| {
                log::warn!("file chooser: {e}");
                Vec::new()
            });
            done(files)
        })
        .expect("spawn thread");
}

async fn open_file() -> zbus::Result<Vec<PathBuf>> {
    let conn = Connection::session().await?;
    let token = format!("velo{}_{}", std::process::id(), TOKEN.fetch_add(1, Ordering::Relaxed));
    let sender = conn.unique_name().map(|n| n.trim_start_matches(':').replace('.', "_")).unwrap_or_default();
    let handle = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");
    // Listen before calling, or a fast reply could be missed.
    let rule = MatchRule::builder()
        .msg_type(Type::Signal)
        .interface("org.freedesktop.portal.Request")
        .member("Response")
        .path(handle.as_str())
        .build()?;
    let mut responses = MessageStream::for_match_rule(rule, &conn, None).await?;

    let video: Vec<(u32, &str)> = vec![(1, "video/*"), (1, "audio/x-matroska")];
    let kinds = velo_subs::KINDS.map(|k| format!("*.{k}"));
    let subs: Vec<(u32, &str)> = kinds.iter().map(|k| (0, k.as_str())).collect();
    let filters = vec![(t().videos, video), (t().subtitles, subs)];
    let mut opts: HashMap<&str, Value<'_>> = HashMap::new();
    opts.insert("handle_token", Value::from(token.as_str()));
    opts.insert("multiple", Value::from(true));
    opts.insert("modal", Value::from(true));
    opts.insert("filters", Value::from(filters));
    conn.call_method(
        Some("org.freedesktop.portal.Desktop"),
        "/org/freedesktop/portal/desktop",
        Some("org.freedesktop.portal.FileChooser"),
        "OpenFile",
        &("", t().open_video, opts),
    )
    .await?;

    let Some(msg) = responses.next().await else { return Ok(Vec::new()) };
    let (code, results): (u32, HashMap<String, OwnedValue>) = msg?.body().deserialize()?;
    if code != 0 {
        return Ok(Vec::new());
    }
    let uris: Vec<String> = results.get("uris").and_then(|v| v.try_clone().ok()).and_then(|v| v.try_into().ok()).unwrap_or_default();
    Ok(uris.iter().filter_map(|u| file_path(u)).collect())
}

/// `file:///a%20b.mp4` to `/a b.mp4`.
pub fn file_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(b) = u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?, 16)
        {
            out.push(b);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    use std::os::unix::ffi::OsStringExt;
    Some(PathBuf::from(std::ffi::OsString::from_vec(out)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_file_uris() {
        assert_eq!(file_path("file:///home/a/My%20Film%20%28uz%29.mkv"), Some(PathBuf::from("/home/a/My Film (uz).mkv")));
        assert_eq!(file_path("file:///x/%D0%BA.mp4"), Some(PathBuf::from("/x/к.mp4")));
        assert_eq!(file_path("file:///x/100%"), Some(PathBuf::from("/x/100%")));
        assert_eq!(file_path("https://x"), None);
    }
}

/// Opens the real chooser and closes it from niri: checks the D-Bus round
/// trip (call, Response signal, cancel). Run by hand: `cargo test -- --ignored`.
#[cfg(test)]
mod live {
    #[test]
    #[ignore]
    fn chooser_round_trip_cancel() {
        let (tx, rx) = std::sync::mpsc::channel();
        super::pick_videos(move |f| drop(tx.send(f)));
        let mut closed = false;
        for _ in 0..50 {
            std::thread::sleep(std::time::Duration::from_millis(200));
            let out = std::process::Command::new("niri").args(["msg", "-j", "windows"]).output().unwrap();
            let text = String::from_utf8_lossy(&out.stdout);
            let Ok(list) = serde_json_lite(&text) else { continue };
            if let Some(id) = list {
                std::process::Command::new("niri").args(["msg", "action", "close-window", "--id", &id]).status().unwrap();
                closed = true;
                break;
            }
        }
        assert!(closed, "chooser window never appeared");
        let files = rx.recv_timeout(std::time::Duration::from_secs(10)).expect("portal answered");
        assert!(files.is_empty());
    }

    /// Finds the id of the window titled "Videoni ochish" without a JSON crate.
    fn serde_json_lite(text: &str) -> Result<Option<String>, ()> {
        for obj in text.split("},{") {
            if obj.contains("\"title\":\"Videoni ochish\"") {
                let id = obj.split("\"id\":").nth(1).ok_or(())?;
                return Ok(Some(id.chars().take_while(|c| c.is_ascii_digit()).collect()));
            }
        }
        Ok(None)
    }
}
