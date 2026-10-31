// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! A YouTube (or YouTube Music) link, played on a Cast device.
//!
//! # Why this is not a `LOAD`
//!
//! A YouTube watch URL is a web page, not a media file, and the Default Media
//! Receiver answers a `LOAD` of one with `LOAD_FAILED`. The device has to run
//! YouTube's own receiver (app `233637DE`) and be told what to play the way the
//! phone app tells it: through YouTube's **lounge** service, not over Cast.
//!
//! # The handshake, in order
//!
//! 1. **Cast:** launch `233637DE`, open its channel, and ask it on the
//!    `urn:x-cast:com.google.youtube.mdx` namespace for `getMdxSessionStatus`.
//!    It answers with its `screenId` — see [`crate::cast_v2::CastSession::youtube_screen`].
//! 2. **HTTPS:** trade the screen id for a lounge token
//!    (`/api/lounge/pairing/get_lounge_token_batch`).
//! 3. **HTTPS:** bind a remote-control session to that lounge
//!    (`/api/lounge/bc/bind`); the reply carries the session id (`"c"`) and the
//!    `gsessionid` (`"S"`).
//! 4. **HTTPS:** on the same bind endpoint, `setPlaylist` with the video id
//!    (and the playlist id, when the link had one). The television starts.
//!
//! This is the sequence the open-source senders use (pychromecast's YouTube
//! controller, `casttube`). It is not a published Google API — when YouTube
//! changes it, this is the module that stops working, and it says so with the
//! step that failed rather than with silence.
//!
//! The lounge calls go out from THIS host to youtube.com, not from the device.

use std::time::Duration;

/// YouTube's Cast receiver. A wire constant, like the Default Media Receiver's.
pub const YOUTUBE_APP: &str = "233637DE";
/// The namespace the YouTube receiver answers `getMdxSessionStatus` on.
pub const NS_YOUTUBE_MDX: &str = "urn:x-cast:com.google.youtube.mdx";

const LOUNGE_TOKEN_URL: &str = "https://www.youtube.com/api/lounge/pairing/get_lounge_token_batch";
const BIND_URL: &str = "https://www.youtube.com/api/lounge/bc/bind";
const LOUNGE_HEADER: &str = "X-YouTube-LoungeId-Token";
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);

/// What to play, out of a link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    /// The 11-character video id. Empty for a playlist-only link.
    pub video_id: String,
    /// The `list=` id, when the link named a playlist or an album.
    pub list_id: String,
}

/// Read a YouTube or YouTube Music link — or a bare video id.
///
/// Accepts `youtube.com/watch?v=`, `m.`/`music.` subdomains, `youtu.be/<id>`,
/// `/shorts/<id>`, `/live/<id>`, `/embed/<id>`, `/playlist?list=` and
/// `music.youtube.com/watch?v=…&list=…`. `None` for anything that is not
/// recognisably YouTube, so the caller can fall back to a plain `LOAD`.
pub fn parse_link(raw: &str) -> Option<Link> {
    let raw = raw.trim();
    if is_video_id(raw) {
        return Some(Link { video_id: raw.to_string(), list_id: String::new() });
    }
    let rest = raw
        .strip_prefix("https://")
        .or_else(|| raw.strip_prefix("http://"))
        .unwrap_or(raw);
    let (host, path_query) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    let (path, query) = path_query.split_once('?').unwrap_or((path_query, ""));
    let query = query.split('#').next().unwrap_or("");
    let param = |name: &str| {
        query
            .split('&')
            .filter_map(|kv| kv.split_once('='))
            .find(|(k, _)| *k == name)
            .map(|(_, v)| v.to_string())
            .unwrap_or_default()
    };
    let list_id = param("list");

    let video_id = match host {
        "youtu.be" => path.split('/').next().unwrap_or("").to_string(),
        "youtube.com" | "m.youtube.com" | "music.youtube.com" | "youtube-nocookie.com" => {
            let mut segments = path.split('/').filter(|s| !s.is_empty());
            match segments.next() {
                Some("watch") | None => param("v"),
                Some("shorts" | "live" | "embed" | "v") => segments.next().unwrap_or("").to_string(),
                Some("playlist") => String::new(),
                _ => return None,
            }
        }
        _ => return None,
    };
    if !video_id.is_empty() && !is_video_id(&video_id) {
        return None;
    }
    if video_id.is_empty() && list_id.is_empty() {
        return None;
    }
    Some(Link { video_id, list_id })
}

fn is_video_id(s: &str) -> bool {
    s.len() == 11 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Steps 2–4: put `link` on the screen `screen_id` names.
///
/// The error names the step, because each fails for a different reason — no
/// route to youtube.com, a lounge that would not issue a token, a bind that
/// YouTube has changed the shape of.
pub fn play(screen_id: &str, link: &Link) -> Result<(), String> {
    let agent = ureq::AgentBuilder::new().timeout(HTTP_TIMEOUT).build();

    let tokens = agent
        .post(LOUNGE_TOKEN_URL)
        .send_form(&[("screen_ids", screen_id)])
        .map_err(|e| format!("lounge token: {e}"))?
        .into_string()
        .map_err(|e| format!("lounge token: {e}"))?;
    let token = json_string_after(&tokens, "\"loungeToken\"")
        .ok_or_else(|| format!("lounge token: no loungeToken in {}", clip(&tokens)))?;

    // A fresh remote per press. The id is only how the lounge tells remotes
    // apart; it does not have to survive this call.
    let remote_id = format!("apkaudio{:x}", std::process::id());
    let bound = agent
        .post(BIND_URL)
        .set(LOUNGE_HEADER, &token)
        .query("RID", "0")
        .query("VER", "8")
        .query("CVER", "1")
        .send_form(&[
            ("device", "REMOTE_CONTROL"),
            ("id", remote_id.as_str()),
            ("name", "APK.audio"),
            ("mdx-version", "3"),
            ("pairing_type", "cast"),
            ("app", "android-phone-13.14.55"),
        ])
        .map_err(|e| format!("bind: {e}"))?
        .into_string()
        .map_err(|e| format!("bind: {e}"))?;
    let (sid, gsession) = bind_ids(&bound).ok_or_else(|| format!("bind: no session in {}", clip(&bound)))?;

    agent
        .post(BIND_URL)
        .set(LOUNGE_HEADER, &token)
        .query("SID", &sid)
        .query("gsessionid", &gsession)
        .query("RID", "1")
        .query("VER", "8")
        .query("CVER", "1")
        .send_form(&set_playlist_form(link))
        .map_err(|e| format!("setPlaylist: {e}"))?;
    Ok(())
}

/// The `setPlaylist` form — `req0_` is the first (and only) request in the batch.
///
/// The action key is `__sc` and every argument `_name`, each prefixed `req0`:
/// hence `req0__sc` beside `req0_videoId`.
fn set_playlist_form(link: &Link) -> [(&'static str, &str); 7] {
    [
        ("count", "1"),
        ("req0__sc", "setPlaylist"),
        ("req0_videoId", link.video_id.as_str()),
        ("req0_listId", link.list_id.as_str()),
        ("req0_currentTime", "0"),
        ("req0_currentIndex", "-1"),
        ("req0_audioOnly", "false"),
    ]
}

/// `(SID, gsessionid)` out of a bind reply: `…["c","<SID>","",8]…["S","<gsessionid>"]…`.
fn bind_ids(reply: &str) -> Option<(String, String)> {
    let sid = between(reply, "[\"c\",\"", "\"")?;
    let gsession = between(reply, "[\"S\",\"", "\"")?;
    Some((sid, gsession))
}

fn between(text: &str, open: &str, close: &str) -> Option<String> {
    let start = text.find(open)? + open.len();
    let len = text[start..].find(close)?;
    (len > 0).then(|| text[start..start + len].to_string())
}

/// The string value after `key` in a JSON text.
pub(crate) fn json_string_after(text: &str, key: &str) -> Option<String> {
    let at = text.find(key)? + key.len();
    let rest = text[at..].trim_start().strip_prefix(':')?.trim_start().strip_prefix('"')?;
    let end = rest.find('"')?;
    (end > 0).then(|| rest[..end].to_string())
}

fn clip(text: &str) -> String {
    text.chars().take(160).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(s: &str) -> Option<(String, String)> {
        parse_link(s).map(|l| (l.video_id, l.list_id))
    }

    #[test]
    fn every_shape_of_youtube_link_names_its_video() {
        let want = Some(("dQw4w9WgXcQ".to_string(), String::new()));
        for link in [
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "https://youtube.com/watch?feature=share&v=dQw4w9WgXcQ#t=10",
            "https://m.youtube.com/watch?v=dQw4w9WgXcQ",
            "https://youtu.be/dQw4w9WgXcQ?si=abc",
            "https://www.youtube.com/shorts/dQw4w9WgXcQ",
            "https://www.youtube.com/live/dQw4w9WgXcQ",
            "https://www.youtube.com/embed/dQw4w9WgXcQ",
            "youtube.com/watch?v=dQw4w9WgXcQ",
            "dQw4w9WgXcQ",
        ] {
            assert_eq!(id(link), want, "{link}");
        }
    }

    #[test]
    fn a_youtube_music_link_carries_its_song_and_its_album() {
        assert_eq!(
            id("https://music.youtube.com/watch?v=lYBUbBu4W08&list=OLAK5uy_abc"),
            Some(("lYBUbBu4W08".to_string(), "OLAK5uy_abc".to_string()))
        );
        assert_eq!(
            id("https://music.youtube.com/playlist?list=PL123"),
            Some((String::new(), "PL123".to_string()))
        );
    }

    #[test]
    fn anything_else_falls_back_to_a_plain_load() {
        assert_eq!(id("https://host/BigBuckBunny.mp4"), None);
        assert_eq!(id("https://www.youtube.com/@somebody"), None);
        assert_eq!(id("https://www.youtube.com/watch?v=short"), None);
        assert_eq!(id("https://notyoutube.com/watch?v=dQw4w9WgXcQ"), None);
    }

    #[test]
    fn the_bind_reply_gives_up_its_session() {
        let reply = r#")]}'
120
[[0,["c","8E3A2B1C9D","",8]
],[1,["S","AB12-cd34"]],[2,["loungeStatus",{}]]]"#;
        assert_eq!(bind_ids(reply), Some(("8E3A2B1C9D".to_string(), "AB12-cd34".to_string())));
        assert_eq!(bind_ids("[]"), None);
    }

    #[test]
    fn the_lounge_token_is_read_out_of_the_batch() {
        let batch = r#"{"screens":[{"screenId":"s1","loungeToken":"AGdO5p-tok","expiration":1}]}"#;
        assert_eq!(json_string_after(batch, "\"loungeToken\"").as_deref(), Some("AGdO5p-tok"));
    }

    #[test]
    fn set_playlist_names_the_video_and_the_list() {
        let link = Link { video_id: "dQw4w9WgXcQ".into(), list_id: "PL1".into() };
        let form = set_playlist_form(&link);
        assert!(form.contains(&("req0__sc", "setPlaylist")));
        assert!(form.contains(&("req0_videoId", "dQw4w9WgXcQ")));
        assert!(form.contains(&("req0_listId", "PL1")));
    }
}
