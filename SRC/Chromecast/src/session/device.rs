// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! Opening, reading and closing one Cast V2 conversation.

use std::io;
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rust_cast::CastDevice;
use rust_cast::channels::receiver::Volume;

use super::CastError;
use crate::discovery::CastEndpoint;
use crate::status::{DeviceStatus, NowPlaying, from_receiver};

/// The platform receiver every Cast device answers on.
const RECEIVER_ID: &str = "receiver-0";

/// An app that advertises this namespace has a media session worth asking about.
pub(super) const MEDIA_NAMESPACE: &str = "urn:x-cast:com.google.cast.media";

/// Backdrop — the ambient photo screensaver. It is an app, so the receiver
/// reports it as one, but nothing is playing and it must not read as casting.
const BACKDROP_APP_ID: &str = "E8C28D3C";

/// An open Cast V2 session against one device.
///
/// `'static` rather than borrowed: every id handed to the library is an owned
/// `String` or a `&'static str` const, so the session never borrows from the
/// endpoint that produced it and can outlive it.
pub struct Session {
    pub(super) device: CastDevice<'static>,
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
}

impl Drop for Session {
    /// Say goodbye rather than dropping the socket on the floor. A Cast device
    /// holds a slot for a sender that vanished, and a device that has been
    /// polled all day by a process that never disconnects accumulates them.
    fn drop(&mut self) {
        let _ = self.device.connection.disconnect(RECEIVER_ID.to_string());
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
