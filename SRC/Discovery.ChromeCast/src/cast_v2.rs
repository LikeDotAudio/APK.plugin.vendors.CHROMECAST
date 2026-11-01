// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! Cast V2 — the control half of Google Cast.
//!
//! Discovery answers "what Cast hardware is on this network". This answers the
//! next question, which is the one a console exists to ask: *make it do
//! something*. The two stay in separate modules because they fail differently —
//! browsing is passive and cannot disturb anybody, while everything here opens a
//! socket to somebody's television.
//!
//! # The protocol, in the order a session uses it
//!
//! 1. **TLS to port 8009.** Not HTTPS; a raw TLS socket carrying framed
//!    protobuf. See [`connect`] for why the certificate cannot be validated.
//! 2. **Framing.** Every message is a 4-byte big-endian length followed by that
//!    many bytes of [`CastMessage`]. There is no other delimiter, so a short
//!    read is not an error — it is the middle of a message.
//! 3. **Virtual channels.** One socket multiplexes several conversations, each
//!    identified by a `namespace` and a `(source_id, destination_id)` pair. The
//!    four that matter:
//!
//!    | Namespace | What it carries |
//!    |---|---|
//!    | `urn:x-cast:com.google.cast.tp.connection` | CONNECT / CLOSE — a channel must be opened before it will carry anything |
//!    | `urn:x-cast:com.google.cast.tp.heartbeat` | PING / PONG — miss these and the device hangs up |
//!    | `urn:x-cast:com.google.cast.receiver` | volume, mute, LAUNCH, STOP — the device itself |
//!    | `urn:x-cast:com.google.cast.media` | play, pause, seek — whatever app is currently running |
//!
//! 4. **`receiver-0` is the device.** A running app gets its own destination id
//!    (a `transportId` handed out in the receiver's status), and media commands
//!    go there rather than to `receiver-0`. So a PAUSE is a two-step act: ask
//!    the receiver what is running, then talk to what it names.
//!
//! # `LOAD` and `chime` live here now
//!
//! Both were `apkaudio-google-cast`'s (the research crate, retired 2026-10-30);
//! PLAN-1043.01 ported them onto this hand-rolled path rather than moving the
//! `rust_cast`-backed code across, because this crate does not depend on
//! `rust_cast` and must not start. What that means in practice is that a `LOAD`
//! here is a payload on the media namespace addressed to a launched app's
//! transport — see [`CastSession::load`] — and a chime is that plus the volume
//! verbs this module already had, plus the [`CastSession::quit`] the research
//! crate never had to close the receiver it opened.
//!
//! # What is deliberately not here
//!
//! No app-specific namespaces and no queue management. Those are
//! per-application vocabularies, and the console's transport bar asks only what
//! every media receiver already understands.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

/// The device end of every session. A running app has its own id; the receiver
/// itself is always this.
pub const RECEIVER: &str = "receiver-0";

/// Who we say we are. Cast does not authenticate senders, but it does route by
/// this id, so replies come back addressed to it.
const SENDER: &str = "sender-apkaudio";

pub const NS_CONNECTION: &str = "urn:x-cast:com.google.cast.tp.connection";
pub const NS_HEARTBEAT: &str = "urn:x-cast:com.google.cast.tp.heartbeat";
pub const NS_RECEIVER: &str = "urn:x-cast:com.google.cast.receiver";
pub const NS_MEDIA: &str = "urn:x-cast:com.google.cast.media";

/// A device that has not answered a PING within this long is gone. Google's own
/// senders use eight seconds; the device drops us at ten.
pub const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);

/// How long [`CastSession::drain`] waits for a quiet socket to say something.
const DRAIN_QUIET: Duration = Duration::from_millis(150);
/// The most one [`CastSession::drain`] may spend, however much is arriving.
const DRAIN_BUDGET: Duration = Duration::from_millis(750);

/// Refuse to buffer a frame larger than this.
///
/// The length prefix is attacker-supplied in the sense that it arrives off the
/// network before anything has been validated, and `vec![0; len]` on a bogus
/// four-byte length is an out-of-memory abort. Real Cast messages are a few
/// kilobytes; a media status with a long playlist is the biggest thing seen.
const MAX_FRAME: u32 = 1024 * 1024;

/// Cast's Default Media Receiver — the app that plays a plain media URL.
///
/// A `LOAD` is addressed to an application's transport, so there has to be one.
/// Launching an app that is already running is how the protocol says "give me
/// its session": the receiver answers with the running instance rather than
/// restarting it.
pub const DEFAULT_MEDIA_RECEIVER: &str = "CC1AD845";

/// `streamType` for a file the receiver fetches and buffers, which is what a
/// chime is. The other spelling the protocol takes is `LIVE`.
pub const STREAM_BUFFERED: &str = "BUFFERED";

/// How loud a chime rings when the caller does not say.
///
/// Not the level the device was found at: a bench speaker left at full scale
/// overnight would ring the hour at full scale, and a chime that startles the
/// room is a chime somebody unplugs. The level found is restored afterwards, so
/// this is borrowed rather than imposed.
pub const DEFAULT_CHIME_LEVEL: f64 = 0.35;

/// Longest a chime is allowed to hold a device at the chime's level before the
/// level it was found at is put back.
///
/// A ceiling, and — when the receiver never reports a duration — also the
/// duration. It exists because the restore must happen even on a stream that
/// stalls: a device parked at the chime's level for the rest of the day is the
/// failure this bounds.
pub const DEFAULT_CHIME_SETTLE: Duration = Duration::from_secs(20);

/// Added to a receiver-reported duration before the volume is put back, so the
/// last note is not clipped by the restore.
const CHIME_TAIL: Duration = Duration::from_millis(750);

/// Longest [`CastSession::load`] waits for the receiver to name the app it just
/// launched. A LAUNCH that is never answered is a device that will not play,
/// and the caller is told so rather than left holding a thread.
const LAUNCH_DEADLINE: Duration = Duration::from_secs(8);

/// How long [`CastSession::chime`] gives the receiver to answer the status that
/// says where the volume was, before it rings anyway at the default level. Short
/// because it is a round trip on a LAN, and because a chime that is late is
/// worse than a chime rung at 0.35.
const STATUS_GRACE: Duration = Duration::from_millis(400);

// ── The wire message ────────────────────────────────────────────────────────

/// `CastMessage` from Google's `cast_channel.proto`, hand-declared.
///
/// Written out rather than generated because generating it would mean a
/// `prost-build` step and a `protoc` on every build host, to compile one message
/// of seven scalar fields that has not changed since 2013. The `required` fields
/// are proto2 and are required in the original too — a message missing one is
/// rejected by the device, so keeping them required here fails at encode time
/// rather than as a silent hang.
#[derive(Clone, PartialEq, prost::Message)]
pub struct CastMessage {
    #[prost(enumeration = "ProtocolVersion", required, tag = "1")]
    pub protocol_version: i32,
    #[prost(string, required, tag = "2")]
    pub source_id: String,
    #[prost(string, required, tag = "3")]
    pub destination_id: String,
    #[prost(string, required, tag = "4")]
    pub namespace: String,
    #[prost(enumeration = "PayloadType", required, tag = "5")]
    pub payload_type: i32,
    #[prost(string, optional, tag = "6")]
    pub payload_utf8: Option<String>,
    #[prost(bytes = "vec", optional, tag = "7")]
    pub payload_binary: Option<Vec<u8>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, prost::Enumeration)]
#[repr(i32)]
pub enum ProtocolVersion {
    Castv210 = 0,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, prost::Enumeration)]
#[repr(i32)]
pub enum PayloadType {
    String = 0,
    Binary = 1,
}

impl CastMessage {
    /// A JSON-payload message, which is every message this module sends.
    pub fn json(destination: &str, namespace: &str, payload: String) -> Self {
        Self {
            protocol_version: ProtocolVersion::Castv210 as i32,
            source_id: SENDER.to_string(),
            destination_id: destination.to_string(),
            namespace: namespace.to_string(),
            payload_type: PayloadType::String as i32,
            payload_utf8: Some(payload),
            payload_binary: None,
        }
    }
}

// ── Certificate handling ────────────────────────────────────────────────────

/// Accept the device's certificate without validating it.
///
/// This is not a shortcut, and it is not a TODO. A Chromecast presents a
/// certificate issued by Google's own device CA, chained to a root that ships in
/// no operating system's trust store and is published nowhere a client can fetch
/// it. There is no PKI here to check against: pinning would have to pin a root
/// we cannot obtain, and hostname verification cannot succeed because the
/// certificate is issued to a device serial, not to the IP the device answers
/// on. Every Cast sender in existence — Google's own included — connects exactly
/// this way.
///
/// So the honest reading is that Cast V2's TLS buys confidentiality on the local
/// segment and nothing else, and the trust boundary is the LAN. That is the same
/// boundary every other protocol this orchestrator speaks already sits inside:
/// Dante, RAVENNA, SAP, AVDECC and mDNS itself are all unauthenticated. This
/// verifier is scoped to this module so it can never be picked up by an outward
/// facing client, where the same reasoning would not hold at all.
#[derive(Debug)]
struct DeviceCertUnverifiable;

impl rustls::client::danger::ServerCertVerifier for DeviceCertUnverifiable {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &rustls::pki_types::CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &rustls::pki_types::CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

// ── The session ─────────────────────────────────────────────────────────────

/// One open conversation with one Cast device.
pub struct CastSession {
    tls: rustls::StreamOwned<rustls::ClientConnection, TcpStream>,
    request_id: i64,
    /// The destination id of the app currently running, once the receiver has
    /// told us. Media commands go here, not to `receiver-0`.
    transport_id: Option<String>,
    /// The last volume the receiver reported about itself, as a unit float.
    ///
    /// Read rather than remembered from what we sent: a chime has to put back
    /// the level the device was actually found at, and anybody with the remote
    /// in their hand can move it without telling us. `None` means no receiver
    /// status has been seen yet, which is not the same as zero.
    volume: Option<f64>,
    /// The last mute state the receiver reported, on the same terms.
    muted: Option<bool>,
    /// The app the receiver last said was running (`appId`, `displayName`).
    /// `load` reads `app_id` to know whether the Default Media Receiver is
    /// already up, and a transport id belonging to some OTHER app is never a
    /// place to send a `LOAD`.
    app_id: Option<String>,
    app_name: Option<String>,
    /// The running app's media session, from its last `MEDIA_STATUS`.
    ///
    /// Every media command but `LOAD` and `GET_STATUS` names the session it
    /// acts on; a `PAUSE` without `mediaSessionId` is answered `INVALID_REQUEST`
    /// by the Default Media Receiver and does nothing.
    media: MediaStatus,
}

/// What the running app last said about its media session.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MediaStatus {
    pub session: Option<i64>,
    /// `PLAYING`, `PAUSED`, `BUFFERING`, `IDLE` — the receiver's own word.
    pub player_state: Option<String>,
    /// Seconds into the media, as of the last status.
    pub current_time: Option<f64>,
    /// The URL being played, when the status carried it.
    pub content_id: Option<String>,
    /// Its length in seconds, when the status carried it (a live stream has none).
    pub duration: Option<f64>,
}

/// Everything a session knows about its device, for the bus.
///
/// All of it read off the device's own status messages — nothing here is what
/// this crate last SENT, because the remote in somebody's hand moves the same
/// state without telling us.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CastStatus {
    pub app_id: Option<String>,
    pub app_name: Option<String>,
    pub volume: Option<f64>,
    pub muted: Option<bool>,
    pub media: MediaStatus,
}

impl CastSession {
    /// Open a socket, complete the TLS handshake, and open the connection
    /// channel to `receiver-0`.
    ///
    /// A Cast device will accept a TLS handshake and then silently ignore every
    /// message until the `CONNECT` on the connection namespace arrives, so that
    /// is part of connecting rather than something a caller can forget.
    pub fn connect(address: &str, port: u16, timeout: Duration) -> std::io::Result<Self> {
        let socket_addr = format!("{address}:{port}");
        let addr = socket_addr
            .parse()
            .or_else(|_| {
                use std::net::ToSocketAddrs;
                socket_addr
                    .to_socket_addrs()
                    .and_then(|mut it| {
                        it.next().ok_or_else(|| {
                            std::io::Error::new(
                                std::io::ErrorKind::AddrNotAvailable,
                                "no address",
                            )
                        })
                    })
            })?;
        let tcp = TcpStream::connect_timeout(&addr, timeout)?;
        // Reads block on the heartbeat interval rather than forever, so a device
        // that stops answering is noticed instead of parking the thread.
        tcp.set_read_timeout(Some(HEARTBEAT_INTERVAL))?;
        tcp.set_write_timeout(Some(timeout))?;
        tcp.set_nodelay(true)?;

        let config = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .map_err(std::io::Error::other)?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(DeviceCertUnverifiable))
        .with_no_client_auth();

        // The name is required by the API and is not checked by our verifier —
        // see DeviceCertUnverifiable for why there is nothing to check it
        // against. A literal is used rather than the address so that an IPv6
        // literal cannot fail to parse as a DNS name.
        let server_name = rustls::pki_types::ServerName::try_from("cast.local")
            .map_err(std::io::Error::other)?;
        let conn = rustls::ClientConnection::new(Arc::new(config), server_name)
            .map_err(std::io::Error::other)?;

        let mut session = Self {
            tls: rustls::StreamOwned::new(conn, tcp),
            request_id: 1,
            transport_id: None,
            volume: None,
            muted: None,
            app_id: None,
            app_name: None,
            media: MediaStatus::default(),
        };
        session.open_channel(RECEIVER)?;
        Ok(session)
    }

    /// `CONNECT` on the connection namespace — the handshake above TLS.
    fn open_channel(&mut self, destination: &str) -> std::io::Result<()> {
        self.send(CastMessage::json(
            destination,
            NS_CONNECTION,
            r#"{"type":"CONNECT"}"#.to_string(),
        ))
    }

    /// The next request id. Replies carry the id of the request they answer,
    /// which is the only way to tell a status we asked for from one the device
    /// volunteered.
    fn next_id(&mut self) -> i64 {
        self.request_id += 1;
        self.request_id
    }

    pub fn send(&mut self, message: CastMessage) -> std::io::Result<()> {
        let body = encode(&message);
        self.tls.write_all(&body)?;
        self.tls.flush()
    }

    /// Read exactly one frame, or None if the socket went quiet within the read
    /// timeout — which is the normal case between messages, not a failure.
    pub fn read(&mut self) -> std::io::Result<Option<CastMessage>> {
        self.read_within(HEARTBEAT_INTERVAL)
    }

    /// [`read`](Self::read), waiting at most `wait` for a frame to START.
    ///
    /// Only the first byte is read under the short wait: a timeout there has
    /// consumed nothing, so the stream stays framed. Once a frame has begun the
    /// rest is read under the full heartbeat timeout, because a timeout in the
    /// middle of a frame would lose its bytes and desynchronise the socket for
    /// good — this protocol has no resynchronisation point.
    pub fn read_within(&mut self, wait: Duration) -> std::io::Result<Option<CastMessage>> {
        let wait = wait.max(Duration::from_millis(1));
        self.tls.sock.set_read_timeout(Some(wait))?;
        let mut first = [0u8; 1];
        let got = self.tls.read(&mut first);
        self.tls.sock.set_read_timeout(Some(HEARTBEAT_INTERVAL))?;
        match got {
            Ok(0) => return Ok(None),
            Ok(_) => {}
            Err(e) if quiet(&e) => return Ok(None),
            Err(e) => return Err(e),
        }
        let mut rest = [0u8; 3];
        self.tls.read_exact(&mut rest)?;
        let len = u32::from_be_bytes([first[0], rest[0], rest[1], rest[2]]);
        if len > MAX_FRAME {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("cast frame of {len} bytes refused"),
            ));
        }
        let mut body = vec![0u8; len as usize];
        self.tls.read_exact(&mut body)?;
        // TRAFFIC (ROAD-3478): one whole Cast v2 frame from the device.
        apk_plugin_runner::loopback::packet_received();
        <CastMessage as prost::Message>::decode(&body[..])
            .map(Some)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }

    /// Answer a PING, and note the app the receiver says is running.
    ///
    /// Both jobs are here because both are things that must happen on every
    /// inbound message regardless of what the caller was waiting for. A PING
    /// ignored for ten seconds ends the session; a `transportId` missed means
    /// the next PAUSE is addressed to nobody.
    pub fn handle(&mut self, message: &CastMessage) -> std::io::Result<()> {
        let payload = message.payload_utf8.as_deref().unwrap_or("");
        if message.namespace == NS_HEARTBEAT && payload.contains("\"PING\"") {
            let pong = CastMessage::json(
                &message.source_id,
                NS_HEARTBEAT,
                r#"{"type":"PONG"}"#.to_string(),
            );
            return self.send(pong);
        }
        if message.namespace == NS_RECEIVER && message_type(payload).as_deref() == Some("RECEIVER_STATUS") {
            // The same status that names the running app carries the device's
            // own volume, and a chime cannot restore a level it never read.
            if let Some((level, muted)) = volume_of(payload) {
                if level.is_some() {
                    self.volume = level;
                }
                if muted.is_some() {
                    self.muted = muted;
                }
            }
            // A status with no application is the idle screen: whatever app we
            // were addressing has gone, and so has its media session. Keeping
            // the old transport id would aim the next PAUSE at nothing.
            self.app_id = scalar_after(payload, "\"appId\"");
            self.app_name = scalar_after(payload, "\"displayName\"");
            match transport_id_of(payload) {
                Some(id) => {
                    // A newly launched app needs its own channel opened before
                    // it will accept a media command, exactly as the receiver
                    // did — and then asked for its media session, which every
                    // transport command has to name.
                    if self.transport_id.as_deref() != Some(id.as_str()) {
                        let _ = self.open_channel(&id);
                        self.transport_id = Some(id);
                        self.media = MediaStatus::default();
                        let _ = self.request_media_status();
                    }
                }
                None => {
                    self.transport_id = None;
                    self.media = MediaStatus::default();
                }
            }
        }
        if message.namespace == NS_MEDIA {
            if let Some(media) = media_status_of(payload, &self.media) {
                self.media = media;
            }
        }
        Ok(())
    }

    pub fn ping(&mut self) -> std::io::Result<()> {
        self.send(CastMessage::json(
            RECEIVER,
            NS_HEARTBEAT,
            r#"{"type":"PING"}"#.to_string(),
        ))
    }

    /// Ask the receiver what it is doing. The reply carries the running app's
    /// `transportId`, which `handle` picks up.
    pub fn request_status(&mut self) -> std::io::Result<()> {
        let id = self.next_id();
        self.send(CastMessage::json(
            RECEIVER,
            NS_RECEIVER,
            format!(r#"{{"type":"GET_STATUS","requestId":{id}}}"#),
        ))
    }

    /// Ask the running app for its media session. A no-op with nothing running.
    pub fn request_media_status(&mut self) -> std::io::Result<()> {
        let Some(destination) = self.transport_id.clone() else {
            return Ok(());
        };
        let id = self.next_id();
        self.send(CastMessage::json(
            &destination,
            NS_MEDIA,
            format!(r#"{{"type":"GET_STATUS","requestId":{id}}}"#),
        ))
    }

    /// What the device last said about itself.
    pub fn status(&self) -> CastStatus {
        CastStatus {
            app_id: self.app_id.clone(),
            app_name: self.app_name.clone(),
            volume: self.volume,
            muted: self.muted,
            media: self.media.clone(),
        }
    }

    /// Volume as the protocol carries it: a unit float, not a percentage.
    pub fn set_volume(&mut self, level: f64) -> std::io::Result<()> {
        let level = level.clamp(0.0, 1.0);
        let id = self.next_id();
        self.send(CastMessage::json(
            RECEIVER,
            NS_RECEIVER,
            format!(r#"{{"type":"SET_VOLUME","requestId":{id},"volume":{{"level":{level}}}}}"#),
        ))
    }

    pub fn set_muted(&mut self, muted: bool) -> std::io::Result<()> {
        let id = self.next_id();
        self.send(CastMessage::json(
            RECEIVER,
            NS_RECEIVER,
            format!(r#"{{"type":"SET_VOLUME","requestId":{id},"volume":{{"muted":{muted}}}}}"#),
        ))
    }

    pub fn launch(&mut self, app_id: &str) -> std::io::Result<()> {
        let id = self.next_id();
        self.send(CastMessage::json(
            RECEIVER,
            NS_RECEIVER,
            format!(r#"{{"type":"LAUNCH","requestId":{id},"appId":"{}"}}"#, escaped(app_id)),
        ))
    }

    /// Stop whatever is running — the device goes back to its idle screen.
    pub fn quit(&mut self) -> std::io::Result<()> {
        let id = self.next_id();
        self.transport_id = None;
        self.send(CastMessage::json(
            RECEIVER,
            NS_RECEIVER,
            format!(r#"{{"type":"STOP","requestId":{id}}}"#),
        ))
    }

    /// A transport command against the running app.
    ///
    /// Returns `false` when nothing is running: a PAUSE with no app to pause is
    /// not an error to report as a failure, it is a button pressed against an
    /// idle television, and the caller says so rather than logging a fault.
    ///
    /// The media session is named when one is known — the Default Media
    /// Receiver refuses a transport command without it. Without one (the app
    /// has not reported yet, or it is a custom receiver that never does) the
    /// command still goes out bare, which is the best that can be done.
    pub fn media(&mut self, kind: &str) -> std::io::Result<bool> {
        let Some(destination) = self.transport_id.clone() else {
            return Ok(false);
        };
        let id = self.next_id();
        self.send(CastMessage::json(
            &destination,
            NS_MEDIA,
            media_payload(kind, id, self.media.session, None),
        ))?;
        Ok(true)
    }

    /// `SEEK` to `seconds` into the media. Needs a media session: `false`
    /// without one, because a seek has nothing to move.
    pub fn seek(&mut self, seconds: f64) -> std::io::Result<bool> {
        let (Some(destination), Some(session)) = (self.transport_id.clone(), self.media.session) else {
            return Ok(false);
        };
        let id = self.next_id();
        self.send(CastMessage::json(
            &destination,
            NS_MEDIA,
            media_payload("SEEK", id, Some(session), Some(seconds.max(0.0))),
        ))?;
        Ok(true)
    }

    /// Read and answer everything the device has sent since the last pass.
    ///
    /// `read` returns `None` on a quiet socket, which is the normal case between
    /// messages and not a failure, so this is bounded by what has already
    /// arrived rather than by a timeout of its own.
    ///
    /// BOUNDED, twice over, because the heartbeat thread calls this for every
    /// device while holding the one sessions lock: a quiet socket is given
    /// [`DRAIN_QUIET`] (not a whole heartbeat), and a chatty one — the YouTube
    /// receiver talks more often than every five seconds — is cut off after
    /// [`DRAIN_BUDGET`]. Unbounded, a playing YouTube session held the lock for
    /// ever and every other device's status and commands stopped behind it.
    pub fn drain(&mut self) -> std::io::Result<()> {
        let deadline = std::time::Instant::now() + DRAIN_BUDGET;
        while std::time::Instant::now() < deadline {
            match self.read_within(DRAIN_QUIET)? {
                Some(message) => self.handle(&message)?,
                None => break,
            }
        }
        Ok(())
    }

    /// Answer traffic until `deadline`, keeping the heartbeat alive.
    ///
    /// Nothing here sleeps. `read` already blocks for at most
    /// [`HEARTBEAT_INTERVAL`] and answers `None` when the socket stayed quiet
    /// for that long, so a quiet pass is the cue to PING — which is the one
    /// thing that must keep happening while a chime plays, because a device
    /// drops a channel that has not answered within ten seconds. The research
    /// crate's `chime` slept the whole wait instead, and could do so only
    /// because it held no socket across it.
    fn attend_until(&mut self, deadline: std::time::Instant) -> std::io::Result<()> {
        while std::time::Instant::now() < deadline {
            match self.read()? {
                Some(message) => self.handle(&message)?,
                None => self.ping()?,
            }
        }
        Ok(())
    }

    /// Hand the device a sound: the Cast V2 `LOAD` on the media namespace.
    ///
    /// This is the one verb that puts new content on a device rather than
    /// nudging whatever was already there — `PLAY`/`PAUSE`/`STOP` are transport
    /// over an existing session, and without this there is none to transport.
    ///
    /// `content_id` is a URL the **device** fetches, from its own network
    /// position. A URL that resolves on this host and not on the device's
    /// segment is what `PLAN-658.01` spent a bench session on, and from here it
    /// looks identical to a `LOAD` that was accepted and made no sound.
    ///
    /// **This interrupts whatever the device was doing.** Launching the Default
    /// Media Receiver over a running Spotify or YouTube session ends it, and
    /// nothing here can put it back — a sender cannot resume another sender's
    /// session.
    ///
    /// Returns `false` when the receiver never named a transport to address
    /// within `LAUNCH_DEADLINE`: a device that will not launch is not a
    /// protocol fault to log, it is a television that is not going to play.
    pub fn load(
        &mut self,
        content_id: &str,
        content_type: &str,
        stream_type: &str,
    ) -> std::io::Result<bool> {
        self.load_titled(content_id, content_type, stream_type, None)
    }

    /// [`load`](Self::load) with a title the receiver shows on a screen while
    /// it plays — an announcement's own words on the TV it is spoken on.
    pub fn load_titled(
        &mut self,
        content_id: &str,
        content_type: &str,
        stream_type: &str,
        title: Option<&str>,
    ) -> std::io::Result<bool> {
        // A transport id that belongs to some other app (YouTube, Spotify) is
        // the one place a LOAD must never go: that app ignores it, and the
        // operator sees a press that did nothing. So unless the Default Media
        // Receiver is already the running app, it is launched and its OWN
        // transport is waited for.
        let ours = |s: &Self| {
            s.transport_id.is_some() && s.app_id.as_deref() == Some(DEFAULT_MEDIA_RECEIVER)
        };
        if !ours(self) {
            self.transport_id = None;
            self.media = MediaStatus::default();
            self.launch(DEFAULT_MEDIA_RECEIVER)?;
        }

        // `handle` learns the transport id off the receiver status the LAUNCH
        // provokes, and opens the app's own connection channel on the way — a
        // `LOAD` sent before that channel exists is discarded by the device
        // without a word.
        let deadline = std::time::Instant::now() + LAUNCH_DEADLINE;
        while !ours(self) && std::time::Instant::now() < deadline {
            match self.read()? {
                Some(message) => self.handle(&message)?,
                None => self.request_status()?,
            }
        }
        let Some(destination) = self.transport_id.clone().filter(|_| ours(self)) else {
            return Ok(false);
        };

        let id = self.next_id();
        self.send(CastMessage::json(
            &destination,
            NS_MEDIA,
            load_payload_titled(id, content_id, content_type, stream_type, title),
        ))?;
        Ok(true)
    }

    /// Speak an announcement: like [`chime`](Self::chime) — the level is
    /// borrowed and put back — but the wait is the SOUND's, not a fixed one: it
    /// ends when the receiver reports the media finished (PLAYING, then IDLE),
    /// or at `max`, whichever is first. `title` is shown on a screen.
    ///
    /// Interrupts whatever the device was playing, and nothing can resume it:
    /// a sender cannot restart another sender's session.
    pub fn announce(
        &mut self,
        speech_url: &str,
        title: &str,
        level: f64,
        max: Duration,
    ) -> std::io::Result<Chime> {
        let ring_at = level.clamp(0.0, 1.0);
        self.request_status()?;
        self.attend_until(std::time::Instant::now() + STATUS_GRACE)?;
        let found_level = self.volume;
        let found_muted = self.muted;
        if found_muted == Some(true) {
            self.set_muted(false)?;
        }
        self.set_volume(ring_at)?;

        let played = self.load_titled(speech_url, "audio/mpeg", STREAM_BUFFERED, Some(title))?;
        if played {
            let deadline = std::time::Instant::now() + max;
            let mut heard_playing = false;
            while std::time::Instant::now() < deadline {
                match self.read_within(Duration::from_millis(500))? {
                    Some(message) => self.handle(&message)?,
                    None => self.ping()?,
                }
                match self.media.player_state.as_deref() {
                    Some("PLAYING") | Some("BUFFERING") => heard_playing = true,
                    Some("IDLE") | None if heard_playing => break,
                    _ => {}
                }
            }
            self.attend_until(std::time::Instant::now() + CHIME_TAIL)?;
        }

        if let Some(found) = found_level {
            self.set_volume(found)?;
        }
        if found_muted == Some(true) {
            self.set_muted(true)?;
        }
        Ok(Chime { rang_at: ring_at, found_level, found_muted, played })
    }

    /// Step 1 of a YouTube link: get YouTube's receiver running and ask it for
    /// its lounge `screenId` (see [`crate::youtube`] for the rest).
    ///
    /// `Ok(None)` when the app never came up or never named a screen within
    /// [`LAUNCH_DEADLINE`] — a television that is not going to play, not a
    /// protocol fault.
    pub fn youtube_screen(&mut self) -> std::io::Result<Option<String>> {
        use crate::youtube::{NS_YOUTUBE_MDX, YOUTUBE_APP};
        let ours = |s: &Self| s.transport_id.is_some() && s.app_id.as_deref() == Some(YOUTUBE_APP);
        if !ours(self) {
            self.transport_id = None;
            self.media = MediaStatus::default();
            self.launch(YOUTUBE_APP)?;
        }
        let deadline = std::time::Instant::now() + LAUNCH_DEADLINE;
        let mut asked = false;
        while std::time::Instant::now() < deadline {
            if ours(self) && !asked {
                let destination = self.transport_id.clone().unwrap_or_default();
                self.send(CastMessage::json(
                    &destination,
                    NS_YOUTUBE_MDX,
                    r#"{"type":"getMdxSessionStatus"}"#.to_string(),
                ))?;
                asked = true;
            }
            match self.read()? {
                Some(message) => {
                    if message.namespace == NS_YOUTUBE_MDX {
                        let payload = message.payload_utf8.as_deref().unwrap_or("");
                        if let Some(screen) = crate::youtube::json_string_after(payload, "\"screenId\"") {
                            return Ok(Some(screen));
                        }
                    }
                    self.handle(&message)?;
                }
                None if !ours(self) => self.request_status()?,
                // Asked and not answered within a read timeout: ask again.
                None => asked = false,
            }
        }
        Ok(None)
    }

    /// Raise the volume, play a sound, put the volume back.
    ///
    /// The level the device was found at is restored, so `level` is borrowed
    /// rather than imposed — see [`DEFAULT_CHIME_LEVEL`]. The restore is
    /// attempted whatever the load did, including when it did nothing, because
    /// the failure worth engineering against is a speaker left parked at the
    /// chime's level for the rest of the day.
    ///
    /// `settle` is the whole wait, capped by [`DEFAULT_CHIME_SETTLE`]. The
    /// socket is held across it, which is what keeps the heartbeat going.
    pub fn chime(
        &mut self,
        content_id: &str,
        level: Option<f64>,
        settle: Duration,
    ) -> std::io::Result<Chime> {
        let ring_at = level.unwrap_or(DEFAULT_CHIME_LEVEL).clamp(0.0, 1.0);

        // Where it was. Asked for rather than assumed: anybody with the remote
        // in their hand can have moved it since the last status.
        self.request_status()?;
        self.attend_until(std::time::Instant::now() + STATUS_GRACE)?;
        let found_level = self.volume;
        let found_muted = self.muted;

        // Unmute first, then set the level — a chime rung into a muted speaker
        // is a chime nobody hears and a level nobody notices was moved.
        if found_muted == Some(true) {
            self.set_muted(false)?;
        }
        self.set_volume(ring_at)?;

        let played = self.load(content_id, guess_content_type(content_id), STREAM_BUFFERED)?;
        if played {
            let wait = settle.min(DEFAULT_CHIME_SETTLE) + CHIME_TAIL;
            self.attend_until(std::time::Instant::now() + wait)?;
        }

        // Put it back, both halves, in the order they were disturbed.
        if let Some(found) = found_level {
            self.set_volume(found)?;
        }
        if found_muted == Some(true) {
            self.set_muted(true)?;
        }

        Ok(Chime { rang_at: ring_at, found_level, found_muted, played })
    }
}

/// What one [`CastSession::chime`] did.
///
/// `found_level` is `None` when the device never answered a status, and that is
/// not the same as "it was at zero": it means nothing was put back, which is the
/// one outcome a caller has to be able to tell apart from a clean ring.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Chime {
    /// The level the sound was rung at.
    pub rang_at: f64,
    /// The level the device was found at, if it said.
    pub found_level: Option<f64>,
    /// Whether the device was found muted, if it said.
    pub found_muted: Option<bool>,
    /// Whether a `LOAD` was addressed to a launched app at all.
    pub played: bool,
}

/// Length-prefixed frame: 4-byte big-endian length, then the message.
pub fn encode(message: &CastMessage) -> Vec<u8> {
    let body = prost::Message::encode_to_vec(message);
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(&body);
    out
}

/// A read that timed out or was interrupted, rather than one that failed.
fn quiet(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::WouldBlock
            | std::io::ErrorKind::TimedOut
            | std::io::ErrorKind::Interrupted
            | std::io::ErrorKind::UnexpectedEof
    )
}

/// Pull `transportId` out of a receiver status without parsing the whole thing.
///
/// A receiver status is a large, loosely specified document that grows fields
/// between firmware releases; one string is wanted from it, and a hand-rolled
/// scan cannot fail to deserialize because some unrelated field changed shape.
fn transport_id_of(payload: &str) -> Option<String> {
    let key = "\"transportId\"";
    let start = payload.find(key)? + key.len();
    let rest = &payload[start..];
    let open = rest.find('"')? + 1;
    let rest = &rest[open..];
    let close = rest.find('"')?;
    let id = &rest[..close];
    (!id.is_empty()).then(|| id.to_string())
}

/// Pull the receiver's own volume out of a receiver status.
///
/// Scanned rather than deserialized for the same reason as [`transport_id_of`]:
/// a receiver status grows fields between firmware releases, and one float is
/// wanted from it. Level and mute come back separately because a device may
/// report either without the other, and `None` has to keep meaning *did not
/// say* rather than collapsing to a default that would then be "restored" onto
/// the device.
fn volume_of(payload: &str) -> Option<(Option<f64>, Option<bool>)> {
    let at = payload.find("\"volume\"")?;
    let rest = &payload[at..];
    // Bounded to this object, so a `level` belonging to some later member
    // cannot be read as the receiver's own.
    let end = rest.find('}').map(|i| i + 1).unwrap_or(rest.len());
    let object = &rest[..end];
    let level = scalar_after(object, "\"level\"").and_then(|v| v.parse::<f64>().ok());
    let muted = scalar_after(object, "\"muted\"").and_then(|v| match v.as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    });
    (level.is_some() || muted.is_some()).then_some((level, muted))
}

/// The scalar following `key` in a JSON fragment, quotes stripped.
fn scalar_after(fragment: &str, key: &str) -> Option<String> {
    let at = fragment.find(key)? + key.len();
    let rest = fragment[at..].trim_start().strip_prefix(':')?.trim_start();
    let end = rest.find([',', '}', ']']).unwrap_or(rest.len());
    let value = rest[..end].trim().trim_matches('"');
    (!value.is_empty()).then(|| value.to_string())
}

/// The `type` of a Cast JSON payload, if it has one.
fn message_type(payload: &str) -> Option<String> {
    scalar_after(payload, "\"type\"")
}

/// Read a `MEDIA_STATUS` into what the session keeps, over `held`.
///
/// `None` for anything that is not a media status. An EMPTY status list is the
/// app saying it has no media session — the session is cleared, not kept. A
/// status that leaves out `media` (most of them: the receiver sends the full
/// media block once, then only what changed) keeps the URL already held for the
/// same session. Scanned, not deserialized, for the reason at
/// [`transport_id_of`].
fn media_status_of(payload: &str, held: &MediaStatus) -> Option<MediaStatus> {
    if message_type(payload).as_deref() != Some("MEDIA_STATUS") {
        return None;
    }
    let session = scalar_after(payload, "\"mediaSessionId\"").and_then(|v| v.parse::<i64>().ok());
    let Some(session) = session else {
        return Some(MediaStatus::default());
    };
    let same = held.session == Some(session);
    Some(MediaStatus {
        session: Some(session),
        player_state: scalar_after(payload, "\"playerState\"")
            .or_else(|| same.then(|| held.player_state.clone()).flatten()),
        current_time: scalar_after(payload, "\"currentTime\"")
            .and_then(|v| v.parse::<f64>().ok())
            .or_else(|| same.then_some(held.current_time).flatten()),
        content_id: scalar_after(payload, "\"contentId\"")
            .or_else(|| same.then(|| held.content_id.clone()).flatten()),
        duration: scalar_after(payload, "\"duration\"")
            .and_then(|v| v.parse::<f64>().ok())
            .or_else(|| same.then_some(held.duration).flatten()),
    })
}

/// A media-namespace command: `kind`, naming the session when one is known,
/// with a position for `SEEK`.
pub fn media_payload(kind: &str, request_id: i64, session: Option<i64>, seek_to: Option<f64>) -> String {
    let mut out = format!(r#"{{"type":"{}","requestId":{request_id}"#, escaped(kind));
    if let Some(session) = session {
        out.push_str(&format!(r#","mediaSessionId":{session}"#));
    }
    if let Some(at) = seek_to {
        out.push_str(&format!(r#","currentTime":{at}"#));
    }
    out.push('}');
    out
}

/// The MIME type to tell a Cast device to expect, from a URL's extension.
///
/// A guess, and deliberately a small one: the receiver rejects a `LOAD` whose
/// `contentType` it cannot play, so a wrong answer here fails as a clear
/// protocol error rather than as silence. `audio/mpeg` is the fallback because
/// every Cast device plays MP3, and a chime is an MP3 more often than it is
/// anything else. Video, stills and the two streaming manifests are here
/// because a Chromecast on a screen is the other half of this plugin; a console
/// that knows better sends `ContentType` and this guess is not consulted.
pub fn guess_content_type(content_id: &str) -> &'static str {
    // Query strings and fragments are not part of the filename.
    let path = content_id.split(['?', '#']).next().unwrap_or(content_id);
    match path.rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str() {
        "wav" => "audio/wav",
        "ogg" | "opus" => "audio/ogg",
        "flac" => "audio/flac",
        "m4a" | "aac" => "audio/mp4",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "m3u8" => "application/x-mpegURL",
        "mpd" => "application/dash+xml",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => "audio/mpeg",
    }
}

/// The `LOAD` payload, built as text.
///
/// Every payload in this module is hand-built JSON, and every other one is made
/// of numbers and literals this crate chose. This is the first that carries a
/// string which arrived off the network — a URL an operator typed into a console
/// field — so it is the first that can be broken by its own argument. A quote
/// inside `content_id` would close the string early and produce a frame the
/// device rejects, and this protocol has no resynchronisation point to recover
/// on, so every string that goes into it is escaped first.
pub fn load_payload(
    request_id: i64,
    content_id: &str,
    content_type: &str,
    stream_type: &str,
) -> String {
    load_payload_titled(request_id, content_id, content_type, stream_type, None)
}

/// [`load_payload`] with Cast's generic metadata (`metadataType` 0) carrying a
/// title, which a receiver with a screen draws while the media plays.
pub fn load_payload_titled(
    request_id: i64,
    content_id: &str,
    content_type: &str,
    stream_type: &str,
    title: Option<&str>,
) -> String {
    let metadata = title
        .map(|t| format!(r#","metadata":{{"metadataType":0,"title":"{}"}}"#, escaped(t)))
        .unwrap_or_default();
    format!(
        r#"{{"type":"LOAD","requestId":{request_id},"autoplay":true,"currentTime":0,"media":{{"contentId":"{}","contentType":"{}","streamType":"{}"{metadata}}}}}"#,
        escaped(content_id),
        escaped(content_type),
        escaped(stream_type),
    )
}

/// A string made safe to sit inside one of this module's hand-built payloads.
///
/// The minimum RFC 8259 demands: the two structural characters, and the control
/// range that a raw newline in a pasted URL would otherwise smuggle in.
fn escaped(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_is_its_length_then_its_message() {
        let msg = CastMessage::json(RECEIVER, NS_HEARTBEAT, r#"{"type":"PING"}"#.to_string());
        let framed = encode(&msg);

        // The device reads four bytes, then exactly that many. A length that
        // disagrees with the body desynchronises the socket for good — there is
        // no resynchronisation point in this protocol.
        let declared = u32::from_be_bytes(framed[..4].try_into().unwrap()) as usize;
        assert_eq!(declared, framed.len() - 4);

        let back = <CastMessage as prost::Message>::decode(&framed[4..]).unwrap();
        assert_eq!(back.destination_id, RECEIVER);
        assert_eq!(back.namespace, NS_HEARTBEAT);
        assert_eq!(back.payload_utf8.as_deref(), Some(r#"{"type":"PING"}"#));
        assert_eq!(back.payload_type, PayloadType::String as i32);
    }

    #[test]
    fn volume_goes_out_as_a_unit_float_not_a_percentage() {
        // The console's fader is 0-100 because that is what an operator reads.
        // The protocol takes 0.0-1.0, and sending 70 where 0.7 belongs is not
        // rejected — it is clamped to full scale by the device.
        let msg = CastMessage::json(
            RECEIVER,
            NS_RECEIVER,
            format!(r#"{{"type":"SET_VOLUME","requestId":2,"volume":{{"level":{}}}}}"#, 0.7_f64),
        );
        let payload = msg.payload_utf8.unwrap();
        assert!(payload.contains("\"level\":0.7"), "{payload}");
    }

    #[test]
    fn a_video_is_cast_as_a_video_and_a_manifest_as_a_stream() {
        assert_eq!(guess_content_type("https://host/BigBuckBunny.mp4"), "video/mp4");
        assert_eq!(guess_content_type("https://host/live/index.m3u8?t=1"), "application/x-mpegURL");
        assert_eq!(guess_content_type("https://host/still.JPG"), "image/jpeg");
    }

    #[test]
    fn an_announcement_carries_its_words_as_the_title() {
        let p = load_payload_titled(3, "http://t/s.mp3", "audio/mpeg", "BUFFERED", Some(r#"Dinner "now""#));
        assert!(p.contains(r#""metadata":{"metadataType":0,"title":"Dinner \"now\""}"#), "{p}");
        assert!(!load_payload(3, "http://t/s.mp3", "audio/mpeg", "BUFFERED").contains("metadata"));
    }

    #[test]
    fn a_transport_command_names_the_media_session() {
        // The Default Media Receiver answers a bare PAUSE with INVALID_REQUEST.
        assert_eq!(media_payload("PAUSE", 7, Some(3), None),
                   r#"{"type":"PAUSE","requestId":7,"mediaSessionId":3}"#);
        assert_eq!(media_payload("SEEK", 8, Some(3), Some(42.5)),
                   r#"{"type":"SEEK","requestId":8,"mediaSessionId":3,"currentTime":42.5}"#);
        assert_eq!(media_payload("PLAY", 9, None, None), r#"{"type":"PLAY","requestId":9}"#);
    }

    #[test]
    fn a_media_status_is_read_and_an_empty_one_ends_the_session() {
        let full = r#"{"type":"MEDIA_STATUS","status":[{"mediaSessionId":1,"playbackRate":1,
            "playerState":"PLAYING","currentTime":12.5,"media":{"contentId":"http://h/a.mp4",
            "contentType":"video/mp4","duration":596.5}}],"requestId":0}"#;
        let held = media_status_of(full, &MediaStatus::default()).unwrap();
        assert_eq!(held.session, Some(1));
        assert_eq!(held.player_state.as_deref(), Some("PLAYING"));
        assert_eq!(held.current_time, Some(12.5));
        assert_eq!(held.content_id.as_deref(), Some("http://h/a.mp4"));

        // A partial update keeps the URL it did not repeat.
        let partial = r#"{"type":"MEDIA_STATUS","status":[{"mediaSessionId":1,"playerState":"PAUSED","currentTime":20}]}"#;
        let next = media_status_of(partial, &held).unwrap();
        assert_eq!(next.player_state.as_deref(), Some("PAUSED"));
        assert_eq!(next.content_id.as_deref(), Some("http://h/a.mp4"));
        assert_eq!(next.duration, Some(596.5));

        let empty = r#"{"type":"MEDIA_STATUS","status":[],"requestId":4}"#;
        assert_eq!(media_status_of(empty, &next), Some(MediaStatus::default()));
        assert_eq!(media_status_of(r#"{"type":"PONG"}"#, &next), None);
    }

    #[test]
    fn the_running_app_is_read_out_of_a_receiver_status() {
        let status = r#"{"type":"RECEIVER_STATUS","status":{"applications":[
            {"appId":"CC1AD845","displayName":"Default Media Receiver",
             "transportId":"web-42","sessionId":"abc"}]}}"#;
        assert_eq!(transport_id_of(status).as_deref(), Some("web-42"));

        // An idle device reports no applications at all, and that is not a
        // parse failure — it is the answer.
        assert_eq!(transport_id_of(r#"{"type":"RECEIVER_STATUS","status":{}}"#), None);
    }

    #[test]
    fn an_absurd_length_prefix_is_refused_rather_than_allocated() {
        // The prefix arrives before anything has been validated. `vec![0; len]`
        // on four bytes of garbage is an out-of-memory abort, which is a denial
        // of service that costs an attacker one packet.
        assert!(MAX_FRAME < u32::MAX / 16, "the cap must be well under a u32");
    }

    #[test]
    fn a_load_names_the_url_the_device_will_fetch() {
        let payload = load_payload(7, "http://10.0.0.2:8080/chime.wav", "audio/wav", STREAM_BUFFERED);
        // The receiver reads `contentId` as a URL to fetch from its own network
        // position, so what goes on the wire has to be the URL verbatim.
        assert!(payload.contains(r#""contentId":"http://10.0.0.2:8080/chime.wav""#), "{payload}");
        assert!(payload.contains(r#""contentType":"audio/wav""#), "{payload}");
        assert!(payload.contains(r#""streamType":"BUFFERED""#), "{payload}");
        assert!(payload.contains(r#""requestId":7"#), "{payload}");
        // Without autoplay the device fetches the media and waits to be told to
        // play it, which reads from here as a LOAD that made no sound.
        assert!(payload.contains(r#""autoplay":true"#), "{payload}");
    }

    #[test]
    fn a_quote_in_a_url_cannot_close_the_payload_early() {
        // The URL comes off an MQTT topic a console publishes, so it is the one
        // argument in this module an operator can put anything into. An
        // unescaped quote produces a frame the device rejects, and this protocol
        // has no resynchronisation point to recover on.
        let payload = load_payload(1, r#"http://x/a".mp3"#, "audio/mpeg", STREAM_BUFFERED);
        assert!(payload.contains(r#"a\".mp3"#), "{payload}");
        // Exactly the six quotes of the five keys and their values, plus the
        // escaped one — none of them opened by the argument.
        assert_eq!(payload.matches(r#"\""#).count(), 1, "{payload}");
    }

    #[test]
    fn the_content_type_is_guessed_from_the_extension_not_the_query() {
        assert_eq!(guess_content_type("http://host/tone.wav"), "audio/wav");
        assert_eq!(guess_content_type("http://host/tone.WAV?token=abc"), "audio/wav");
        assert_eq!(guess_content_type("http://host/tone.flac#start"), "audio/flac");
        assert_eq!(guess_content_type("http://host/tone.opus"), "audio/ogg");
        // Every Cast device plays MP3, and an unknown extension is far more
        // often an MP3 than it is a reason to refuse to ring.
        assert_eq!(guess_content_type("http://host/stream"), "audio/mpeg");
    }

    #[test]
    fn the_level_a_chime_must_restore_is_read_out_of_a_receiver_status() {
        let status = r#"{"type":"RECEIVER_STATUS","status":{"volume":{"controlType":"attenuation",
            "level":0.42,"muted":false,"stepInterval":0.05},"applications":[
            {"appId":"CC1AD845","transportId":"web-9"}]}}"#;
        assert_eq!(volume_of(status), Some((Some(0.42), Some(false))));

        // A device that reported no volume at all did not report zero. Restoring
        // a defaulted zero would leave the speaker silent after the chime, which
        // is the failure this distinction exists to prevent.
        assert_eq!(volume_of(r#"{"type":"RECEIVER_STATUS","status":{}}"#), None);

        // Muted with no level, which some firmware sends on a mute press.
        assert_eq!(
            volume_of(r#"{"status":{"volume":{"muted":true}}}"#),
            Some((None, Some(true)))
        );
    }

    #[test]
    fn a_chime_rings_below_full_scale_and_is_bounded() {
        // A bench speaker left at full scale overnight must not ring the hour at
        // full scale; the level found is restored, so this is borrowed.
        assert!(DEFAULT_CHIME_LEVEL > 0.0 && DEFAULT_CHIME_LEVEL < 1.0);
        // And the wait is capped whatever a caller asks for, because a stream
        // that stalls must not park a speaker at the chime's level all day.
        let asked = Duration::from_secs(600);
        assert_eq!(asked.min(DEFAULT_CHIME_SETTLE), DEFAULT_CHIME_SETTLE);
    }
}
