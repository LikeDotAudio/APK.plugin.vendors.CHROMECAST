// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! Play, pause and stop over an existing media session.

use super::device::MEDIA_NAMESPACE;
use super::{CastError, PlayerState, Session};

impl Session {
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
}

impl Session {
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

enum Transport {
    Play,
    Pause,
    Stop,
}
