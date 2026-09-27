// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! The LOAD verb, and the honest reading of what its reply means.

use rust_cast::channels::media::Media;
use rust_cast::channels::receiver::CastDeviceApp;

use super::{CastError, PlayerState, Session, StreamType};

impl Session {
    /// Hand the device a sound.
    ///
    /// This is the Cast V2 `LOAD` on `urn:x-cast:com.google.cast.media`, and it
    /// is the one verb that puts new content on a device rather than nudging
    /// whatever was already there. `play`/`pause`/`stop` are transport over an
    /// existing session; without this there is none to transport.
    ///
    /// The Default Media Receiver is launched first, unconditionally. A `LOAD`
    /// is addressed to an application's transport, so there has to be one, and
    /// launching an app that is already running is how the Cast protocol says
    /// "give me its session" — the receiver answers with the running instance
    /// rather than restarting it.
    ///
    /// **This interrupts whatever the device was doing.** Launching the Default
    /// Media Receiver over a running Spotify or YouTube session ends it, and
    /// nothing here can put it back — a sender cannot resume another sender's
    /// session. Callers that care must check [`Session::status`] first.
    ///
    /// `content_id` is a URL the DEVICE will fetch, from its own network
    /// position. `content_type` is the MIME type the device is told to expect;
    /// [`guess_content_type`] covers the handful of extensions a chime or a
    /// test tone actually arrives as.
    pub fn load(
        &self,
        content_id: &str,
        content_type: &str,
        stream_type: StreamType,
    ) -> Result<Loaded, CastError> {
        let app = self
            .device
            .receiver
            .launch_app(&CastDeviceApp::DefaultMediaReceiver)?;

        // The media channel lives behind the app's transport, not the platform
        // receiver — same virtual connection `now_playing` opens to read.
        self.device
            .connection
            .connect(app.transport_id.to_string())?;

        let media = Media {
            content_id: content_id.to_string(),
            stream_type,
            content_type: content_type.to_string(),
            metadata: None,
            duration: None,
        };

        let status = self
            .device
            .media
            .load(app.transport_id.clone(), app.session_id.clone(), &media)?;

        let entry = status.entries.first();
        Ok(Loaded {
            player_state: entry
                .map(|e| {
                    accepted_state(
                        e.player_state,
                        e.idle_reason.is_some(),
                        e.extended_status.is_some(),
                    )
                })
                .unwrap_or(PlayerState::Idle),
            media_session_id: entry.map(|e| e.media_session_id),
            // The receiver fills this in once it has read enough of the stream
            // to know. Absent is normal on the LOAD response itself.
            duration_secs: entry.and_then(|e| e.media.as_ref()).and_then(|m| m.duration),
            // Carried because a LOAD that the receiver ACCEPTED and then could
            // not play answers `Ok` with `Idle` here, and this field is the
            // only thing that says why. Dropping it is how a chime that never
            // made a sound reads as a chime that worked.
            // Uppercased, to the SAME spelling `status.rs:210` produces.
            // Upstream has no `Display` for `IdleReason`, so `Debug` is the
            // name — and `Debug` gives `Error`, while the wire and `status.rs`
            // both say `ERROR`. Two spellings of one reason inside one crate
            // is a comparison waiting to fail; PLAN-896.01 made them one.
            idle_reason: entry
                .and_then(|e| e.idle_reason.as_ref())
                .map(|r| format!("{r:?}").to_uppercase()),
        })
    }
}

/// What a LOAD reply actually means, as a player state.
///
/// The top-level `playerState` of a LOAD reply is `IDLE` on every device on
/// this bench, whether the load goes on to play or not: the receiver has taken
/// the request and has not started yet, and it says so in
/// `extendedStatus.playerState: LOADING` rather than in the field a caller
/// reads. Reporting the top-level field alone turns *about to try* into *doing
/// nothing* — which is exactly how a LOAD that never made a sound read as a
/// LOAD that worked, and cost a bench session to find.
///
/// So an `IDLE` with no `idleReason` and an `extendedStatus` present is
/// reported as [`PlayerState::Buffering`]; upstream defines that as "in PLAY
/// mode but not actively playing content", which is what LOADING is. An `IDLE`
/// that carries a reason is left exactly as it came: the reason IS the outcome,
/// and promoting it would hide a failure behind a hopeful state.
fn accepted_state(state: PlayerState, has_idle_reason: bool, loading: bool) -> PlayerState {
    if state == PlayerState::Idle && !has_idle_reason && loading {
        PlayerState::Buffering
    } else {
        state
    }
}

/// What one `LOAD` produced.
///
/// **This is the receiver ACCEPTING the request, not the sound being made.**
/// The outcome — `LOAD_FAILED`, or a `FINISHED` when the content ends — arrives
/// in a later, *unsolicited* `MEDIA_STATUS` that `rust_cast`'s `media.load()`
/// filters out, because it matches only the reply carrying its own `requestId`.
/// Nothing here waits for it, and that is deliberate: a `Garage speaker` on
/// build 1.68 answered `LOAD_FAILED` about two seconds later, but a
/// `Family Room speaker` handed a URL it could not open answered **none** of
/// sixteen `GET_STATUS` requests over the following eight seconds — it was
/// still inside the fetch's own TCP timeout. A blocking poll here would hang
/// the caller for minutes on that device.
#[derive(Clone, Debug, PartialEq)]
pub struct Loaded {
    /// What the LOAD reply means, as a player state — see [`accepted_state`].
    ///
    /// `Buffering` here is *accepted and loading*, which is as much as a LOAD
    /// reply can honestly say. It is not a promise of sound.
    pub player_state: PlayerState,
    /// The receiver's id for this playback, when it gave one.
    pub media_session_id: Option<i32>,
    /// How long the receiver thinks the content is, when it already knows.
    pub duration_secs: Option<f32>,
    /// Why the player is idle, when it is and the receiver said. `ERROR` here
    /// alongside an `Ok` return is a LOAD the device took and could not play.
    ///
    /// Usually absent in a LOAD reply, and its absence is not good news — see
    /// the type's own note above. It is the field to read on a *status* poll,
    /// where the receiver has had time to answer.
    pub idle_reason: Option<String>,
}

/// The MIME type to tell a Cast device to expect, from a URL's extension.
///
/// A guess, and deliberately a small one: the receiver rejects a LOAD whose
/// `contentType` it cannot play, so the failure mode of a wrong answer here is
/// a clear protocol error rather than silence. `audio/mpeg` is the fallback
/// because every Cast device plays MP3 and a chime is an MP3 far more often
/// than it is anything else.
pub fn guess_content_type(content_id: &str) -> &'static str {
    // Query strings and fragments are not part of the filename.
    let path = content_id
        .split(['?', '#'])
        .next()
        .unwrap_or(content_id);
    let extension = path
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    match extension.as_str() {
        "wav" => "audio/wav",
        "ogg" | "opus" => "audio/ogg",
        "flac" => "audio/flac",
        "m4a" | "aac" => "audio/mp4",
        "webm" => "audio/webm",
        _ => "audio/mpeg",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_type_is_read_off_the_extension_not_the_host() {
        assert_eq!(guess_content_type("http://h/chime.wav"), "audio/wav");
        assert_eq!(guess_content_type("http://h/a.b/chime.flac"), "audio/flac");
        assert_eq!(guess_content_type("http://h/chime.OGG"), "audio/ogg");
        // A dotted host with no extension must not be read as one.
        assert_eq!(guess_content_type("http://44.44.44.156/chime"), "audio/mpeg");
    }

    #[test]
    fn a_query_is_not_part_of_the_filename() {
        assert_eq!(guess_content_type("http://h/chime.wav?v=2"), "audio/wav");
        assert_eq!(guess_content_type("http://h/chime.wav#t=0"), "audio/wav");
        // and the query's own dots do not become the extension
        assert_eq!(guess_content_type("http://h/chime?f=x.mp3"), "audio/mpeg");
    }

    // The shape every LOAD reply on this bench came back in, on three devices:
    // IDLE, no idleReason, extendedStatus LOADING. Reported as Idle it reads as
    // "the device did nothing", which is the false negative this maps away.
    #[test]
    fn an_accepted_load_does_not_report_as_idle() {
        assert_eq!(
            accepted_state(PlayerState::Idle, false, true),
            PlayerState::Buffering
        );
    }

    // An idleReason IS the outcome. Promoting it would hide a failure behind a
    // hopeful state, which is the exact defect in the other direction.
    #[test]
    fn a_reason_for_being_idle_survives_the_mapping() {
        assert_eq!(
            accepted_state(PlayerState::Idle, true, true),
            PlayerState::Idle
        );
        assert_eq!(
            accepted_state(PlayerState::Idle, true, false),
            PlayerState::Idle
        );
    }

    // Idle with neither a reason nor an extendedStatus is a receiver that has
    // genuinely nothing loaded, and must not be dressed up as buffering.
    #[test]
    fn an_idle_receiver_with_nothing_loaded_stays_idle() {
        assert_eq!(
            accepted_state(PlayerState::Idle, false, false),
            PlayerState::Idle
        );
    }

    // Every state the receiver states outright is passed through untouched.
    #[test]
    fn a_state_the_receiver_stated_is_never_rewritten() {
        for state in [
            PlayerState::Playing,
            PlayerState::Buffering,
            PlayerState::Paused,
        ] {
            assert_eq!(accepted_state(state, false, true), state);
            assert_eq!(accepted_state(state, false, false), state);
        }
    }
}
