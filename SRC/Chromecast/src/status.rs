// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! The status snapshot: one plain struct per device, per poll.
//!
//! `rust_cast` hands back two unrelated shapes — a receiver `Status` (volume,
//! standby, which app is loaded) and a media `Status` (a list of entries, each
//! with a metadata enum whose variant depends on what is playing). Neither is
//! something an MQTT topic tree or a terminal menu can render directly, and
//! both would leak the library's types into every consumer.
//!
//! [`DeviceStatus`] flattens the pair into the answer to the actual question:
//! what is this box doing right now, how loud is it, and what is on it.

use rust_cast::channels::media::{Metadata, StatusEntry};
use rust_cast::channels::receiver::Status as ReceiverStatus;

/// What is loaded on the device, flattened out of the media channel.
///
/// Every field is optional because Cast metadata is supplied by whatever app is
/// casting, not by the device: a radio stream may carry a title and nothing
/// else, and a photo frame carries no artist at all. Absent is published as
/// absent rather than as an empty string pretending to be a value.
#[derive(Clone, Debug, PartialEq)]
pub struct NowPlaying {
    /// `PLAYING`, `PAUSED`, `BUFFERING`, `IDLE`, or `LOADING` when the device
    /// reports the extended state that only appears underneath `IDLE`.
    pub player_state: String,
    /// Why playback stopped, when it stopped. Only meaningful while idle.
    pub idle_reason: Option<String>,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub subtitle: Option<String>,
    /// The URL or app-specific id of the content itself.
    pub content_id: String,
    pub content_type: String,
    /// `BUFFERED`, `LIVE` or `NONE` — a live stream has no duration, and this
    /// is how you tell that apart from a duration the app simply did not send.
    pub stream_type: String,
    pub duration_secs: Option<f32>,
    /// Playhead position at the moment of the poll. It is a sample, not a
    /// subscription: it ages the instant it is published.
    pub position_secs: Option<f32>,
    pub playback_rate: f32,
    pub image_url: Option<String>,
    pub media_session_id: i32,
}

/// One device, one poll.
#[derive(Clone, Debug, PartialEq)]
pub struct DeviceStatus {
    pub friendly_name: String,
    pub host: String,
    pub port: u16,
    /// Volume as the Cast device reports it: 0.0 – 1.0.
    ///
    /// This is the ONLY "level" Cast V2 exposes. There is no metering in the
    /// protocol — no peak, no RMS, no loudness — so an APK.audio meter fed from
    /// a Cast device would be fed from nothing. Say it here once so nobody goes
    /// looking for a level field that the vendor never shipped.
    pub volume_level: Option<f32>,
    pub muted: Option<bool>,
    pub standby: bool,
    pub active_input: bool,
    /// Cast app id, e.g. `CC1AD845` (Default Media Receiver) or `E8C28D3C`
    /// (Backdrop, the idle screensaver).
    pub app_id: String,
    pub app_display_name: String,
    /// The app's own one-line description of what it is doing.
    pub app_status_text: String,
    pub session_id: String,
    pub transport_id: String,
    pub now_playing: Option<NowPlaying>,
    pub polled_at_unix: u64,
}

impl DeviceStatus {
    /// Volume as whole percent, for anything that would rather not render a
    /// float. Rounds rather than truncates, so 0.995 reads as 100, not 99.
    pub fn volume_percent(&self) -> Option<u8> {
        self.volume_level
            .map(|l| (l.clamp(0.0, 1.0) * 100.0).round() as u8)
    }

    /// True when the device has an app loaded that is actually media, as
    /// opposed to the Backdrop screensaver or nothing at all.
    pub fn is_casting(&self) -> bool {
        self.now_playing.is_some()
    }

    /// One line, for a menu row or a log.
    pub fn summary(&self) -> String {
        let volume = match (self.volume_percent(), self.muted) {
            (Some(_), Some(true)) => "muted".to_string(),
            (Some(p), _) => format!("{p}%"),
            (None, _) => "vol ?".to_string(),
        };
        match &self.now_playing {
            Some(np) => format!(
                "{} · {} · {}",
                volume,
                np.player_state,
                np.title.clone().unwrap_or_else(|| np.content_id.clone())
            ),
            None if self.standby => format!("{volume} · standby"),
            None if !self.app_display_name.is_empty() => {
                format!("{} · {}", volume, self.app_display_name)
            }
            None => format!("{volume} · idle"),
        }
    }
}

/// Pull the fields we publish out of the receiver channel's status.
///
/// `applications` is a list because the protocol allows several, but a Cast
/// device runs one foreground receiver app; the first entry is that app.
pub(crate) fn from_receiver(
    status: &ReceiverStatus,
) -> (String, String, String, String, String) {
    match status.applications.first() {
        Some(app) => (
            app.app_id.clone(),
            app.display_name.clone(),
            app.status_text.clone(),
            app.session_id.clone(),
            app.transport_id.clone(),
        ),
        None => Default::default(),
    }
}

fn first_image(images: &[rust_cast::channels::media::Image]) -> Option<String> {
    images.first().map(|i| i.url.clone())
}

impl NowPlaying {
    /// Flatten one media status entry.
    ///
    /// The metadata variant is chosen by the casting app, so the same physical
    /// speaker reports `MusicTrack` from one app and `Generic` from the next.
    /// Each variant is mapped onto the same four name fields rather than
    /// published under a different topic per variant — a subscriber wants
    /// "title", not "title if this happens to be a music track".
    pub(crate) fn from_entry(entry: &StatusEntry) -> NowPlaying {
        let media = entry.media.as_ref();

        let mut title = None;
        let mut artist = None;
        let mut album = None;
        let mut subtitle = None;
        let mut image_url = None;

        if let Some(metadata) = media.and_then(|m| m.metadata.as_ref()) {
            match metadata {
                Metadata::Generic(g) => {
                    title = g.title.clone();
                    subtitle = g.subtitle.clone();
                    image_url = first_image(&g.images);
                }
                Metadata::Movie(m) => {
                    title = m.title.clone();
                    subtitle = m.subtitle.clone();
                    // A studio is not an album, but it is the closest thing a
                    // movie has to one, and folding it here keeps the topic
                    // tree the same shape for every kind of content.
                    album = m.studio.clone();
                    image_url = first_image(&m.images);
                }
                Metadata::TvShow(t) => {
                    title = t.episode_title.clone();
                    album = t.series_title.clone();
                    subtitle = match (t.season, t.episode) {
                        (Some(s), Some(e)) => Some(format!("S{s:02}E{e:02}")),
                        (Some(s), None) => Some(format!("S{s:02}")),
                        (None, Some(e)) => Some(format!("E{e:02}")),
                        (None, None) => None,
                    };
                    image_url = first_image(&t.images);
                }
                Metadata::MusicTrack(t) => {
                    title = t.title.clone();
                    // `artist` is the track artist and `album_artist` the
                    // credit for the record; prefer the track's own, because a
                    // compilation's album artist is usually "Various Artists".
                    artist = t.artist.clone().or_else(|| t.album_artist.clone());
                    album = t.album_name.clone();
                    subtitle = t.composer.clone();
                    image_url = first_image(&t.images);
                }
                Metadata::Photo(p) => {
                    title = p.title.clone();
                    artist = p.artist.clone();
                    subtitle = p.location.clone();
                }
            }
        }

        // `extended_status` only ever appears underneath IDLE, and it carries
        // the more specific truth (LOADING). Prefer it when present, or a
        // device mid-load reads as idle.
        let player_state = match entry.extended_status.as_ref() {
            Some(ext) => ext.player_state.to_string(),
            None => entry.player_state.to_string(),
        };

        NowPlaying {
            player_state,
            // IdleReason has no Display impl upstream, so Debug is the name.
            idle_reason: entry.idle_reason.map(|r| format!("{r:?}").to_uppercase()),
            title,
            artist,
            album,
            subtitle,
            content_id: media.map(|m| m.content_id.clone()).unwrap_or_default(),
            content_type: media.map(|m| m.content_type.clone()).unwrap_or_default(),
            stream_type: media
                .map(|m| m.stream_type.to_string())
                .unwrap_or_default(),
            duration_secs: media.and_then(|m| m.duration),
            position_secs: entry.current_time,
            playback_rate: entry.playback_rate,
            image_url,
            media_session_id: entry.media_session_id,
        }
    }
}

/// `h:mm:ss` / `m:ss` for a duration or playhead in seconds.
///
/// Used by the menu and by nothing on the bus: MQTT publishes the raw seconds,
/// because a subscriber can format but cannot un-format.
pub fn format_secs(secs: f32) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "-".to_string();
    }
    let total = secs as u64;
    let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> DeviceStatus {
        DeviceStatus {
            friendly_name: "Garage".into(),
            host: "10.0.0.5".into(),
            port: 8009,
            volume_level: Some(0.5),
            muted: Some(false),
            standby: false,
            active_input: true,
            app_id: String::new(),
            app_display_name: String::new(),
            app_status_text: String::new(),
            session_id: String::new(),
            transport_id: String::new(),
            now_playing: None,
            polled_at_unix: 0,
        }
    }

    #[test]
    fn volume_percent_rounds_rather_than_truncates() {
        let mut s = base();
        s.volume_level = Some(0.995);
        assert_eq!(s.volume_percent(), Some(100));
        s.volume_level = Some(0.334);
        assert_eq!(s.volume_percent(), Some(33));
        s.volume_level = None;
        assert_eq!(s.volume_percent(), None);
    }

    /// A device that reports a level outside 0–1 must not overflow the u8 cast.
    #[test]
    fn volume_percent_clamps_out_of_range_levels() {
        let mut s = base();
        s.volume_level = Some(4.0);
        assert_eq!(s.volume_percent(), Some(100));
        s.volume_level = Some(-1.0);
        assert_eq!(s.volume_percent(), Some(0));
    }

    #[test]
    fn summary_prefers_mute_over_the_level_behind_it() {
        let mut s = base();
        s.muted = Some(true);
        assert!(s.summary().starts_with("muted"));
    }

    #[test]
    fn summary_distinguishes_standby_from_idle() {
        let mut s = base();
        s.standby = true;
        assert!(s.summary().contains("standby"));
        s.standby = false;
        assert!(s.summary().contains("idle"));
    }

    #[test]
    fn format_secs_grows_an_hours_field_only_when_needed() {
        assert_eq!(format_secs(0.0), "0:00");
        assert_eq!(format_secs(65.4), "1:05");
        assert_eq!(format_secs(3661.0), "1:01:01");
        // A live stream reports no duration; callers pass what they have.
        assert_eq!(format_secs(-1.0), "-");
        assert_eq!(format_secs(f32::NAN), "-");
    }
}
