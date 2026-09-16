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

use std::io;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rust_cast::CastDevice;
use rust_cast::channels::media::Media;
use rust_cast::channels::receiver::{CastDeviceApp, Volume};

// Re-exported because they appear in this module's public signatures. A
// `StreamType` argument on [`Session::load`] that a caller outside this crate
// cannot name is a method nobody outside this crate can call — which is how the
// first version of it shipped, and how the bench probe found out.
pub use rust_cast::channels::media::{PlayerState, StreamType};

use crate::discovery::CastEndpoint;
use crate::status::{DeviceStatus, NowPlaying, from_receiver};

/// The platform receiver every Cast device answers on.
const RECEIVER_ID: &str = "receiver-0";

/// An app that advertises this namespace has a media session worth asking about.
const MEDIA_NAMESPACE: &str = "urn:x-cast:com.google.cast.media";

/// Backdrop — the ambient photo screensaver. It is an app, so the receiver
/// reports it as one, but nothing is playing and it must not read as casting.
const BACKDROP_APP_ID: &str = "E8C28D3C";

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

/// A ceiling for the restore session at the end of a [`chime`], and NOT the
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
/// level, reported as [`RestoreOutcome::Stalled`], instead of parking a command
/// thread for the length of a Linux connect timeout while saying nothing.
/// PLAN-897.02.
pub const DEFAULT_RESTORE_CEILING: Duration = Duration::from_secs(15);

/// How loud a chime rings when the caller does not say.
///
/// Not the level the device was found at: a bench speaker left at full scale
/// overnight would ring the hour at full scale, and a chime that startles the
/// room is a chime somebody unplugs. The level found is restored afterwards —
/// see [`chime`], which is a free function and not a `Session` method — so this
/// is borrowed, not imposed.
pub const DEFAULT_CHIME_LEVEL: f32 = 0.35;

/// Longest a chime is allowed to hold a device before its volume is put back.
///
/// A CEILING AND, TODAY, ALSO THE DURATION. This said "a ceiling, not a
/// duration: `Session::chime` returns as soon as the player goes idle", and
/// [`chime`] has never done that — it sleeps the whole wait with no socket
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
    /// [`BoundedStatus`], and note that the read behind it is still running.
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

/// An open Cast V2 session against one device.
///
/// `'static` rather than borrowed: every id handed to the library is an owned
/// `String` or a `&'static str` const, so the session never borrows from the
/// endpoint that produced it and can outlive it.
pub struct Session {
    device: CastDevice<'static>,
    label: String,
    host: String,
    port: u16,
}

impl Session {
    /// Open a session, or fail fast if the device is not answering.
    ///
    /// The pre-probe is not redundant with the library's own connect: a bare
    /// `TcpStream::connect` has no timeout, so a device that is powered down
    /// but still in the mDNS cache would hang the caller for the OS default —
    /// on Linux, over two minutes.
    pub fn open(endpoint: &CastEndpoint, connect_timeout: Duration) -> Result<Session, CastError> {
        probe(&endpoint.host, endpoint.port, connect_timeout).map_err(|source| {
            CastError::Unreachable {
                host: endpoint.host.clone(),
                port: endpoint.port,
                source,
            }
        })?;

        // Cast devices present a self-signed certificate chained to Google's
        // own Cast CA, which is in no system trust store. Verifying the host
        // therefore fails on every genuine device; the library's
        // `connect_without_host_verification` is the intended entry point, and
        // this is the standard way every Cast client on the network behaves.
        let device = CastDevice::connect_without_host_verification(
            endpoint.host.clone(),
            endpoint.port,
        )?;
        device.connection.connect(RECEIVER_ID.to_string())?;

        Ok(Session {
            device,
            label: endpoint.label().to_string(),
            host: endpoint.host.clone(),
            port: endpoint.port,
        })
    }

    /// Read receiver status, and media status when there is media to read.
    pub fn status(&self) -> Result<DeviceStatus, CastError> {
        let receiver = self.device.receiver.get_status()?;
        let (app_id, app_display_name, app_status_text, session_id, transport_id) =
            from_receiver(&receiver);

        let now_playing = self.now_playing(&receiver)?;

        Ok(DeviceStatus {
            friendly_name: self.label.clone(),
            host: self.host.clone(),
            port: self.port,
            volume_level: receiver.volume.level,
            muted: receiver.volume.muted,
            standby: receiver.is_stand_by,
            active_input: receiver.is_active_input,
            app_id,
            app_display_name,
            app_status_text,
            session_id,
            transport_id,
            now_playing,
            polled_at_unix: unix_now(),
        })
    }

    /// Media status for the foreground app, if it has any.
    ///
    /// Returns `Ok(None)` — not an error — for a device sitting on Backdrop or
    /// on an app with no media channel. "Nothing is playing" is an answer.
    fn now_playing(
        &self,
        receiver: &rust_cast::channels::receiver::Status,
    ) -> Result<Option<NowPlaying>, CastError> {
        let Some(app) = receiver.applications.first() else {
            return Ok(None);
        };
        if app.app_id == BACKDROP_APP_ID
            || !app.namespaces.iter().any(|ns| ns == MEDIA_NAMESPACE)
        {
            return Ok(None);
        }

        // The media channel lives behind the app's transport, not the platform
        // receiver, so it needs its own virtual connection first.
        self.device
            .connection
            .connect(app.transport_id.to_string())?;
        let media = self
            .device
            .media
            .get_status(app.transport_id.to_string(), None)?;

        Ok(media.entries.first().map(NowPlaying::from_entry))
    }

    /// Set the volume. `level` is 0.0 – 1.0 and is clamped, because the device
    /// treats an out-of-range value as a protocol error rather than saturating.
    ///
    /// Returns the level the device actually adopted — devices with a volume
    /// step quantise, so asking for 0.33 and reading back 0.35 is correct
    /// behaviour, not a bug to paper over.
    pub fn set_volume(&self, level: f32) -> Result<Volume, CastError> {
        Ok(self.device.receiver.set_volume(level.clamp(0.0, 1.0))?)
    }

    /// Mute or unmute. Independent of level: unmuting restores the level that
    /// was already set, it does not change it.
    ///
    /// `set_volume` is the whole volume surface upstream — it takes anything
    /// convertible into a `Volume`, and the library's `From<bool>` builds the
    /// mute-only form (`level: None`). Passing a bool therefore changes the
    /// mute state and leaves the level untouched; passing an f32 does the
    /// reverse. That is why both methods here call the same function.
    pub fn set_muted(&self, muted: bool) -> Result<Volume, CastError> {
        Ok(self.device.receiver.set_volume(muted)?)
    }

    /// Resume playback of whatever is loaded.
    pub fn play(&self) -> Result<PlayerState, CastError> {
        self.transport(Transport::Play)
    }

    /// Pause playback.
    pub fn pause(&self) -> Result<PlayerState, CastError> {
        self.transport(Transport::Pause)
    }

    /// Stop playback. Stops the media session, not the app: the receiver stays
    /// loaded, so the device does not drop back to Backdrop and lose the
    /// session a user may want to resume.
    pub fn stop(&self) -> Result<PlayerState, CastError> {
        self.transport(Transport::Stop)
    }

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

    /// Every transport command needs the same two ids, and the only way to
    /// learn them is to ask — so resolve them once, here, rather than making
    /// each caller carry a stale transport id around.
    fn transport(&self, action: Transport) -> Result<PlayerState, CastError> {
        let receiver = self.device.receiver.get_status()?;
        let app = receiver
            .applications
            .first()
            .filter(|a| a.namespaces.iter().any(|ns| ns == MEDIA_NAMESPACE))
            .ok_or(CastError::NoMediaSession)?;

        self.device
            .connection
            .connect(app.transport_id.to_string())?;
        let media = self
            .device
            .media
            .get_status(app.transport_id.to_string(), None)?;
        let entry = media.entries.first().ok_or(CastError::NoMediaSession)?;
        let session = entry.media_session_id;
        let destination = app.transport_id.to_string();

        let result = match action {
            Transport::Play => self.device.media.play(destination, session)?,
            Transport::Pause => self.device.media.pause(destination, session)?,
            Transport::Stop => self.device.media.stop(destination, session)?,
        };
        Ok(result.player_state)
    }
}

impl Drop for Session {
    /// Say goodbye rather than dropping the socket on the floor. A Cast device
    /// holds a slot for a sender that vanished, and a device that has been
    /// polled all day by a process that never disconnects accumulates them.
    fn drop(&mut self) {
        let _ = self.device.connection.disconnect(RECEIVER_ID.to_string());
    }
}

enum Transport {
    Play,
    Pause,
    Stop,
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

/// Is anything listening on the Cast port, within `timeout`?
pub fn probe(host: &str, port: u16, timeout: Duration) -> io::Result<()> {
    let mut last = io::Error::new(io::ErrorKind::NotFound, "no address resolved");
    for addr in (host, port).to_socket_addrs()? {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(stream) => {
                // Nothing is sent on this socket; it exists only to prove the
                // port answers before the library opens one with no timeout.
                let _ = stream.shutdown(std::net::Shutdown::Both);
                return Ok(());
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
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

/// Open a session, read status, close. The whole poll in one call.
pub fn read_status(
    endpoint: &CastEndpoint,
    connect_timeout: Duration,
) -> Result<DeviceStatus, CastError> {
    Session::open(endpoint, connect_timeout)?.status()
}

/// Why a bounded wait produced no answer.
///
/// Private: the three cases exist so the tests can name them, and every one of
/// them reaches a caller as a [`CastError::Stalled`].
#[derive(Clone, Copy, Debug, PartialEq)]
enum WaitFault {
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
fn bounded<T, F>(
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
/// Only [`Session::status`]. The restore at the end of a [`chime`] has its own
/// bound now — [`DEFAULT_RESTORE_CEILING`], applied by `bounded_restore`, for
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

    // --- the ceiling, asserted without hardware -------------------------
    //
    // The thing under test is the WAIT, not the socket. A closure that sleeps is
    // a device that answers nothing, and it is the only shape of this fault a
    // test can create on a machine with no wedged speaker on it. Sub-second
    // durations throughout: a ceiling test that takes ten seconds is a ceiling
    // test somebody deletes.

    /// Long enough that no scheduler hiccup makes it look like the ceiling.
    const NEVER: Duration = Duration::from_secs(30);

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
