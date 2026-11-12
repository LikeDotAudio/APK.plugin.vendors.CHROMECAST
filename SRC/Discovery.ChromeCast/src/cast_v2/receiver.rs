// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! The receiver channel (`urn:x-cast:com.google.cast.receiver`): the device
//! itself — its status, volume, mute, LAUNCH and STOP — and the scans that read
//! a receiver status. Split out of `cast_v2.rs` (ROAD-3758).

use super::*;

impl CastSession {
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
}

/// Pull `transportId` out of a receiver status without parsing the whole thing.
///
/// A receiver status is a large, loosely specified document that grows fields
/// between firmware releases; one string is wanted from it, and a hand-rolled
/// scan cannot fail to deserialize because some unrelated field changed shape.
pub(super) fn transport_id_of(payload: &str) -> Option<String> {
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
pub(super) fn volume_of(payload: &str) -> Option<(Option<f64>, Option<bool>)> {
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
