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

// Re-exported because they appear in this module's public signatures. A
// `StreamType` argument on [`Session::load`] that a caller outside this crate
// cannot name is a method nobody outside this crate can call — which is how the
// first version of it shipped, and how the bench probe found out.
pub use rust_cast::channels::media::{PlayerState, StreamType};

mod bounded;
mod chime;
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
pub use chime::{chime, Chime, ChimeVerdict, RestoreOutcome};
