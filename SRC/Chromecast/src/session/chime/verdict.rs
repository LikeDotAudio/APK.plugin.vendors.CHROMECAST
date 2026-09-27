// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! What a chime amounted to — pure interpretation, no speaker needed.

use super::RestoreOutcome;
use crate::session::PlayerState;

/// What one chime did, and whether it actually put the device back.
///
/// `found_level` and `found_muted` are `Option` because a device that has no
/// volume control — a television answering through its own amplifier — reports
/// neither, and "nothing to restore" is an answer rather than a zero.
///
/// `restored` is a measurement, not an intention. It was `bool`-shaped from the
/// first draft and it earned that: the first live run against a real speaker
/// left it at the chime's level because the restore was written onto a session
/// the device had already dropped, and a swallowed `let _ =` reported success.
///
/// # The outcome, and where it comes from
///
/// `player_state` alone cannot say whether a sound was made: it is what the
/// LOAD REPLY said, and a LOAD reply is the receiver accepting the request (see
/// [`Loaded`](crate::session::Loaded)). Until PLAN-896.01 that was the whole story a `Chime` told, so a
/// chime that made no sound and one that rang came back as the same `Ok` with
/// the same fields — which is the defect this type's [`Chime::verdict`] closes.
///
/// `idle_reason` and `still_playing` come from the **restore session**, and
/// they cost nothing: the private `restore` already reads a status back, because
/// `restored` is a read-back rather than an intention, and that status has
/// always carried a `now_playing.idle_reason`. It was being fetched and thrown
/// away. By the time that session opens, the device has had the whole length of
/// the sound to produce the unsolicited `MEDIA_STATUS` the LOAD reply could not
/// contain — so it is not only free, it is the *right* place to ask.
#[derive(Clone, Debug, PartialEq)]
pub struct Chime {
    /// What the player said after the LOAD.
    ///
    /// **Accepted, not heard.** Read [`Chime::verdict`] for whether a sound
    /// was made; this field cannot answer that and never could.
    pub player_state: PlayerState,
    /// The level the chime actually rang at.
    pub rang_at: f32,
    /// The level the device was found at.
    pub found_level: Option<f32>,
    /// The mute state the device was found in.
    pub found_muted: Option<bool>,
    /// What the restore session at the end of the chime amounted to.
    ///
    /// A measurement, not an intention, and four-valued since PLAN-897.02:
    /// only [`RestoreOutcome::Confirmed`] means the device is known to be back
    /// where it was found. See [`RestoreOutcome`] for why the other three are
    /// not one `false`.
    pub restored: RestoreOutcome,
    /// Why the player was idle, as the restore session read it back —
    /// `FINISHED`, `ERROR`, `CANCELLED` or `INTERRUPTED`, the four upstream
    /// `IdleReason` spellings.
    ///
    /// `None` is not good news: it is either a device still mid-sound, or a
    /// restore session that never got a status out of it. [`Chime::verdict`]
    /// tells those two apart using `still_playing`.
    pub idle_reason: Option<String>,
    /// Whether the device was still `PLAYING`, `BUFFERING` or `LOADING` when
    /// the restore session read it back.
    ///
    /// A sound longer than `settle` is still going at that point, and that is
    /// a normal outcome rather than a failure — but it is a *different* outcome
    /// from a device that answered nothing, and folding the two together is how
    /// a silent chime borrowed a working one's report.
    pub still_playing: bool,
}

impl Chime {
    /// What this chime amounted to, once the device had had time to say.
    ///
    /// Pure, and deliberately: the two interesting outcomes are hardware-only
    /// to *produce* and arithmetic to *interpret*, so the interpretation is
    /// asserted by unit test rather than by a speaker. See [`ChimeVerdict`].
    pub fn verdict(&self) -> ChimeVerdict {
        verdict_of(self.idle_reason.as_deref(), self.still_playing)
    }
}

/// What a chime amounted to — the answer `Chime` could not give before
/// PLAN-896.01.
///
/// Five cases and not two, because "no outcome came back" is a third thing
/// beside rang and failed, and a sound still playing is a fourth. Collapsing
/// any of them into a boolean is how the report this crate prints stopped
/// distinguishing a chime that rang from one the device gave up on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChimeVerdict {
    /// `FINISHED` — the content played to its end. The sound was made.
    Rang,
    /// `ERROR` — the device took the LOAD and could not play it. Silence, and
    /// the reason a chime pointed at an unreachable URL comes back this way.
    Failed,
    /// `CANCELLED` (a STOP) or `INTERRUPTED` (another sender's LOAD). Part of
    /// the sound, at most.
    Interrupted,
    /// Still playing, buffering or loading when the restore session read it
    /// back — the sound outlived the wait rather than failing. Normal for
    /// content longer than `settle`.
    Sounding,
    /// The device said nothing either way: idle with no reason given, or a
    /// restore session that got no status at all. **Not a success** — it is
    /// the absence of the answer, and it is reported as absence.
    Unknown,
}

/// The [`ChimeVerdict`] mapping, split out so a test needs no [`Chime`].
///
/// `eq_ignore_ascii_case` rather than `==`: the reason arrives here as text,
/// and this crate spelled it two ways — `status.rs:210` uppercases upstream's
/// `Debug` (`ERROR`), `Session::load` did not (`Error`). PLAN-896.01 aligned
/// them, and the comparison stays case-blind anyway so that a third producer
/// cannot silently turn every verdict into [`ChimeVerdict::Unknown`].
pub(super) fn verdict_of(idle_reason: Option<&str>, still_playing: bool) -> ChimeVerdict {
    // The reason wins over the state. A device idle FOR a reason is done with
    // the sound one way or the other, and `still_playing` is a sample of a
    // slower fact taken in the same breath.
    if let Some(reason) = idle_reason {
        return if reason.eq_ignore_ascii_case("FINISHED") {
            ChimeVerdict::Rang
        } else if reason.eq_ignore_ascii_case("ERROR") {
            ChimeVerdict::Failed
        } else if reason.eq_ignore_ascii_case("CANCELLED")
            || reason.eq_ignore_ascii_case("INTERRUPTED")
        {
            ChimeVerdict::Interrupted
        } else {
            // A reason upstream has no variant for cannot be read as a success,
            // and minting a sixth verdict for it here would be a guess.
            ChimeVerdict::Unknown
        };
    }
    if still_playing {
        ChimeVerdict::Sounding
    } else {
        ChimeVerdict::Unknown
    }
}

/// Whether a [`NowPlaying::player_state`](crate::status::NowPlaying::player_state) means the device still has the sound.
///
/// A string match, and it has to be one: `status.rs` has already flattened the
/// state to text, and `LOADING` exists only there — upstream keeps it in a
/// separate `ExtendedPlayerState` enum that appears underneath `IDLE`, so there
/// is no single upstream enum to match on. The five spellings this can see are
/// `IDLE`, `PLAYING`, `BUFFERING`, `PAUSED` and `LOADING`, read off upstream's
/// two `Display` impls (`rust_cast-0.21.0/src/channels/media.rs:371,406`).
///
/// `PAUSED` is not sounding. A paused chime is making no noise, and calling it
/// [`ChimeVerdict::Sounding`] would be the same lie in a smaller font.
pub(super) fn state_is_sounding(player_state: &str) -> bool {
    player_state.eq_ignore_ascii_case("PLAYING")
        || player_state.eq_ignore_ascii_case("BUFFERING")
        || player_state.eq_ignore_ascii_case("LOADING")
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::restore::Restored;
    use crate::session::DEFAULT_CHIME_LEVEL;

    // --- the chime's outcome, asserted without a speaker ----------------
    //
    // The two cases the plan's close condition names are hardware-only to
    // PRODUCE — a URL a device cannot fetch, and one it can — and pure
    // arithmetic to INTERPRET. `verdict_of` is that interpretation, lifted out
    // so these tests need no device, and the strings fed to it are upstream's
    // own four `IdleReason` spellings (`rust_cast-0.21.0`'s `FromStr`, at
    // `src/channels/media.rs:433`), not invented ones.

    /// A `Chime` with only the outcome fields set, for the whole-struct tests.
    fn chime_reporting(idle_reason: Option<&str>, still_playing: bool) -> Chime {
        Chime {
            player_state: PlayerState::Idle,
            rang_at: DEFAULT_CHIME_LEVEL,
            found_level: Some(0.5),
            found_muted: Some(false),
            restored: RestoreOutcome::Confirmed,
            idle_reason: idle_reason.map(str::to_string),
            still_playing,
        }
    }

    // The whole point of PLAN-896.01: these two were the same `Ok` with the
    // same fields, and now they are not.
    #[test]
    fn a_chime_that_made_no_sound_does_not_report_what_one_that_rang_reports() {
        let failed = chime_reporting(Some("ERROR"), false);
        let rang = chime_reporting(Some("FINISHED"), false);

        assert_eq!(failed.verdict(), ChimeVerdict::Failed);
        assert_eq!(rang.verdict(), ChimeVerdict::Rang);
        assert_ne!(failed.verdict(), rang.verdict());
        // And the field they used to agree on still agrees, which is why the
        // verdict had to be added rather than the old field reinterpreted.
        assert_eq!(failed.player_state, rang.player_state);
    }

    #[test]
    fn a_sender_taking_the_device_mid_chime_is_neither_a_ring_nor_a_failure() {
        assert_eq!(
            verdict_of(Some("CANCELLED"), false),
            ChimeVerdict::Interrupted
        );
        assert_eq!(
            verdict_of(Some("INTERRUPTED"), false),
            ChimeVerdict::Interrupted
        );
    }

    // A sound longer than `settle` is still going when the restore session
    // looks. That is a normal outcome and must not read as the silent one.
    #[test]
    fn a_sound_still_going_at_the_restore_is_sounding_and_not_unknown() {
        assert_eq!(verdict_of(None, true), ChimeVerdict::Sounding);
        assert_eq!(verdict_of(None, false), ChimeVerdict::Unknown);
    }

    // The reason is the outcome; a stale `still_playing` sampled in the same
    // breath must not overrule it. An `ERROR` that reads as `Sounding` is the
    // original defect wearing a new field.
    #[test]
    fn a_reason_outranks_a_state_sampled_in_the_same_breath() {
        assert_eq!(verdict_of(Some("ERROR"), true), ChimeVerdict::Failed);
        assert_eq!(verdict_of(Some("FINISHED"), true), ChimeVerdict::Rang);
    }

    // Two producers, one reason: `status.rs` uppercases upstream's Debug and
    // `Session::load` did not until PLAN-896.01. Case-blind so a third producer
    // cannot silently turn every verdict into Unknown.
    #[test]
    fn the_reason_is_read_whichever_way_the_crate_spelled_it() {
        assert_eq!(verdict_of(Some("Error"), false), ChimeVerdict::Failed);
        assert_eq!(verdict_of(Some("Finished"), false), ChimeVerdict::Rang);
        assert_eq!(verdict_of(Some("finished"), false), ChimeVerdict::Rang);
    }

    // Silence is never a pass. A reason nobody has a variant for, and a restore
    // that read nothing at all, are both the ABSENCE of the answer.
    #[test]
    fn an_answer_nobody_understands_is_unknown_and_never_a_success() {
        assert_eq!(
            verdict_of(Some("SUBTITLES_OFF"), false),
            ChimeVerdict::Unknown
        );
        assert_eq!(verdict_of(Some(""), false), ChimeVerdict::Unknown);
        let read_nothing = Restored::nothing_read();
        assert_eq!(
            verdict_of(
                read_nothing.idle_reason.as_deref(),
                read_nothing.still_playing
            ),
            ChimeVerdict::Unknown
        );
        assert!(
            !read_nothing.outcome.is_confirmed(),
            "a restore that read nothing is not restored"
        );
    }

    // The five spellings `NowPlaying::player_state` can hold, read off
    // upstream's two Display impls. PAUSED is not sounding: a paused chime is
    // making no noise, and calling it Sounding is the same lie in a smaller
    // font.
    #[test]
    fn only_the_states_that_make_noise_count_as_sounding() {
        assert!(state_is_sounding("PLAYING"));
        assert!(state_is_sounding("BUFFERING"));
        assert!(state_is_sounding("LOADING"));
        assert!(!state_is_sounding("PAUSED"));
        assert!(!state_is_sounding("IDLE"));
        assert!(!state_is_sounding(""));
    }
}
