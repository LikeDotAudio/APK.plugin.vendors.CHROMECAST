// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! The media channel (`urn:x-cast:com.google.cast.media`): transport commands
//! against the running app, `LOAD`, and the payloads and status scan they use.
//! Split out of `cast_v2.rs` (ROAD-3758).

use super::*;

impl CastSession {
    /// Ask the running app for its media session. A no-op with nothing running.
    pub fn request_media_status(&mut self) -> std::io::Result<()> {
        let Some(destination) = self.transport_id.clone() else {
            return Ok(());
        };
        let id = self.next_id();
        self.send(CastMessage::json(
            &destination,
            NS_MEDIA,
            format!(r#"{{"type":"GET_STATUS","requestId":{id}}}"#),
        ))
    }

    /// A transport command against the running app.
    ///
    /// Returns `false` when nothing is running: a PAUSE with no app to pause is
    /// not an error to report as a failure, it is a button pressed against an
    /// idle television, and the caller says so rather than logging a fault.
    ///
    /// The media session is named when one is known — the Default Media
    /// Receiver refuses a transport command without it. Without one (the app
    /// has not reported yet, or it is a custom receiver that never does) the
    /// command still goes out bare, which is the best that can be done.
    pub fn media(&mut self, kind: &str) -> std::io::Result<bool> {
        let Some(destination) = self.transport_id.clone() else {
            return Ok(false);
        };
        let id = self.next_id();
        self.send(CastMessage::json(
            &destination,
            NS_MEDIA,
            media_payload(kind, id, self.media.session, None),
        ))?;
        Ok(true)
    }

    /// `SEEK` to `seconds` into the media. Needs a media session: `false`
    /// without one, because a seek has nothing to move.
    pub fn seek(&mut self, seconds: f64) -> std::io::Result<bool> {
        let (Some(destination), Some(session)) = (self.transport_id.clone(), self.media.session) else {
            return Ok(false);
        };
        let id = self.next_id();
        self.send(CastMessage::json(
            &destination,
            NS_MEDIA,
            media_payload("SEEK", id, Some(session), Some(seconds.max(0.0))),
        ))?;
        Ok(true)
    }

    /// Hand the device a sound: the Cast V2 `LOAD` on the media namespace.
    ///
    /// This is the one verb that puts new content on a device rather than
    /// nudging whatever was already there — `PLAY`/`PAUSE`/`STOP` are transport
    /// over an existing session, and without this there is none to transport.
    ///
    /// `content_id` is a URL the **device** fetches, from its own network
    /// position. A URL that resolves on this host and not on the device's
    /// segment is what `PLAN-658.01` spent a bench session on, and from here it
    /// looks identical to a `LOAD` that was accepted and made no sound.
    ///
    /// **This interrupts whatever the device was doing.** Launching the Default
    /// Media Receiver over a running Spotify or YouTube session ends it, and
    /// nothing here can put it back — a sender cannot resume another sender's
    /// session.
    ///
    /// Returns `false` when the receiver never named a transport to address
    /// within `LAUNCH_DEADLINE`: a device that will not launch is not a
    /// protocol fault to log, it is a television that is not going to play.
    pub fn load(
        &mut self,
        content_id: &str,
        content_type: &str,
        stream_type: &str,
    ) -> std::io::Result<bool> {
        self.load_titled(content_id, content_type, stream_type, None)
    }

    /// [`load`](Self::load) with a title the receiver shows on a screen while
    /// it plays — an announcement's own words on the TV it is spoken on.
    pub fn load_titled(
        &mut self,
        content_id: &str,
        content_type: &str,
        stream_type: &str,
        title: Option<&str>,
    ) -> std::io::Result<bool> {
        // A transport id that belongs to some other app (YouTube, Spotify) is
        // the one place a LOAD must never go: that app ignores it, and the
        // operator sees a press that did nothing. So unless the Default Media
        // Receiver is already the running app, it is launched and its OWN
        // transport is waited for.
        let ours = |s: &Self| {
            s.transport_id.is_some() && s.app_id.as_deref() == Some(DEFAULT_MEDIA_RECEIVER)
        };
        if !ours(self) {
            self.transport_id = None;
            self.media = MediaStatus::default();
            self.launch(DEFAULT_MEDIA_RECEIVER)?;
        }

        // `handle` learns the transport id off the receiver status the LAUNCH
        // provokes, and opens the app's own connection channel on the way — a
        // `LOAD` sent before that channel exists is discarded by the device
        // without a word.
        let deadline = std::time::Instant::now() + LAUNCH_DEADLINE;
        while !ours(self) && std::time::Instant::now() < deadline {
            match self.read()? {
                Some(message) => self.handle(&message)?,
                None => self.request_status()?,
            }
        }
        let Some(destination) = self.transport_id.clone().filter(|_| ours(self)) else {
            return Ok(false);
        };

        let id = self.next_id();
        self.send(CastMessage::json(
            &destination,
            NS_MEDIA,
            load_payload_titled(id, content_id, content_type, stream_type, title),
        ))?;
        Ok(true)
    }
}

/// Read a `MEDIA_STATUS` into what the session keeps, over `held`.
///
/// `None` for anything that is not a media status. An EMPTY status list is the
/// app saying it has no media session — the session is cleared, not kept. A
/// status that leaves out `media` (most of them: the receiver sends the full
/// media block once, then only what changed) keeps the URL already held for the
/// same session. Scanned, not deserialized, for the reason at
/// [`transport_id_of`].
pub(super) fn media_status_of(payload: &str, held: &MediaStatus) -> Option<MediaStatus> {
    if message_type(payload).as_deref() != Some("MEDIA_STATUS") {
        return None;
    }
    let session = scalar_after(payload, "\"mediaSessionId\"").and_then(|v| v.parse::<i64>().ok());
    let Some(session) = session else {
        return Some(MediaStatus::default());
    };
    let same = held.session == Some(session);
    Some(MediaStatus {
        session: Some(session),
        player_state: scalar_after(payload, "\"playerState\"")
            .or_else(|| same.then(|| held.player_state.clone()).flatten()),
        current_time: scalar_after(payload, "\"currentTime\"")
            .and_then(|v| v.parse::<f64>().ok())
            .or_else(|| same.then_some(held.current_time).flatten()),
        content_id: scalar_after(payload, "\"contentId\"")
            .or_else(|| same.then(|| held.content_id.clone()).flatten()),
        duration: scalar_after(payload, "\"duration\"")
            .and_then(|v| v.parse::<f64>().ok())
            .or_else(|| same.then_some(held.duration).flatten()),
    })
}

/// A media-namespace command: `kind`, naming the session when one is known,
/// with a position for `SEEK`.
pub fn media_payload(kind: &str, request_id: i64, session: Option<i64>, seek_to: Option<f64>) -> String {
    let mut out = format!(r#"{{"type":"{}","requestId":{request_id}"#, escaped(kind));
    if let Some(session) = session {
        out.push_str(&format!(r#","mediaSessionId":{session}"#));
    }
    if let Some(at) = seek_to {
        out.push_str(&format!(r#","currentTime":{at}"#));
    }
    out.push('}');
    out
}

/// The MIME type to tell a Cast device to expect, from a URL's extension.
///
/// A guess, and deliberately a small one: the receiver rejects a `LOAD` whose
/// `contentType` it cannot play, so a wrong answer here fails as a clear
/// protocol error rather than as silence. `audio/mpeg` is the fallback because
/// every Cast device plays MP3, and a chime is an MP3 more often than it is
/// anything else. Video, stills and the two streaming manifests are here
/// because a Chromecast on a screen is the other half of this plugin; a console
/// that knows better sends `ContentType` and this guess is not consulted.
pub fn guess_content_type(content_id: &str) -> &'static str {
    // Query strings and fragments are not part of the filename.
    let path = content_id.split(['?', '#']).next().unwrap_or(content_id);
    match path.rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str() {
        "wav" => "audio/wav",
        "ogg" | "opus" => "audio/ogg",
        "flac" => "audio/flac",
        "m4a" | "aac" => "audio/mp4",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "m3u8" => "application/x-mpegURL",
        "mpd" => "application/dash+xml",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => "audio/mpeg",
    }
}

/// The `LOAD` payload, built as text.
///
/// Every payload in this module is hand-built JSON, and every other one is made
/// of numbers and literals this crate chose. This is the first that carries a
/// string which arrived off the network — a URL an operator typed into a console
/// field — so it is the first that can be broken by its own argument. A quote
/// inside `content_id` would close the string early and produce a frame the
/// device rejects, and this protocol has no resynchronisation point to recover
/// on, so every string that goes into it is escaped first.
pub fn load_payload(
    request_id: i64,
    content_id: &str,
    content_type: &str,
    stream_type: &str,
) -> String {
    load_payload_titled(request_id, content_id, content_type, stream_type, None)
}

/// [`load_payload`] with Cast's generic metadata (`metadataType` 0) carrying a
/// title, which a receiver with a screen draws while the media plays.
pub fn load_payload_titled(
    request_id: i64,
    content_id: &str,
    content_type: &str,
    stream_type: &str,
    title: Option<&str>,
) -> String {
    let metadata = title
        .map(|t| format!(r#","metadata":{{"metadataType":0,"title":"{}"}}"#, escaped(t)))
        .unwrap_or_default();
    format!(
        r#"{{"type":"LOAD","requestId":{request_id},"autoplay":true,"currentTime":0,"media":{{"contentId":"{}","contentType":"{}","streamType":"{}"{metadata}}}}}"#,
        escaped(content_id),
        escaped(content_type),
        escaped(stream_type),
    )
}
