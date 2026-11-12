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

mod announce;
mod lounge;
mod media;
mod receiver;

pub use announce::Chime;
pub use media::{guess_content_type, load_payload, load_payload_titled, media_payload};
use media::media_status_of;
use receiver::{transport_id_of, volume_of};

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
mod tests;
