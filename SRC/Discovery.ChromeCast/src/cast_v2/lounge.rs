// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! The YouTube lounge's first step on the Cast socket: launch YouTube's
//! receiver and ask it for its `screenId` (the rest is [`crate::youtube`]).
//! Split out of `cast_v2.rs` (ROAD-3758).

use super::*;

impl CastSession {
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
}
