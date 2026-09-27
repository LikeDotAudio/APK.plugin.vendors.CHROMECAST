// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! Putting the volume back after a chime, and measuring whether it went back.

use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use super::verdict::state_is_sounding;
use crate::discovery::CastEndpoint;
use crate::session::bounded::bounded;
use crate::session::Session;

/// How far a read-back level may sit from the one asked for and still count as
/// restored. Devices quantise: asking for 0.71 and reading 0.70 is the device
/// behaving correctly, and `set_volume` already says so.
const VOLUME_STEP_TOLERANCE: f32 = 0.03;

/// What the restore session did, and what it saw while it was there.
///
/// The second half is why this is a struct and not the `bool` it used to be.
/// `restore` has to call [`Session::status`] anyway — `ok` is a read-back, not
/// an intention — and that [`DeviceStatus`] already carries the `idle_reason`
/// no LOAD reply can: the outcome arrives in a later, *unsolicited*
/// `MEDIA_STATUS`, and this session opens after the whole length of the sound.
/// It was built, read for one float and one bool, and dropped. PLAN-896.01.
pub(super) struct Restored {
    /// What the restore session amounted to — see [`RestoreOutcome`].
    pub(super) outcome: RestoreOutcome,
    /// Why the player was idle, as this session read it back.
    pub(super) idle_reason: Option<String>,
    /// Whether the device was still sounding when this session read it back.
    pub(super) still_playing: bool,
}

impl Restored {
    /// A restore that never got far enough to read anything.
    ///
    /// Every field says *unknown*, and that is not the same as "nothing was
    /// wrong": [`Chime::verdict`] turns it into [`ChimeVerdict::Unknown`]
    /// rather than into a success.
    pub(super) fn nothing_read() -> Self {
        Restored {
            outcome: RestoreOutcome::NotAsked,
            idle_reason: None,
            still_playing: false,
        }
    }

    /// A restore the CALLER gave up on at its ceiling.
    ///
    /// Not [`Self::nothing_read`], and the difference is the whole of
    /// PLAN-897.02: that one is a session that opened and got nowhere, this one
    /// is a session that may still be running on an abandoned thread. Both read
    /// nothing back, and only one of them means the device is still being
    /// talked to.
    pub(super) fn stalled() -> Self {
        Restored {
            outcome: RestoreOutcome::Stalled,
            idle_reason: None,
            still_playing: false,
        }
    }
}

/// What a chime's restore session amounted to.
///
/// Four cases and not a `bool`, for the reason [`ChimeVerdict`](crate::session::ChimeVerdict) has five: the
/// field used to be `restored: bool`, and `false` was carrying three different
/// facts at once — the device came back wrong, the session never got a reading
/// out of it, and (once this was bounded) the caller stopped waiting. A speaker
/// left loud because the restore was abandoned and one left loud because the
/// device answered with the wrong level need different people looking at them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestoreOutcome {
    /// The level and mute state were read back off the device and matched.
    /// The only case in which the device is known to be as it was found.
    Confirmed,
    /// The restore session ran and read the device back, and what it read did
    /// not match what was found. The device is still where the chime left it.
    NotConfirmed,
    /// The session got no reading at all — it could not be opened, or one of
    /// the calls in it errored. Nothing is known about where the device is.
    NotAsked,
    /// The caller gave up at [`DEFAULT_RESTORE_CEILING`](crate::session::DEFAULT_RESTORE_CEILING). **The work was
    /// abandoned, not cancelled** — the same contract [`bounded`] documents —
    /// so the restore may yet complete on a thread nobody is waiting on.
    Stalled,
}

impl RestoreOutcome {
    /// Whether the device is KNOWN to be back the way it was found.
    ///
    /// Only [`Self::Confirmed`] answers yes. The other three are degrees of
    /// not knowing, and this deliberately does not rank them — a caller that
    /// wants to say which should match on the variant.
    pub fn is_confirmed(self) -> bool {
        matches!(self, RestoreOutcome::Confirmed)
    }
}

/// Put a device's level and mute state back, and say what it saw doing it.
///
/// Read back rather than assumed: devices quantise a level, so the check is
/// "within one step", not equality. A device that reported no level in the
/// first place has nothing to restore and is trivially restored.
pub(super) fn restore(
    endpoint: &CastEndpoint,
    level: Option<f32>,
    muted: Option<bool>,
    connect_timeout: Duration,
    ceiling: Duration,
) -> Restored {
    // The endpoint is cloned because the work outlives this call: `bounded`
    // ABANDONS a worker it gives up on, so nothing here may be borrowed by it.
    let endpoint = endpoint.clone();
    bounded_restore(ceiling, move || {
        restore_now(&endpoint, level, muted, connect_timeout)
    })
}

/// Run a restore with a declared ceiling on the CALLER's wait.
///
/// Split out from [`restore`] so the bound can be tested without a speaker:
/// the work inside a real restore is four blocking round trips against
/// hardware, and the thing worth asserting — that a caller comes back at the
/// ceiling and says so — is true of any work that never returns.
///
/// A fresh flag per call, unlike [`BoundedStatus`](crate::session::BoundedStatus): a chime is one-shot and
/// caller-initiated, so there is no second call to protect from spawning a
/// second abandoned thread. The flag is still what clears the worker's guard.
fn bounded_restore<F>(ceiling: Duration, work: F) -> Restored
where
    F: FnOnce() -> Restored + Send + 'static,
{
    let outstanding = Arc::new(AtomicBool::new(false));
    match bounded(ceiling, &outstanding, work) {
        Ok(restored) => restored,
        // Ceiling, Outstanding and Vanished all mean the same thing to a
        // caller here: no reading came back and the device may still be being
        // talked to. `Restored::stalled` is that, and it is NOT `nothing_read`.
        Err(_) => Restored::stalled(),
    }
}

/// The restore itself, on whatever thread [`bounded_restore`] put it on.
fn restore_now(
    endpoint: &CastEndpoint,
    level: Option<f32>,
    muted: Option<bool>,
    connect_timeout: Duration,
) -> Restored {
    let Ok(session) = Session::open(endpoint, connect_timeout) else {
        return Restored::nothing_read();
    };
    if let Some(level) = level
        && session.set_volume(level).is_err()
    {
        return Restored::nothing_read();
    }
    if muted == Some(true) && session.set_muted(true).is_err() {
        return Restored::nothing_read();
    }
    let Ok(after) = session.status() else {
        return Restored::nothing_read();
    };
    let level_ok = match (level, after.volume_level) {
        (None, _) => true,
        (Some(want), Some(got)) => (want - got).abs() <= VOLUME_STEP_TOLERANCE,
        (Some(_), None) => false,
    };
    // ONE status read, the one that already existed, taken after the level went
    // back. Deliberately not a second read before the restore: neither field
    // pulled out here is disturbed by a volume change — a `SET_VOLUME` does not
    // stop playback and does not invent an idle reason — and PLAN-897.02, which
    // put the ceiling on this whole function, was about `chime` and `restore`
    // making too many unbounded reads, not too few.
    let playing = after.now_playing.as_ref();
    Restored {
        outcome: if level_ok && after.muted == muted {
            RestoreOutcome::Confirmed
        } else {
            RestoreOutcome::NotConfirmed
        },
        idle_reason: playing.and_then(|np| np.idle_reason.clone()),
        still_playing: playing.is_some_and(|np| state_is_sounding(&np.player_state)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use crate::session::bounded::tests::NEVER;

    // The restore at the end of a chime is four round trips against hardware,
    // and before PLAN-897.02 the caller waited for all of them with no bound.
    // A speaker that wedges mid-restore is left at the chime's level, so the
    // wait that matters most was the one nobody had put a ceiling on.
    #[test]
    fn a_restore_that_never_returns_comes_back_at_its_ceiling() {
        let started = Instant::now();
        let restored = bounded_restore(Duration::from_millis(50), || {
            std::thread::sleep(NEVER);
            Restored::nothing_read()
        });
        let waited = started.elapsed();

        assert_eq!(restored.outcome, RestoreOutcome::Stalled);
        assert!(waited < Duration::from_secs(1), "waited {waited:?}");
    }

    // Stalled is not NotAsked and neither is Confirmed. The bool this replaced
    // said `false` to all three, which is how a speaker left loud by an
    // abandoned restore read the same as one the device answered wrong.
    #[test]
    fn a_stalled_restore_is_not_a_restore_that_ran_and_failed() {
        assert_ne!(Restored::stalled().outcome, Restored::nothing_read().outcome);
        assert!(!Restored::stalled().outcome.is_confirmed());
        assert!(!Restored::nothing_read().outcome.is_confirmed());
        assert!(RestoreOutcome::Confirmed.is_confirmed());
        assert!(!RestoreOutcome::NotConfirmed.is_confirmed());
    }

    // Work that finishes inside the ceiling keeps its own answer -- the bound
    // must not turn a real restore into a stall.
    #[test]
    fn a_restore_inside_its_ceiling_keeps_what_it_read() {
        let restored = bounded_restore(Duration::from_secs(5), || Restored {
            outcome: RestoreOutcome::Confirmed,
            idle_reason: Some("FINISHED".to_string()),
            still_playing: false,
        });
        assert_eq!(restored.outcome, RestoreOutcome::Confirmed);
        assert_eq!(restored.idle_reason.as_deref(), Some("FINISHED"));
    }
}
