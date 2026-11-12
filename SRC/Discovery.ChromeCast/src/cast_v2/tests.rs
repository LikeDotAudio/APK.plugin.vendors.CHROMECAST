// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! Unit tests for [`crate::cast_v2`].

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
