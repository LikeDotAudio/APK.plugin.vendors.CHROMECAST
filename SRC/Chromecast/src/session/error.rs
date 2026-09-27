// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! What can go wrong talking to a Cast device, and how it reads.

use std::io;
use std::time::Duration;

/// What can go wrong talking to a Cast device.
#[derive(Debug)]
pub enum CastError {
    /// The control port did not answer inside the connect timeout. Normal:
    /// devices sleep, and mDNS records outlive the box that published them.
    Unreachable {
        host: String,
        port: u16,
        source: io::Error,
    },
    /// The port answered, the handshake completed, and then the device said
    /// nothing inside the declared ceiling.
    ///
    /// **Not [`CastError::Unreachable`]**, and the difference is the whole point
    /// of the variant: a speaker that is off refuses the connection in
    /// milliseconds, a speaker wedged in a fetch it cannot complete accepts
    /// everything and answers nothing. Reported rather than waited out — see
    /// [`BoundedStatus`](crate::session::BoundedStatus), and note that the read behind it is still running.
    ///
    /// `waited` is how long THIS call waited. `Duration::ZERO` means an earlier
    /// call's abandoned read is still blocked on the device, so this one opened
    /// no socket at all and spent nothing finding that out.
    Stalled {
        host: String,
        port: u16,
        waited: Duration,
    },
    /// Anything the library reports once the socket is up.
    Protocol(rust_cast::errors::Error),
    /// Asked to control playback on a device with nothing loaded.
    NoMediaSession,
}

impl std::fmt::Display for CastError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CastError::Unreachable { host, port, source } => {
                write!(f, "{host}:{port} unreachable: {source}")
            }
            CastError::Stalled {
                host,
                port,
                waited,
            } if waited.is_zero() => write!(
                f,
                "{host}:{port} stalled: an earlier read is still blocked on it"
            ),
            CastError::Stalled {
                host,
                port,
                waited,
            } => write!(
                f,
                "{host}:{port} stalled: handshake taken, nothing answered in {:.1}s",
                waited.as_secs_f32()
            ),
            CastError::Protocol(e) => write!(f, "cast protocol: {e}"),
            CastError::NoMediaSession => write!(f, "no media session on this device"),
        }
    }
}

impl std::error::Error for CastError {}

impl From<rust_cast::errors::Error> for CastError {
    fn from(e: rust_cast::errors::Error) -> Self {
        CastError::Protocol(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Stalled is not Unreachable, and the message has to say which -- a poll that
    // reads "unreachable" on a device answering its port sends the next person to
    // the wrong half of the network.
    #[test]
    fn a_stall_says_it_is_a_stall_and_names_how_long_it_waited() {
        let stalled = CastError::Stalled {
            host: "44.44.44.155".to_string(),
            port: 8009,
            waited: Duration::from_secs(10),
        };
        let text = stalled.to_string();
        assert!(text.contains("stalled"), "{text}");
        assert!(text.contains("10.0s"), "{text}");
        assert!(!text.contains("unreachable"), "{text}");

        // Zero waited is the second call, and it must not read as "gave up in 0s".
        let already = CastError::Stalled {
            host: "44.44.44.155".to_string(),
            port: 8009,
            waited: Duration::ZERO,
        };
        assert!(already.to_string().contains("still blocked"), "{already}");
    }
}
