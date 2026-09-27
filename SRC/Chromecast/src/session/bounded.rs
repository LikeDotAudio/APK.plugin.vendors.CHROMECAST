// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! Run work on a thread with a caller-side ceiling — abandon, not cancel.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Why a bounded wait produced no answer.
///
/// Private: the three cases exist so the tests can name them, and every one of
/// them reaches a caller as a [`CastError::Stalled`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum WaitFault {
    /// The ceiling expired. The worker was ABANDONED, not cancelled.
    Ceiling,
    /// A worker from an earlier call is still running, so nothing was started.
    Outstanding,
    /// The worker dropped its sender without answering — it panicked.
    Vanished,
}

/// Run `work` on its own thread and give up on it after `ceiling`.
///
/// # This does not cancel anything
///
/// Rust cannot kill a thread, and the read this bounds is inside a socket
/// `rust_cast` neither exposes nor lets anyone shut down — so on expiry the
/// worker is **left running**. It unwinds on its own whenever the OS finally
/// errors the blocked read, and `Session`'s `Drop` says goodbye to the device at
/// that point. What is bounded is the CALLER's wait, and calling it a timeout
/// without saying that is how the next reader concludes the socket was closed.
///
/// # Which is why `outstanding` exists
///
/// One abandoned thread per wedged device is a cost; one per poll for the two
/// minutes a Linux connect takes to fail is a leak. `outstanding` is set before
/// the worker starts and cleared by the worker on its way out **however it
/// leaves**, so a caller in a loop can be told [`WaitFault::Outstanding`] and
/// spend no second thread on a device that is already known to be wedged.
pub(super) fn bounded<T, F>(
    ceiling: Duration,
    outstanding: &Arc<AtomicBool>,
    work: F,
) -> Result<T, (WaitFault, Duration)>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    // `swap` rather than load-then-store: two callers arriving together must
    // not both read `false` and both spawn.
    if outstanding.swap(true, Ordering::SeqCst) {
        return Err((WaitFault::Outstanding, Duration::ZERO));
    }

    let (tx, rx) = mpsc::channel();
    let flag = Arc::clone(outstanding);
    let started = Instant::now();
    std::thread::spawn(move || {
        // A guard, not a trailing statement: the flag has to clear even when
        // the work panics, or one panic wedges the endpoint for the process's
        // lifetime with nothing actually blocked on it.
        let _clear = ClearOnDrop(flag);
        let _ = tx.send(work());
    });

    match rx.recv_timeout(ceiling) {
        Ok(value) => Ok(value),
        Err(RecvTimeoutError::Timeout) => Err((WaitFault::Ceiling, started.elapsed())),
        Err(RecvTimeoutError::Disconnected) => Err((WaitFault::Vanished, started.elapsed())),
    }
}

struct ClearOnDrop(Arc<AtomicBool>);

impl Drop for ClearOnDrop {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    // --- the ceiling, asserted without hardware -------------------------
    //
    // The thing under test is the WAIT, not the socket. A closure that sleeps is
    // a device that answers nothing, and it is the only shape of this fault a
    // test can create on a machine with no wedged speaker on it. Sub-second
    // durations throughout: a ceiling test that takes ten seconds is a ceiling
    // test somebody deletes.

    /// Long enough that no scheduler hiccup makes it look like the ceiling.
    pub(in crate::session) const NEVER: Duration = Duration::from_secs(30);

    #[test]
    fn a_wait_that_would_never_end_returns_at_the_ceiling() {
        let flag = Arc::new(AtomicBool::new(false));
        let started = Instant::now();
        let outcome = bounded(Duration::from_millis(50), &flag, || {
            std::thread::sleep(NEVER);
            7u8
        });
        let waited = started.elapsed();

        assert!(matches!(outcome, Err((WaitFault::Ceiling, _))));
        // The bound is the point: the caller is back long before the work is.
        assert!(waited < Duration::from_secs(1), "waited {waited:?}");
    }

    #[test]
    fn work_inside_the_ceiling_comes_back_with_its_answer() {
        let flag = Arc::new(AtomicBool::new(false));
        assert_eq!(bounded(Duration::from_secs(5), &flag, || 42u8), Ok(42));
        // And the flag is clear, so the next call is free to spawn. The worker
        // clears it on its way out, which has already happened by the time its
        // value arrived here -- but not necessarily observably, so wait for it.
        assert!(settles_false(&flag), "flag still set after a clean return");
    }

    // The leak this guards: one abandoned thread per wedged device is a cost, one
    // per poll for the two minutes a Linux connect takes to fail is a leak.
    #[test]
    fn a_second_call_while_the_first_is_abandoned_starts_nothing() {
        let flag = Arc::new(AtomicBool::new(false));
        let spawned = Arc::new(AtomicBool::new(false));

        let first = {
            let spawned = Arc::clone(&spawned);
            bounded(Duration::from_millis(50), &flag, move || {
                spawned.store(true, Ordering::SeqCst);
                std::thread::sleep(NEVER);
            })
        };
        assert!(matches!(first, Err((WaitFault::Ceiling, _))));
        assert!(flag.load(Ordering::SeqCst), "an abandoned read must stay flagged");

        spawned.store(false, Ordering::SeqCst);
        let second = {
            let spawned = Arc::clone(&spawned);
            bounded(Duration::from_millis(50), &flag, move || {
                spawned.store(true, Ordering::SeqCst);
            })
        };
        assert_eq!(second, Err((WaitFault::Outstanding, Duration::ZERO)));
        assert!(
            !spawned.load(Ordering::SeqCst),
            "the second call ran work it should not have started"
        );
    }

    // The flag is a measurement of the abandoned read, not a latch: it goes
    // false when that read actually ends, so the endpoint becomes pollable again
    // without anybody resetting anything.
    #[test]
    fn the_flag_clears_itself_when_the_abandoned_work_finally_ends() {
        let flag = Arc::new(AtomicBool::new(false));
        let outcome = bounded(Duration::from_millis(20), &flag, || {
            std::thread::sleep(Duration::from_millis(150));
        });
        assert!(matches!(outcome, Err((WaitFault::Ceiling, _))));
        assert!(settles_false(&flag), "flag never cleared after the work ended");
    }

    // A panicking worker must not wedge the endpoint for the process's lifetime
    // with nothing actually blocked on it -- that is what ClearOnDrop is for.
    #[test]
    fn a_worker_that_panics_reports_a_fault_and_frees_the_endpoint() {
        let flag = Arc::new(AtomicBool::new(false));
        // The panic is deliberate; keep its backtrace out of the test output.
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let outcome = bounded(Duration::from_secs(5), &flag, || -> u8 {
            panic!("the worker died");
        });
        std::panic::set_hook(hook);

        assert!(matches!(outcome, Err((WaitFault::Vanished, _))));
        assert!(settles_false(&flag), "a panic left the endpoint flagged");
    }


    /// Wait up to two seconds for a flag the worker clears on its own.
    ///
    /// Not a sleep of a fixed length: the worker clears the flag from another
    /// thread, so the only honest assertion is "it becomes false", and a poll
    /// with a deadline says that without making the test slow on a fast machine
    /// or flaky on a loaded one.
    fn settles_false(flag: &Arc<AtomicBool>) -> bool {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if !flag.load(Ordering::SeqCst) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }
}
