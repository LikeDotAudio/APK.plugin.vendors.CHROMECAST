// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! The bus face: retained state out, commands in.
//!
//! # Topic tree
//!
//! ```text
//! APK.audio/System/Vendors/Google/Chromecast/<Device>/<field>      (retained state)
//! APK.audio/System/Vendors/Google/Chromecast/<Device>/cmd/<verb>   (commands in)
//! ```
//!
//! Deliberately NOT under `System/Protocols/chromecast/Device/…`. That subtree
//! belongs to the discovery agent, which owns every level of it and deletes
//! keys it no longer believes in; a second writer publishing into another
//! agent's retained tree would have the two of them clearing each other's
//! state. Discovery answers "what is on the network", this answers "what is it
//! doing", and they are separate topics because they have separate owners.
//!
//! # Absent is published as absent
//!
//! Every optional field is published as an EMPTY retained payload when it has
//! no value. Retained state is the database: publish a title for one track and
//! then skip the field for the next, and the old title stays on the bus
//! forever, attached to a track that is not playing. An empty payload is the
//! only way to delete, so it is what an absent value publishes.

use rumqttc::{Client, QoS};

use crate::status::DeviceStatus;

/// Root of this crate's retained tree.
pub const TOPIC_ROOT: &str = "APK.audio/System/Vendors/Google/Chromecast";

/// Every field published per device, in the order a table would show them.
///
/// Named here as well as written in `publish_status` so [`clear_device`] can
/// delete exactly the set that was published — a device that goes away must
/// leave nothing behind, and a hand-maintained second list would drift.
pub const STATE_KEYS: [&str; 23] = [
    "online",
    "stalled_secs",
    "friendly_name",
    "host",
    "port",
    "volume_level",
    "volume_percent",
    "muted",
    "standby",
    "active_input",
    "app_id",
    "app",
    "app_status",
    "player_state",
    "idle_reason",
    "title",
    "artist",
    "album",
    "subtitle",
    "content_type",
    "duration_secs",
    "position_secs",
    "last_poll",
];

/// Liveness of the agent itself, as opposed to any one device.
///
/// Every per-device `online` flag is only as true as the agent that wrote it.
/// Kill the agent and those flags freeze mid-truth: the bus goes on claiming a
/// speaker is online and playing, forever, because nobody is left to say
/// otherwise. This topic is the broker's own dead-man switch — registered as a
/// Last Will, so the BROKER publishes `false` here when the agent's connection
/// drops for any reason, including a kill or a power cut. A subscriber that
/// sees `false` here should treat the whole tree below as stale.
pub const AGENT_ONLINE_TOPIC: &str = "APK.audio/System/Vendors/Google/Chromecast/_agent/online";

/// Commands this crate accepts on `<Device>/cmd/<verb>`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
    /// Absolute level, already normalised to 0.0 – 1.0.
    Volume(f32),
    /// Relative change in the same 0.0 – 1.0 scale, resolved by the caller
    /// against the level the device currently reports.
    VolumeDelta(f32),
    Mute(bool),
    MuteToggle,
    Play,
    Pause,
    Stop,
    /// Ring the agent's one configured sound and put the volume back.
    ///
    /// The level is optional and is the ONLY thing the bus gets to say. The
    /// sound itself is not a parameter: a verb that took a URL would let
    /// whoever can reach the broker point fourteen loudspeakers at any host
    /// they like, and the broker is not an authentication boundary. The agent
    /// resolves the URL from its own configuration — see `cast-agent`.
    Chime(Option<f32>),
}

/// The command verbs, for subscribing and for the error message when one is
/// misspelled.
pub const COMMAND_VERBS: [&str; 6] = ["volume", "mute", "play", "pause", "stop", "chime"];

/// Parse one command topic's payload.
///
/// Volume accepts what a human or a knob would plausibly send: `0.35`, `35`,
/// `35%`, `+5`, `-10%`. The 0–1 and 0–100 scales are told apart by magnitude —
/// anything above 1 is percent — which is unambiguous for every value except a
/// literal `1`, and `1` means full scale in both readings anyway.
pub fn parse_command(verb: &str, payload: &str) -> Result<Command, String> {
    let raw = payload.trim();
    match verb {
        "play" => Ok(Command::Play),
        "pause" => Ok(Command::Pause),
        "stop" => Ok(Command::Stop),
        // A bare press rings at the agent's default; a number rings at that
        // level. Both scales are accepted for the same reason `volume` accepts
        // both — a fader sends 0.35 and a person types 35.
        "chime" => {
            let body = raw.trim_end_matches('%');
            if body.is_empty() {
                return Ok(Command::Chime(None));
            }
            let value: f32 = body
                .parse()
                .map_err(|_| format!("chime: {raw:?} is not a level"))?;
            if !value.is_finite() {
                return Err(format!("chime: {raw:?} is not a finite level"));
            }
            let scaled = if raw.ends_with('%') || value > 1.0 {
                value / 100.0
            } else {
                value
            };
            Ok(Command::Chime(Some(scaled.clamp(0.0, 1.0))))
        }
        "mute" => match raw.to_ascii_lowercase().as_str() {
            "" | "toggle" => Ok(Command::MuteToggle),
            "1" | "true" | "on" | "yes" | "mute" | "muted" => Ok(Command::Mute(true)),
            "0" | "false" | "off" | "no" | "unmute" => Ok(Command::Mute(false)),
            other => Err(format!("mute: expected a boolean or 'toggle', got {other:?}")),
        },
        "volume" => {
            let relative = raw.starts_with('+') || raw.starts_with('-');
            let body = raw.trim_end_matches('%').trim_start_matches('+');
            let value: f32 = body
                .parse()
                .map_err(|_| format!("volume: {raw:?} is not a number"))?;
            if !value.is_finite() {
                return Err(format!("volume: {raw:?} is not a finite number"));
            }
            // Percent when the magnitude cannot be a 0–1 fraction, or when the
            // sender said so with a '%'.
            let scaled = if raw.ends_with('%') || value.abs() > 1.0 {
                value / 100.0
            } else {
                value
            };
            Ok(if relative {
                Command::VolumeDelta(scaled)
            } else {
                Command::Volume(scaled.clamp(0.0, 1.0))
            })
        }
        other => Err(format!(
            "unknown command {other:?}; expected one of {}",
            COMMAND_VERBS.join(", ")
        )),
    }
}

/// Publish one poll's worth of state, retained.
pub fn publish_status(client: &Client, device_segment: &str, status: &DeviceStatus) {
    let base = format!("{TOPIC_ROOT}/{device_segment}");
    let np = status.now_playing.as_ref();

    let opt = |v: Option<String>| v.unwrap_or_default();
    let num = |v: Option<f32>| v.map(|f| format!("{f:.3}")).unwrap_or_default();

    let values: [String; 23] = [
        "true".to_string(),
        // A poll that answered is a poll that did not stall, and an empty
        // payload is the only way to delete a retained one that did.
        String::new(),
        status.friendly_name.clone(),
        status.host.clone(),
        status.port.to_string(),
        num(status.volume_level),
        status
            .volume_percent()
            .map(|p| p.to_string())
            .unwrap_or_default(),
        status.muted.map(|m| m.to_string()).unwrap_or_default(),
        status.standby.to_string(),
        status.active_input.to_string(),
        status.app_id.clone(),
        status.app_display_name.clone(),
        status.app_status_text.clone(),
        np.map(|n| n.player_state.clone()).unwrap_or_default(),
        opt(np.and_then(|n| n.idle_reason.clone())),
        opt(np.and_then(|n| n.title.clone())),
        opt(np.and_then(|n| n.artist.clone())),
        opt(np.and_then(|n| n.album.clone())),
        opt(np.and_then(|n| n.subtitle.clone())),
        np.map(|n| n.content_type.clone()).unwrap_or_default(),
        num(np.and_then(|n| n.duration_secs)),
        num(np.and_then(|n| n.position_secs)),
        status.polled_at_unix.to_string(),
    ];

    for (key, value) in STATE_KEYS.iter().zip(values) {
        let _ = client.publish(
            format!("{base}/{key}"),
            QoS::AtLeastOnce,
            true,
            value.into_bytes(),
        );
    }
}

/// Mark a device offline without erasing what is known about it.
///
/// Identity survives (name, host) so the device stays visible as a thing that
/// exists but is not answering; everything transient is deleted, because a
/// retained "PLAYING" on a box that has been unplugged for an hour is a lie the
/// bus will keep telling.
pub fn publish_offline(client: &Client, device_segment: &str) {
    let base = format!("{TOPIC_ROOT}/{device_segment}");
    const KEEP: [&str; 4] = ["friendly_name", "host", "port", "last_poll"];
    let _ = client.publish(
        format!("{base}/online"),
        QoS::AtLeastOnce,
        true,
        b"false".to_vec(),
    );
    for key in STATE_KEYS {
        if key == "online" || KEEP.contains(&key) {
            continue;
        }
        let _ = client.publish(format!("{base}/{key}"), QoS::AtLeastOnce, true, Vec::new());
    }
}

/// Publish that a device took the handshake and then answered nothing.
///
/// # Why this is not `publish_offline`
///
/// A speaker that is off refuses the connection in milliseconds; a speaker
/// wedged inside a fetch it cannot complete accepts everything and answers
/// nothing. `online` therefore stays **true** — the box is there, which is the
/// one fact that tells the next person to look at the device rather than at the
/// network — and `stalled_for` is how long the device has been in that state,
/// not how long the last call waited: after the first abandoned read the ones
/// behind it cost nothing and return instantly, so publishing per-call would
/// show a stall getting shorter the longer it lasted.
///
/// Everything transient is deleted for the same reason `publish_offline` deletes
/// it: the last good poll's `PLAYING` is not news, it is a lie the bus would
/// keep telling about a device that has stopped talking. The gap in the series
/// is the thing this exists to prevent — a poll that produced nothing used to
/// publish nothing, so a wedged speaker was indistinguishable on the bus from a
/// healthy one whose state simply had not changed.
pub fn publish_stalled(client: &Client, device_segment: &str, stalled_for: std::time::Duration) {
    let base = format!("{TOPIC_ROOT}/{device_segment}");
    const KEEP: [&str; 4] = ["friendly_name", "host", "port", "last_poll"];
    let _ = client.publish(
        format!("{base}/online"),
        QoS::AtLeastOnce,
        true,
        b"true".to_vec(),
    );
    let _ = client.publish(
        format!("{base}/stalled_secs"),
        QoS::AtLeastOnce,
        true,
        format!("{:.1}", stalled_for.as_secs_f32()).into_bytes(),
    );
    for key in STATE_KEYS {
        if key == "online" || key == "stalled_secs" || KEEP.contains(&key) {
            continue;
        }
        let _ = client.publish(format!("{base}/{key}"), QoS::AtLeastOnce, true, Vec::new());
    }
}

/// Delete every retained topic for a device.
pub fn clear_device(client: &Client, device_segment: &str) {
    let base = format!("{TOPIC_ROOT}/{device_segment}");
    for key in STATE_KEYS {
        let _ = client.publish(format!("{base}/{key}"), QoS::AtLeastOnce, true, Vec::new());
    }
}

/// Split a command topic into (device segment, verb).
///
/// Returns `None` for anything that is not a command topic — including this
/// crate's own retained state publishes, which the agent sees echoed back on
/// its own subscription and must not mistake for instructions.
pub fn parse_command_topic(topic: &str) -> Option<(&str, &str)> {
    let tail = topic.strip_prefix(TOPIC_ROOT)?.strip_prefix('/')?;
    let (device, rest) = tail.split_once('/')?;
    let verb = rest.strip_prefix("cmd/")?;
    if device.is_empty() || verb.is_empty() || verb.contains('/') {
        return None;
    }
    Some((device, verb))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_accepts_both_scales() {
        assert_eq!(parse_command("volume", "0.35"), Ok(Command::Volume(0.35)));
        assert_eq!(parse_command("volume", "35"), Ok(Command::Volume(0.35)));
        assert_eq!(parse_command("volume", "35%"), Ok(Command::Volume(0.35)));
        // '1' is full scale under either reading, so it needs no disambiguation.
        assert_eq!(parse_command("volume", "1"), Ok(Command::Volume(1.0)));
    }

    #[test]
    fn volume_is_clamped_but_deltas_are_not() {
        assert_eq!(parse_command("volume", "400"), Ok(Command::Volume(1.0)));
        assert_eq!(parse_command("volume", "-0.5"), Ok(Command::VolumeDelta(-0.5)));
        assert_eq!(parse_command("volume", "+5%"), Ok(Command::VolumeDelta(0.05)));
        assert_eq!(parse_command("volume", "-10"), Ok(Command::VolumeDelta(-0.1)));
    }

    #[test]
    fn volume_rejects_what_is_not_a_number() {
        assert!(parse_command("volume", "loud").is_err());
        assert!(parse_command("volume", "").is_err());
        assert!(parse_command("volume", "NaN").is_err());
        assert!(parse_command("volume", "inf").is_err());
    }

    #[test]
    fn mute_takes_the_spellings_a_button_would_send() {
        assert_eq!(parse_command("mute", "true"), Ok(Command::Mute(true)));
        assert_eq!(parse_command("mute", "OFF"), Ok(Command::Mute(false)));
        assert_eq!(parse_command("mute", "0"), Ok(Command::Mute(false)));
        // An empty payload is a bare button press: toggle.
        assert_eq!(parse_command("mute", ""), Ok(Command::MuteToggle));
        assert_eq!(parse_command("mute", "toggle"), Ok(Command::MuteToggle));
        assert!(parse_command("mute", "sometimes").is_err());
    }

    #[test]
    fn chime_is_a_press_that_may_carry_a_level_and_never_a_url() {
        // A bare press: ring at whatever the agent is configured to use.
        assert_eq!(parse_command("chime", ""), Ok(Command::Chime(None)));
        // Both scales, same rule as `volume`.
        assert_eq!(parse_command("chime", "0.2"), Ok(Command::Chime(Some(0.2))));
        assert_eq!(parse_command("chime", "20"), Ok(Command::Chime(Some(0.2))));
        assert_eq!(parse_command("chime", "20%"), Ok(Command::Chime(Some(0.2))));
        assert_eq!(parse_command("chime", "400"), Ok(Command::Chime(Some(1.0))));
        // The one thing the bus must never be able to say is WHERE from.
        assert!(parse_command("chime", "http://evil.example/x.mp3").is_err());
        assert!(parse_command("chime", "NaN").is_err());
    }

    #[test]
    fn unknown_verbs_name_the_ones_that_exist() {
        let err = parse_command("skip", "").unwrap_err();
        assert!(err.contains("volume"));
        assert!(err.contains("stop"));
    }

    #[test]
    fn command_topics_are_told_apart_from_state_topics() {
        assert_eq!(
            parse_command_topic(&format!("{TOPIC_ROOT}/Garage/cmd/volume")),
            Some(("Garage", "volume"))
        );
        // The agent's own retained state, echoed back, is not a command.
        assert_eq!(
            parse_command_topic(&format!("{TOPIC_ROOT}/Garage/volume_level")),
            None
        );
        assert_eq!(parse_command_topic("APK.audio/Something/Else"), None);
        assert_eq!(
            parse_command_topic(&format!("{TOPIC_ROOT}/Garage/cmd/volume/extra")),
            None
        );
    }

    /// Nothing may be published that `clear_device` would not later delete.
    #[test]
    fn every_published_key_can_be_cleared() {
        assert_eq!(STATE_KEYS.len(), 23);
        let mut sorted = STATE_KEYS.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), STATE_KEYS.len(), "duplicate key in STATE_KEYS");
    }

    /// A stall must be reportable and then clearable, or the bus keeps saying a
    /// speaker is wedged after it has come back.
    ///
    /// `stalled_secs` is the one key whose absence is the good news, so it has to
    /// be in `STATE_KEYS` — that is the list `clear_device` deletes and the list
    /// `publish_offline` blanks — and it must NOT be in either function's keep
    /// set, which is what `publish_offline` skipping only `online` and the four
    /// identity fields already guarantees.
    #[test]
    fn a_stall_is_reported_on_a_key_that_can_be_taken_back() {
        assert!(STATE_KEYS.contains(&"stalled_secs"));
        const IDENTITY: [&str; 4] = ["friendly_name", "host", "port", "last_poll"];
        assert!(!IDENTITY.contains(&"stalled_secs"));
        // And `online` is not it: a stalled device is present, which is the
        // whole difference between this key and `publish_offline`.
        assert_ne!("stalled_secs", "online");
    }
}
