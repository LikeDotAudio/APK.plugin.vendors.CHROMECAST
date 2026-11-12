// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! Announce and chime: borrow the device's level, play a sound on the media
//! channel, put the level back. Split out of `cast_v2.rs` (ROAD-3758).

use super::*;

impl CastSession {
    /// Speak an announcement: like [`chime`](Self::chime) — the level is
    /// borrowed and put back — but the wait is the SOUND's, not a fixed one: it
    /// ends when the receiver reports the media finished (PLAYING, then IDLE),
    /// or at `max`, whichever is first. `title` is shown on a screen.
    ///
    /// Interrupts whatever the device was playing, and nothing can resume it:
    /// a sender cannot restart another sender's session.
    pub fn announce(
        &mut self,
        speech_url: &str,
        title: &str,
        level: f64,
        max: Duration,
    ) -> std::io::Result<Chime> {
        let ring_at = level.clamp(0.0, 1.0);
        self.request_status()?;
        self.attend_until(std::time::Instant::now() + STATUS_GRACE)?;
        let found_level = self.volume;
        let found_muted = self.muted;
        if found_muted == Some(true) {
            self.set_muted(false)?;
        }
        self.set_volume(ring_at)?;

        let played = self.load_titled(speech_url, "audio/mpeg", STREAM_BUFFERED, Some(title))?;
        if played {
            let deadline = std::time::Instant::now() + max;
            let mut heard_playing = false;
            while std::time::Instant::now() < deadline {
                match self.read_within(Duration::from_millis(500))? {
                    Some(message) => self.handle(&message)?,
                    None => self.ping()?,
                }
                match self.media.player_state.as_deref() {
                    Some("PLAYING") | Some("BUFFERING") => heard_playing = true,
                    Some("IDLE") | None if heard_playing => break,
                    _ => {}
                }
            }
            self.attend_until(std::time::Instant::now() + CHIME_TAIL)?;
        }

        if let Some(found) = found_level {
            self.set_volume(found)?;
        }
        if found_muted == Some(true) {
            self.set_muted(true)?;
        }
        Ok(Chime { rang_at: ring_at, found_level, found_muted, played })
    }

    /// Raise the volume, play a sound, put the volume back.
    ///
    /// The level the device was found at is restored, so `level` is borrowed
    /// rather than imposed — see [`DEFAULT_CHIME_LEVEL`]. The restore is
    /// attempted whatever the load did, including when it did nothing, because
    /// the failure worth engineering against is a speaker left parked at the
    /// chime's level for the rest of the day.
    ///
    /// `settle` is the whole wait, capped by [`DEFAULT_CHIME_SETTLE`]. The
    /// socket is held across it, which is what keeps the heartbeat going.
    pub fn chime(
        &mut self,
        content_id: &str,
        level: Option<f64>,
        settle: Duration,
    ) -> std::io::Result<Chime> {
        let ring_at = level.unwrap_or(DEFAULT_CHIME_LEVEL).clamp(0.0, 1.0);

        // Where it was. Asked for rather than assumed: anybody with the remote
        // in their hand can have moved it since the last status.
        self.request_status()?;
        self.attend_until(std::time::Instant::now() + STATUS_GRACE)?;
        let found_level = self.volume;
        let found_muted = self.muted;

        // Unmute first, then set the level — a chime rung into a muted speaker
        // is a chime nobody hears and a level nobody notices was moved.
        if found_muted == Some(true) {
            self.set_muted(false)?;
        }
        self.set_volume(ring_at)?;

        let played = self.load(content_id, guess_content_type(content_id), STREAM_BUFFERED)?;
        if played {
            let wait = settle.min(DEFAULT_CHIME_SETTLE) + CHIME_TAIL;
            self.attend_until(std::time::Instant::now() + wait)?;
        }

        // Put it back, both halves, in the order they were disturbed.
        if let Some(found) = found_level {
            self.set_volume(found)?;
        }
        if found_muted == Some(true) {
            self.set_muted(true)?;
        }

        Ok(Chime { rang_at: ring_at, found_level, found_muted, played })
    }
}

/// What one [`CastSession::chime`] did.
///
/// `found_level` is `None` when the device never answered a status, and that is
/// not the same as "it was at zero": it means nothing was put back, which is the
/// one outcome a caller has to be able to tell apart from a clean ring.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Chime {
    /// The level the sound was rung at.
    pub rang_at: f64,
    /// The level the device was found at, if it said.
    pub found_level: Option<f64>,
    /// Whether the device was found muted, if it said.
    pub found_muted: Option<bool>,
    /// Whether a `LOAD` was addressed to a launched app at all.
    pub played: bool,
}
