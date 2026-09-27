// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! Ring one sound in three short sessions, and how long the level is held.

use std::time::Duration;

use super::{CastError, Session, StreamType, DEFAULT_CHIME_LEVEL, DEFAULT_RESTORE_CEILING, guess_content_type};
use crate::discovery::CastEndpoint;

mod restore;
mod verdict;

pub use restore::RestoreOutcome;
pub use verdict::{Chime, ChimeVerdict};

use restore::restore;

/// Added to a receiver-reported duration before the volume is put back, so the
/// last note is not clipped by the restore.
const CHIME_TAIL: Duration = Duration::from_millis(750);

/// How long to hold the chime's level, given what the receiver said about the
/// clip's length.
///
/// PULLED OUT OF `chime()` SO IT CAN BE ASSERTED — PLAN-896.02. It was four
/// chained combinators inside a function that opens two sockets and sleeps, so
/// the only way to check the arithmetic was to read it, and the arithmetic is
/// the part with the edge cases: a receiver reporting `0.0`, `NaN`, `inf`, or a
/// twelve-minute podcast where a doorbell was expected.
///
/// `None`, and any duration that is not a finite positive number, mean the
/// receiver told us nothing usable — then the wait is `settle` outright. A
/// usable duration gets [`CHIME_TAIL`] added so the restore does not clip the
/// last note, and the result is capped by `settle` either way: a stream that
/// never finishes must not park a speaker at the chime's level for the rest of
/// the day, which is what `settle` exists for.
fn chime_wait(duration_secs: Option<f32>, settle: Duration) -> Duration {
    duration_secs
        .filter(|d| d.is_finite() && *d > 0.0)
        .map(|d| Duration::from_secs_f32(d) + CHIME_TAIL)
        .unwrap_or(settle)
        .min(settle)
}

/// Ring one sound on a device and put the device back the way it was found.
///
/// # Why this is a free function and not a method
///
/// It is **three** short sessions, not one long one, and that is forced by the
/// limitation this module opens with: `rust_cast` never answers the device's
/// `PING`, so a session held open across the length of a sound is dropped by
/// the device partway through. Measured, not feared — the first live run held
/// one session for the whole chime, and the volume restore written onto it at
/// the end reached a socket the speaker had already closed. The speaker stayed
/// at the chime's level.
///
/// So: open, read and set and load, close. Wait with no socket held. Open
/// again, restore, close. The restore is a fresh conversation and cannot be
/// lost to a session that expired while a sound was playing.
///
/// # What it cannot put back
///
/// The volume and the mute state, yes. **Not the app that was running** — see
/// [`Session::load`]: a chime interrupts a device that was already playing
/// something, and no sender can resume another sender's session.
pub fn chime(
    endpoint: &CastEndpoint,
    content_id: &str,
    level: Option<f32>,
    settle: Duration,
    connect_timeout: Duration,
) -> Result<Chime, CastError> {
    let ring_at = level.unwrap_or(DEFAULT_CHIME_LEVEL);

    // --- session one: find out where it was, set the chime level, load ---
    let (found_level, found_muted, outcome) = {
        let session = Session::open(endpoint, connect_timeout)?;
        let before = session.status()?;
        let (found_level, found_muted) = (before.volume_level, before.muted);

        // Unmute first, then set the level. Both are the same upstream call
        // distinguished by argument type (see `Session::set_muted`), so they
        // are two round trips and cannot be one.
        if found_muted == Some(true) {
            let _ = session.set_muted(false);
        }
        let _ = session.set_volume(ring_at);

        let outcome = session.load(
            content_id,
            guess_content_type(content_id),
            StreamType::Buffered,
        );
        (found_level, found_muted, outcome)
    };

    // --- no socket held while the sound plays ---
    if let Ok(loaded) = &outcome {
        // BLIND, AND THAT IS THE CONTRACT rather than a gap in one — see
        // `DEFAULT_CHIME_SETTLE` for why the early exit was refused. The
        // arithmetic lives in `chime_wait` so it can be tested without a
        // speaker.
        std::thread::sleep(chime_wait(loaded.duration_secs, settle));
    }

    // --- session two: put it back, and prove it went back ---
    let restored = restore(
        endpoint,
        found_level,
        found_muted,
        connect_timeout,
        DEFAULT_RESTORE_CEILING,
    );

    outcome.map(|loaded| Chime {
        player_state: loaded.player_state,
        rang_at: ring_at,
        found_level,
        found_muted,
        restored: restored.outcome,
        // The restore session's reading is the one worth having: it is taken
        // AFTER the sound. The LOAD reply's own reason is kept only as a
        // fallback for the case where that session got no status at all —
        // it is almost always absent (see `Loaded`), and its absence there is
        // not news.
        idle_reason: restored.idle_reason.or(loaded.idle_reason),
        still_playing: restored.still_playing,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // --- how long the chime holds the level ------------------------------
    //
    // The arithmetic `chime()` used to inline. PLAN-896.02's close condition
    // asks for exactly this: "a unit test over the pure part asserts the wait a
    // chime of known duration produces", which could not be written while the
    // computation lived inside a function that opens two sockets and sleeps.

    /// A receiver that reports a length gets that length plus the tail, so the
    /// restore does not clip the last note.
    #[test]
    fn a_reported_duration_becomes_that_duration_plus_the_tail() {
        let settle = Duration::from_secs(20);
        assert_eq!(
            chime_wait(Some(2.0), settle),
            Duration::from_secs(2) + CHIME_TAIL,
        );
    }

    /// A receiver that reports nothing gets the ceiling, which is what the
    /// ceiling is for.
    #[test]
    fn no_reported_duration_waits_the_whole_settle() {
        let settle = Duration::from_secs(20);
        assert_eq!(chime_wait(None, settle), settle);
    }

    /// AND THE CEILING IS A CEILING. A twelve-minute clip where a doorbell was
    /// expected must not park the speaker at the chime's level for twelve
    /// minutes; `settle` is what stops it, and the `+ CHIME_TAIL` must not push
    /// a duration that only just fits back over the top either.
    #[test]
    fn a_long_clip_is_capped_by_the_settle_tail_included() {
        let settle = Duration::from_secs(20);
        assert_eq!(chime_wait(Some(720.0), settle), settle);
        // 19.5s + 0.75s tail is 20.25s, which is over the ceiling.
        assert_eq!(chime_wait(Some(19.5), settle), settle);
        // 19.0s + 0.75s tail is 19.75s, which is not.
        assert_eq!(
            chime_wait(Some(19.0), settle),
            Duration::from_secs_f32(19.0) + CHIME_TAIL,
        );
    }

    /// A NUMBER THAT IS NOT A LENGTH IS NOT A LENGTH. `Duration::from_secs_f32`
    /// panics on a negative or non-finite value, so the filter in front of it is
    /// load-bearing rather than tidy: a receiver reporting `0.0`, `NaN` or `inf`
    /// falls back to the ceiling instead of taking the process down.
    #[test]
    fn an_unusable_reported_duration_falls_back_to_the_settle() {
        let settle = Duration::from_secs(20);
        for reported in [0.0_f32, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(
                chime_wait(Some(reported), settle),
                settle,
                "{reported} is not a clip length",
            );
        }
    }
}
