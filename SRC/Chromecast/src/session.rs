// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! One Cast V2 conversation, opened and closed around each piece of work.
//!
//! # Why the connection is short-lived
//!
//! Cast V2 keeps a session alive with a heartbeat: the device sends `PING` on
//! `urn:x-cast:com.google.cast.tp.heartbeat` roughly every five seconds and
//! drops the socket if a few go unanswered. `rust_cast` will happily answer —
//! `heartbeat.pong()` — but its `receive()` blocks when the buffer is empty and
//! it exposes no way to drain pending messages without blocking, so an idle
//! sender cannot both wait for a `PING` and stay responsive to its own caller
//! without a second thread per device holding the socket.
//!
//! A status poll takes well under one heartbeat interval end to end. So this
//! module opens a session, asks its question, and closes — the heartbeat never
//! becomes our problem, and there is no long-lived socket to reconnect after a
//! device reboots, a VLAN blips, or someone unplugs a speaker. The cost is a
//! TLS handshake per poll, which at a poll interval measured in seconds is
//! noise.
//!
//! # Known limitation, stated plainly
//!
//! `rust_cast` builds its own `TcpStream` internally and never exposes it, so
//! no read timeout can be set on the socket and no watchdog can close it from
//! outside. A blocked read is therefore ABANDONED, never cancelled — which is
//! what [`BoundedStatus`] does: it bounds the CALLER at a declared ceiling and
//! leaves the worker parked until the OS errors the read. Beside it, and not
//! instead of it: [`Session::open`] pre-probes the port with a real connect
//! timeout, and media status is asked only of an app advertising media.
//!
//! # A cast device fetches its own media
//!
//! [`Session::load`] hands the device a URL, not bytes. The device opens that
//! URL itself, from where it is standing, so a `file://` path or a
//! `127.0.0.1` address means nothing to it — the host must be reachable on the
//! device's own network. This module does not decide where that host is; it
//! takes a `content_id` and says so plainly when the device refuses one.
//!
//! # LOAD works. The URL has to be reachable FROM THE DEVICE — measured 2026-09-07
//!
//! A LOAD through `rust_cast` 0.21 plays. Against `Garage speaker` (cast build
//! 1.68) the wire sequence this module sends — LAUNCH `CC1AD845`, CONNECT to
//! the app transport, LOAD — reached `playerState: PLAYING` with the receiver
//! reporting the file's own duration, and the serving side logged
//! `GET /probe-tone.mp3 200` **from the speaker's own address**.
//!
//! The `rust_cast` CONNECT payload is NOT the problem, and this is written down
//! because the opposite was. `{"type":"CONNECT","userAgent":"RustCast"}` with no
//! `origin`, no `senderInfo` and no `connType` opens the virtual connection to
//! an application's transport perfectly well: the receiver answers
//! `senderConnected: true` and accepts the LOAD. The same LOAD sent behind a
//! CONNECT carrying all three failed and succeeded in exactly the same cases, so
//! the richer payload changes nothing here. Do not fork or bump the crate for it.
//!
//! What actually failed on this bench was the fetch, and it failed OUTSIDE this
//! crate: the host runs `ufw` with `DEFAULT_INPUT_POLICY="DROP"` and no rule for
//! the media port, so the speaker's SYN to the serving host was dropped by the
//! host it was aimed at — `SRC=44.44.44.154 DST=44.44.44.156 DPT=8767` in
//! `/var/log/ufw.log`, four times, once per retry. A `content_id` this crate
//! cannot make audible is nearly always an address the device cannot open, and
//! the two places to look are the firewall on the serving host and whether the
//! server is bound to a LAN address rather than to loopback. PLAN-658.01.

use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

// Re-exported because they appear in this module's public signatures. A
// `StreamType` argument on [`Session::load`] that a caller outside this crate
// cannot name is a method nobody outside this crate can call — which is how the
// first version of it shipped, and how the bench probe found out.
pub use rust_cast::channels::media::{PlayerState, StreamType};

use crate::discovery::CastEndpoint;

mod bounded;
mod device;
mod error;
mod limits;
mod load;
mod poll;
mod transport;

pub use limits::{
    DEFAULT_CHIME_LEVEL, DEFAULT_CHIME_SETTLE, DEFAULT_CONNECT_TIMEOUT, DEFAULT_RESTORE_CEILING,
    DEFAULT_STATUS_CEILING,
};
pub use error::CastError;
pub use device::{Session, probe};
pub use load::{Loaded, guess_content_type};
pub use poll::{BoundedStatus, read_status};

use bounded::bounded;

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

/// How far a read-back level may sit from the one asked for and still count as
/// restored. Devices quantise: asking for 0.71 and reading 0.70 is the device
/// behaving correctly, and `set_volume` already says so.
const VOLUME_STEP_TOLERANCE: f32 = 0.03;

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
/// [`Loaded`]). Until PLAN-896.01 that was the whole story a `Chime` told, so a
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
fn verdict_of(idle_reason: Option<&str>, still_playing: bool) -> ChimeVerdict {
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

/// Whether a [`NowPlaying::player_state`] means the device still has the sound.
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
fn state_is_sounding(player_state: &str) -> bool {
    player_state.eq_ignore_ascii_case("PLAYING")
        || player_state.eq_ignore_ascii_case("BUFFERING")
        || player_state.eq_ignore_ascii_case("LOADING")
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

/// What the restore session did, and what it saw while it was there.
///
/// The second half is why this is a struct and not the `bool` it used to be.
/// `restore` has to call [`Session::status`] anyway — `ok` is a read-back, not
/// an intention — and that [`DeviceStatus`] already carries the `idle_reason`
/// no LOAD reply can: the outcome arrives in a later, *unsolicited*
/// `MEDIA_STATUS`, and this session opens after the whole length of the sound.
/// It was built, read for one float and one bool, and dropped. PLAN-896.01.
struct Restored {
    /// What the restore session amounted to — see [`RestoreOutcome`].
    outcome: RestoreOutcome,
    /// Why the player was idle, as this session read it back.
    idle_reason: Option<String>,
    /// Whether the device was still sounding when this session read it back.
    still_playing: bool,
}

impl Restored {
    /// A restore that never got far enough to read anything.
    ///
    /// Every field says *unknown*, and that is not the same as "nothing was
    /// wrong": [`Chime::verdict`] turns it into [`ChimeVerdict::Unknown`]
    /// rather than into a success.
    fn nothing_read() -> Self {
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
    fn stalled() -> Self {
        Restored {
            outcome: RestoreOutcome::Stalled,
            idle_reason: None,
            still_playing: false,
        }
    }
}

/// What a chime's restore session amounted to.
///
/// Four cases and not a `bool`, for the reason [`ChimeVerdict`] has five: the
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
    /// The caller gave up at [`DEFAULT_RESTORE_CEILING`]. **The work was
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
fn restore(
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
/// A fresh flag per call, unlike [`BoundedStatus`]: a chime is one-shot and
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
    use super::bounded::tests::NEVER;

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
