// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! One status poll: the unbounded one-shot and the bounded poller.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use super::bounded::bounded;
use super::{CastError, Session};
use crate::discovery::CastEndpoint;
use crate::status::DeviceStatus;

/// Open a session, read status, close. The whole poll in one call.
pub fn read_status(
    endpoint: &CastEndpoint,
    connect_timeout: Duration,
) -> Result<DeviceStatus, CastError> {
    Session::open(endpoint, connect_timeout)?.status()
}

/// A status poll on one device that cannot outlast a declared ceiling.
///
/// # What it is for
///
/// [`read_status`] is the honest one-shot and it has no bound: it opens a
/// session and asks, and a device that answers nothing holds the calling thread
/// until the OS gives up. That is fine for `cast-menu`, where a person is
/// watching and can press ctrl-C. It is not fine for a poll loop, and the
/// measured trigger is one this crate can cause itself — hand a device a `LOAD`
/// for a URL it cannot open and it may sit inside that fetch's TCP timeout
/// answering nothing, so the poll that follows the chime is the one that wedges.
///
/// # Why it is a struct and not a function argument
///
/// The `outstanding` flag has to survive between calls. A bare
/// `read_status_bounded(endpoint, ceiling)` would spawn a fresh abandoned thread
/// on every tick of a poll loop for as long as the device stayed wedged; this
/// holds the flag beside the endpoint, so the second call through the same
/// poller costs nothing and still reports the fault.
///
/// # What it does not bound
///
/// Only [`Session::status`]. The restore at the end of a [`chime`](fn@crate::session::chime) has its own
/// bound now — [`DEFAULT_RESTORE_CEILING`](crate::session::DEFAULT_RESTORE_CEILING), applied by `bounded_restore`, for
/// the reason PLAN-897.02 gives: an abandoned restore leaves a speaker at the
/// chime's level, which is the loudest way any of these verbs can fail.
///
/// `load` and the transport verbs are unbounded still — they are one-shot,
/// caller-initiated, and each already runs on its own thread in the agent, so
/// a wedged one stalls a command rather than the agent. That is a containment
/// and not a bound, and it was a deliberate stopping point rather than an
/// oversight: bounding them means a `BoundedDevice` holding one outstanding
/// flag for the whole endpoint, and nothing has yet needed it.
pub struct BoundedStatus {
    endpoint: CastEndpoint,
    connect_timeout: Duration,
    ceiling: Duration,
    outstanding: Arc<AtomicBool>,
}

impl BoundedStatus {
    /// One poller per device. Hold it for the life of the poll loop — a fresh
    /// one every tick would forget that the last read was abandoned.
    pub fn new(endpoint: CastEndpoint, connect_timeout: Duration, ceiling: Duration) -> Self {
        BoundedStatus {
            endpoint,
            connect_timeout,
            ceiling,
            outstanding: Arc::new(AtomicBool::new(false)),
        }
    }

    /// The ceiling this poller was built with.
    pub fn ceiling(&self) -> Duration {
        self.ceiling
    }

    /// Is a read this poller abandoned still blocked on the device?
    ///
    /// True is not a guess: the flag is cleared by the worker itself, so it goes
    /// false the moment the abandoned read actually ends.
    pub fn stalled(&self) -> bool {
        self.outstanding.load(Ordering::SeqCst)
    }

    /// The device the poller was built for.
    pub fn endpoint(&self) -> &CastEndpoint {
        &self.endpoint
    }

    /// Open, ask, close — within the ceiling, or report that it was abandoned.
    ///
    /// The whole session is built inside the worker rather than passed to it:
    /// `rust_cast` without its `thread_safe` feature holds a `CastDevice` in
    /// `Rc`, so a [`Session`] is not `Send` and cannot cross a thread boundary.
    /// Only the [`DeviceStatus`] comes back, and it is plain data.
    ///
    /// A worker that panicked is reported as [`CastError::Stalled`] too. From
    /// the caller's side the fact is the same — no status, and not from this
    /// call — and the panic itself is already on stderr where it belongs.
    pub fn read_status(&self) -> Result<DeviceStatus, CastError> {
        let endpoint = self.endpoint.clone();
        let connect_timeout = self.connect_timeout;
        let outcome = bounded(self.ceiling, &self.outstanding, move || {
            Session::open(&endpoint, connect_timeout).and_then(|s| s.status())
        });
        match outcome {
            Ok(result) => result,
            Err((_fault, waited)) => Err(CastError::Stalled {
                host: self.endpoint.host.clone(),
                port: self.endpoint.port,
                waited,
            }),
        }
    }
}
