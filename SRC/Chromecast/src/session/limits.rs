// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! Every public default ceiling and level, and the tests that keep them ordered.

use std::time::Duration;

/// How long to wait for the TCP port before giving up on a device.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

/// Longest a bounded status read makes its caller wait before abandoning it.
///
/// A ceiling this crate declares, because the alternative is inheriting the
/// OS's: a device that takes the TLS handshake and then answers nothing blocks
/// on a socket `rust_cast` owns, and on Linux that read ends when the kernel
/// gives up on the connection — minutes, not seconds.
///
/// Ten seconds is two heartbeat intervals. The module header measures a whole
/// poll at well under one, and [`DEFAULT_CONNECT_TIMEOUT`] already spends three
/// of the ten, so a slow-but-answering device is never abandoned by this bound
/// while a wedged one costs a caller ten seconds instead of a hundred and
/// twenty. Measured 2026-09-07: `Family Room speaker` answered none of sixteen
/// `GET_STATUS` requests over eight seconds — it was inside a fetch's own TCP
/// timeout — while `Garage speaker` on build 1.68 failed in about two.
pub const DEFAULT_STATUS_CEILING: Duration = Duration::from_secs(10);

/// A ceiling for the restore session at the end of a [`chime`](fn@crate::session::chime), and NOT the
/// poll's — the two bound different amounts of work.
///
/// [`DEFAULT_STATUS_CEILING`] covers one round trip after a connect. A restore
/// is up to four: `SET_VOLUME`, sometimes `SET_MUTED`, and the `GET_STATUS`
/// that reads the level back, on top of the same connect. Giving it the poll's
/// ten seconds would abandon a slow-but-answering device partway through
/// putting the volume back, which is the one failure this crate has already
/// made once for real.
///
/// Fifteen is under [`DEFAULT_CHIME_SETTLE`], so a restore cannot outlast the
/// sound it follows, and far under the two-minute inheritance it replaces. The
/// worst case it buys: a speaker wedged mid-restore is left at the chime's
/// level, reported as [`RestoreOutcome::Stalled`](crate::session::RestoreOutcome::Stalled), instead of parking a command
/// thread for the length of a Linux connect timeout while saying nothing.
/// PLAN-897.02.
pub const DEFAULT_RESTORE_CEILING: Duration = Duration::from_secs(15);

/// How loud a chime rings when the caller does not say.
///
/// Not the level the device was found at: a bench speaker left at full scale
/// overnight would ring the hour at full scale, and a chime that startles the
/// room is a chime somebody unplugs. The level found is restored afterwards —
/// see [`chime`](fn@crate::session::chime), which is a free function and not a `Session` method — so this
/// is borrowed, not imposed.
pub const DEFAULT_CHIME_LEVEL: f32 = 0.35;

/// Longest a chime is allowed to hold a device before its volume is put back.
///
/// A CEILING AND, TODAY, ALSO THE DURATION. This said "a ceiling, not a
/// duration: `Session::chime` returns as soon as the player goes idle", and
/// [`chime`](fn@crate::session::chime) has never done that — it sleeps the whole wait with no socket
/// held, because nothing watches the device while the sound plays and the only
/// early exit available would be the blocking poll the module header measures
/// as unsafe on a stalled device. The receiver's own reported duration does
/// shorten the wait when it gave one, capped by this. Corrected against the
/// code by PLAN-896.01.
///
/// AND THE EARLY EXIT IS REFUSED, NOT DEFERRED — PLAN-896.02, ruled 2026-09-10.
/// The exit condition would be `now_playing.idle_reason` becoming `Some`, and
/// the only way to see it is to ask the device while the sound plays. The
/// module header above measures what that costs on the device that needs it
/// most: a `Family Room speaker` handed a URL it could not open answered NONE of
/// sixteen `GET_STATUS` requests over eight seconds, because it was inside the
/// fetch's own TCP timeout and `rust_cast` exposes no socket a read timeout can
/// be set on. A bounded worker thread could abandon that read, but the thread
/// behind it stays wedged for as long as the device holds it, and the wait it
/// would shorten is already bounded — by the receiver's own duration when it
/// gives one and by this ceiling when it does not. Buying seconds off a chime
/// with a thread that may never come back is the wrong trade, so the blind
/// sleep is the contract rather than a placeholder for one. `chime_wait` below
/// is the whole of the arithmetic and is testable on its own.
///
/// It exists because the restore must happen even when the device never reports
/// finishing — a stream that stalls must not leave the speaker parked at the
/// chime's level forever.
pub const DEFAULT_CHIME_SETTLE: Duration = Duration::from_secs(20);

#[cfg(test)]
mod tests {
    use super::*;

    // The restore ceiling is its own number and has to sit in its own window:
    // above the connect it contains, and under the settle it follows, or a
    // restore could outlast the sound it is putting the volume back after.
    #[test]
    fn the_restore_ceiling_sits_above_the_connect_and_under_the_settle() {
        assert!(DEFAULT_RESTORE_CEILING > DEFAULT_CONNECT_TIMEOUT);
        assert!(DEFAULT_RESTORE_CEILING <= DEFAULT_CHIME_SETTLE);
        // It bounds four round trips where the poll bounds one, so it is the
        // larger of the two on purpose. PLAN-897.02.
        assert!(DEFAULT_RESTORE_CEILING > DEFAULT_STATUS_CEILING);
    }

    // A ceiling nobody declared is the OS's, which is what this whole file is
    // about. Assert the declared one is between the connect timeout it contains
    // and the two-minute inheritance it replaces.
    #[test]
    fn the_declared_ceiling_sits_between_the_probe_and_the_os() {
        assert!(DEFAULT_STATUS_CEILING > DEFAULT_CONNECT_TIMEOUT);
        assert!(DEFAULT_STATUS_CEILING < Duration::from_secs(120));
    }
}
