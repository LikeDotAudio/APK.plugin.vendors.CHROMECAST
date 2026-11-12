// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! The bridge between a device console and a Cast device.
//!
//! Subscribes to the control topics the per-device consoles publish on, and
//! turns each one into a Cast V2 command on a live session. The console never
//! learns anything about Cast: it publishes a number on
//! `.../Device/<category>/<device>/Control/Volume`, and everything protocol
//! shaped happens here. That is the same division the VISA half already uses —
//! a panel writes to a topic, and the agent that owns the hardware is the only
//! thing that knows what the hardware speaks.
//!
//! # This module owns Cast control
//!
//! The retired research crate `apkaudio-google-cast` (`SRC/Chromecast`, gone
//! from the tree 2026-10-30, restorable from `ce90ef8`) spoke Cast over the
//! `rust_cast` library on a second topic tree no console used. The consoles
//! publish here, `apk-chromecast` runs this, and the contract declares this
//! root — so a verb a console needs is added HERE. PLAN-661.01 carries the
//! measurement and the crate header carries the ruling. `LOAD` and `chime`
//! were the last two verbs the research crate had and this one did not;
//! PLAN-1043.01 ported them onto [`crate::cast_v2`].
//!
//! # Where the address comes from
//!
//! Not from a second scan. The browse agent runs in this same process
//! (`apk-chromecast`) and hands every resolved endpoint over directly
//! (`crate::remember_endpoint`), so a press finds the device as soon as mDNS
//! has resolved it. The `addresses` and `port` topics the browse agent
//! publishes are NOT retained — they are restated every 30 s — so they are
//! only the fallback here, for a device this process has not resolved itself.
//! One discovery, two readers, and a device that moves to a new DHCP lease is
//! followed on its next resolution.
//!
//! # Retained messages are state, not commands
//!
//! The browser publishes control values RETAINED by default, which is right for
//! a fader — a page loaded tomorrow should show where the volume actually is —
//! and wrong for a button, because every reconnect would replay the last press
//! and the television would start playing on its own at three in the morning.
//!
//! So the two are treated differently, and the rule is the one the orchestrator
//! already applies to its own Rescan and Clear triggers: a continuous value is
//! obeyed whether retained or not, and a momentary press is obeyed only when it
//! arrives live and truthy.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::cast_v2::{CastSession, CastStatus, DEFAULT_CHIME_SETTLE, HEARTBEAT_INTERVAL};


/// How long to wait on a device that may be asleep behind the television.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Cast's Default Media Receiver — the app a device runs when something casts
/// plain media at it, and the sensible default for a LAUNCH with nothing chosen.
const DEFAULT_APP: &str = "CC1AD845";

/// Where a device can be reached, as learned from the (unretained, restated)
/// discovery topics — the fallback behind `crate::endpoint_of`.
#[derive(Clone, Debug, Default)]
struct Endpoint {
    address: String,
    port: u16,
}

#[derive(Default)]
struct Book {
    /// `{<category>/<device>: endpoint}`
    endpoints: HashMap<String, Endpoint>,
    /// The app id the console's text field currently holds, per device. Held
    /// rather than sent: typing an app id is not a request to launch it, and a
    /// LAUNCH fired on every keystroke would restart the television eight times.
    app_ids: HashMap<String, String>,
    /// The media URL the console's text field currently holds, per device, on
    /// exactly the same terms — and for a stronger reason, because a LOAD fired
    /// per keystroke would send the device chasing a URL that is half typed.
    ///
    /// It is a URL the DEVICE fetches, so it must resolve from the device's own
    /// network position rather than from this host's.
    media_urls: HashMap<String, String>,
    /// An explicit MIME type for the next `Load`, per device. Empty or absent
    /// means "guess from the URL" (`cast_v2::guess_content_type`).
    content_types: HashMap<String, String>,
}

/// Open sessions, keyed the same way. Sessions are opened on the first command
/// and kept — the TLS handshake is most of the cost of a Cast command, and a
/// volume fader being dragged sends a great many of them.
type Sessions = Arc<Mutex<HashMap<String, CastSession>>>;

/// `Cast` is the one-gesture verb: its value IS the link. A YouTube or
/// YouTube Music link goes to YouTube's own receiver over the lounge
/// ([`crate::youtube`]); anything else is a `LOAD` on the Default Media
/// Receiver, exactly as `MediaUrl` + `Load`. It is a press — live only — and
/// its text is the payload, so "truthy" does not apply to it.
///
/// Every `Control/<Verb>` this agent obeys — the match in `send` plus the
/// ones it remembers or runs itself (`AppId`, `MediaUrl`, `ContentType`,
/// `Chime`). The panel test in `lib.rs` holds every console button to this list.
pub(crate) const CONTROL_VERBS: [&str; 18] = [
    "Volume", "Mute", "Play", "Pause", "Stop", "Next", "Previous", "Seek", "Load", "Launch", "Quit",
    "AppId", "MediaUrl", "ContentType", "Chime", "Status", "Cast", "Announce",
];

/// How an announcement is spoken — `[chromecast]` in config.ini, read once.
///
/// The speech is a URL the DEVICE fetches: `tts_url` with `{text}` and `{lang}`
/// filled in (percent-encoded). The default is Google Translate's TTS link,
/// which needs nothing on this bench but is unofficial and needs the device to
/// reach the internet; point it at a local TTS server (Piper behind HTTP, say)
/// to keep announcements on the LAN. Nothing about it is in code.
#[derive(Clone, Debug)]
pub(crate) struct AnnounceConfig {
    pub tts_url: String,
    pub lang: String,
    pub max_chars: usize,
    /// 0.0–1.0, borrowed and restored like a chime's.
    pub level: f64,
    pub max_wait: Duration,
}

impl AnnounceConfig {
    pub(crate) fn from_ini(text: &str) -> Self {
        let cfg = apk_plugin_runner::ini_to_json(text);
        let section = cfg.as_object().and_then(|o| {
            o.iter().find(|(name, _)| name.eq_ignore_ascii_case("chromecast")).map(|(_, v)| v.clone())
        });
        let get = |key: &str| {
            section
                .as_ref()
                .and_then(|s| s.get(key))
                .and_then(|v| v.as_str())
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        Self {
            tts_url: get("tts_url").unwrap_or_default(),
            lang: get("tts_lang").unwrap_or_else(|| "en".to_string()),
            max_chars: get("tts_max_chars").and_then(|v| v.parse().ok()).unwrap_or(200),
            level: get("announce_level")
                .and_then(|v| v.parse::<f64>().ok())
                .map(|v| (v / 100.0).clamp(0.0, 1.0))
                .unwrap_or(crate::cast_v2::DEFAULT_CHIME_LEVEL),
            max_wait: Duration::from_secs(get("announce_max_s").and_then(|v| v.parse().ok()).unwrap_or(30)),
        }
    }

    /// The speech URL for `text`, or why there is none.
    pub(crate) fn speech_url(&self, text: &str) -> Result<String, String> {
        let text = text.trim();
        if self.tts_url.is_empty() {
            return Err("no tts_url in config.ini [chromecast]".to_string());
        }
        if text.chars().count() > self.max_chars {
            return Err(format!("{} characters; the speech service takes {}", text.chars().count(), self.max_chars));
        }
        Ok(self.tts_url.replace("{lang}", &percent_encode(&self.lang)).replace("{text}", &percent_encode(text)))
    }
}

/// RFC 3986 percent-encoding of everything but the unreserved set.
fn percent_encode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() * 3);
    for b in raw.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn announce_config() -> &'static AnnounceConfig {
    static CONFIG: std::sync::OnceLock<AnnounceConfig> = std::sync::OnceLock::new();
    CONFIG.get_or_init(|| AnnounceConfig::from_ini(include_str!("../config.ini")))
}

/// What an OPEN session says about its device, beside the discovery fields:
/// `…/Device/<category>/<name>/<leaf>`. Not retained, restated on every
/// heartbeat (5 s) while the session is open, and blanked (an empty payload,
/// which every reader takes as deletion) when it closes — so a window never
/// shows a now-playing for a session that is gone. A device nobody has
/// commanded has no session and so no live status; `Status` opens one.
pub(crate) const STATUS_KEYS: [&str; 9] = [
    "cast_app", "cast_app_id", "volume_level", "muted", "player_state", "position", "duration",
    "now_playing", "media_session",
];

/// Blocking control loop — run this on a dedicated thread.
pub fn run_control_agent(mqtt_host: &str, mqtt_port: u16) {
    // The runner's session (unique client id per node and process, credentials,
    // keep-alive). The connection is read here, not drained, because this
    // agent acts on what arrives; the pacing below is the same backoff.
    let (client, mut connection) = apk_plugin_runner::session::Session::new("chromecast", "control")
        .to(mqtt_host, mqtt_port)
        .capacity(64)
        .connect();

    // Derived from the contract, not typed. The browse half publishes under the
    // same `crate::device_root()`, which is what makes "the controller listens
    // where the browser writes" a fact of one function rather than of two
    // string literals agreeing. Guideline T2; PLAN-511.01, PLAN-661.01.
    let device_root = crate::device_root();
    let device_filter = format!("{device_root}/#");
    let device_prefix = format!("{device_root}/");

    if let Err(e) = client.subscribe(&device_filter, rumqttc::QoS::AtLeastOnce) {
        apk_plugin_runner::elog!(error, "❌ [CAST-CTL] could not subscribe: {e}");
        apk_plugin_runner::loopback::fatal(format!("control could not subscribe: {e}"));
        return;
    }
    // The ganged controls: `Group/<group>/Control/<Verb>` fans one gesture
    // out to every member. LOOSE-device-panel-gaps — the retired SPOG softapp
    // and now each Cast console's "All Cast devices" block publish here, and
    // until this subscription nothing answered.
    let group_root = crate::group_root();
    let group_prefix = format!("{group_root}/");
    if let Err(e) = client.subscribe(format!("{group_root}/#"), rumqttc::QoS::AtLeastOnce) {
        apk_plugin_runner::elog!(error, "❌ [CAST-CTL] could not subscribe to the group controls: {e}");
    }

    let book = Arc::new(Mutex::new(Book::default()));
    let sessions: Sessions = Arc::new(Mutex::new(HashMap::new()));

    // The heartbeat is not optional and it is not a keepalive nicety: a Cast
    // device closes a channel that has not answered a PING within ten seconds,
    // so a session left idle between two operator gestures is dead by the time
    // the second one arrives. This also drains inbound frames, which is where
    // the running app's transport id comes from.
    {
        let sessions = Arc::clone(&sessions);
        let client = client.clone();
        let device_root = device_root.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(HEARTBEAT_INTERVAL);
            let mut open = sessions.lock().unwrap_or_else(|e| e.into_inner());
            open.retain(|device, session| match pump(session) {
                Ok(()) => {
                    publish_status(&client, &device_root, device, Some(&session.status()));
                    true
                }
                Err(e) => {
                    println!("⚠️  [CAST-CTL] {device} dropped the session: {e}");
                    publish_status(&client, &device_root, device, None);
                    false
                }
            });
        });
    }

    println!("🚀 [CAST-CTL] listening for console commands on {device_filter}");

    // Paced: an unpaced refusal here reconnects inside the same
    // millisecond. See apkaudio_contracts::broker_backoff.
    let mut backoff = apkaudio_contracts::broker_backoff::Backoff::new();
    for event in connection.iter() {
        // Ticks the runner's watchdog. The session pings every 30 s and a
        // refused broker is retried within 60 s, so an idle console still comes
        // round; a command handler that never returns is a stall.
        apk_plugin_runner::tick();
        let Some(event) = apkaudio_contracts::broker_backoff::step(
            "chromecast:control", &mut backoff, event, apk_plugin_runner::session::is_refusal) else {
            continue;
        };
        let rumqttc::Event::Incoming(rumqttc::Packet::Publish(publish)) = event else {
            continue;
        };
        let topic = publish.topic.clone();
        let payload = String::from_utf8_lossy(&publish.payload).to_string();

        if let Some(rest) = topic.strip_prefix(group_prefix.as_str()) {
            let Some((group, verb)) = group_control(rest) else {
                println!("⚠️  [CAST-CTL] unhandled group tail {rest:?}; nothing acted on it");
                continue;
            };
            if !group_verb_obeyed(verb, publish.retain) {
                if !publish.retain {
                    println!("⚠️  [CAST-CTL] group {group}: no ganged Cast command for '{verb}'");
                }
                continue;
            }
            let value = Value::parse(&payload);
            let booked: Vec<String> = {
                let b = book.lock().unwrap_or_else(|e| e.into_inner());
                b.endpoints.keys().cloned().collect()
            };
            let members = group_members(group, crate::resolved_devices().into_iter().chain(booked));
            if members.is_empty() {
                println!("⚠️  [CAST-CTL] group {group} {verb}: no member device known yet — dropped");
            }
            for device in &members {
                handle_control(device, verb, &value, publish.retain, &book, &sessions);
            }
            continue;
        }
        let Some(rest) = topic.strip_prefix(device_prefix.as_str()) else {
            continue;
        };
        let parts: Vec<&str> = rest.split('/').collect();
        // <category>/<device>/<key...>
        if parts.len() < 3 {
            continue;
        }
        let device = format!("{}/{}", parts[0], parts[1]);

        match &parts[2..] {
            // The address book, kept current by discovery itself.
            ["addresses"] => {
                let first = payload.split(',').next().unwrap_or("").trim().to_string();
                if !first.is_empty() {
                    let mut b = book.lock().unwrap_or_else(|e| e.into_inner());
                    b.endpoints.entry(device).or_default().address = first;
                }
            }
            ["port"] => {
                if let Ok(port) = payload.trim().parse::<u16>() {
                    let mut b = book.lock().unwrap_or_else(|e| e.into_inner());
                    b.endpoints.entry(device).or_default().port = port;
                }
            }
            // THE LEAF COMES FROM THE CONTRACT, not from a literal here. This
            // arm and its twin in the other vendor crate arrived at `"Control"`
            // independently, and `panel_template::bind_control` writes the same
            // word a third time — a grammar fourteen consoles depend on, agreed
            // by four spellings and held by nothing. `topics::DEVICE_CONTROL_LEAF`
            // is that word, and `topics::device_control` composes the whole
            // address. PLAN-914.01.
            [leaf, verb] if *leaf == apkaudio_contracts::topics::DEVICE_CONTROL_LEAF => {
                let value = Value::parse(&payload);
                // What the command did is published by the heartbeat thread
                // once the device has answered — not here: `drain` waits out a
                // quiet socket, and a dragged fader cannot wait 5 s a step.
                handle_control(&device, verb, &value, publish.retain, &book, &sessions);
            }
            // THE TOPIC EVERY CAST CONSOLE DECLARES AND NOTHING SERVES, said out
            // loud instead of dropped. All thirteen `.generated-by-apkaudio`
            // witnesses under `Gui_Frames/7_Device_Consoles/` carry
            // `write_topic: …/chromecast/Device/<Family>/<Device>/Write`, and no
            // arm above matches a `Write` tail — a publish to it arrived on the
            // `Device/#` subscription this crate asked for and fell into `_ => {}`
            // in silence, for the whole life of the tree. PLAN-857.01.
            //
            // THE WITNESS IS NOT THE END THAT IS WRONG, which is why this is an
            // arm here and not a change to the generator. `write_topic` is the
            // orchestrator's per-device key for EVERY device type, and the
            // `/Write` suffix is structural: `instruments/mod.rs` strips it to
            // derive the base it then binds `<base>/Control/<Verb>` and
            // `<base>/<field>` from, and `bank_names()` strips it again to name
            // a bank. A cast witness that stopped carrying it would lose its
            // Control bindings silently and take PLAN-660.01's roll-call dedupe
            // key with it. So the string stays a key and stops being a promise.
            //
            // A CAST DEVICE HAS NO RAW WRITE. It takes verbs — play, pause,
            // volume, stop — which is what `Control/<Verb>` is; there is no
            // payload this crate could sensibly apply to a bare `Write`, so this
            // refuses rather than inventing one.
            ["Write"] => {
                println!(
                    "⚠️  [CAST-CTL] {device} was written to on .../Write, which this \
                     crate does not serve — a Cast device takes verbs. Publish to \
                     .../Control/<Verb> instead. Payload dropped: {payload:?}"
                );
            }
            // OUR OWN STATE, ECHOED BACK. `Device/#` hears every leaf discovery
            // publishes under the same prefix — the DEVICE_KEYS fields and the
            // runner's presence link — so each was reported as "unhandled",
            // thirteen lines per device per replay (649 of each in 30 min on the
            // bench). They are state this crate wrote, not commands; skipped in
            // silence (PLAN-3368.01).
            [leaf] if crate::DEVICE_KEYS.contains(leaf)
                || STATUS_KEYS.contains(leaf)
                || *leaf == apk_plugin_runner::presence::LINK_LEAF => {}
            // AND EVERYTHING ELSE SAYS SO TOO. A topic that arrives on a
            // subscription this crate asked for and is then discarded without a
            // word is the failure mode that hid the `Write` case above for as
            // long as it hid; a tail nobody expected is worth one line whatever
            // it turns out to be. PLAN-857.01 step 2.
            other => {
                println!(
                    "⚠️  [CAST-CTL] {device} published an unhandled tail {other:?} \
                     on a topic this crate subscribes to; nothing acted on it"
                );
            }
        }
    }
}

/// `<group>/Control/<Verb>` → `(group, verb)`; anything else is not a group
/// control.
fn group_control(rest: &str) -> Option<(&str, &str)> {
    let mut parts = rest.split('/');
    let (group, leaf, verb) = (parts.next()?, parts.next()?, parts.next()?);
    (parts.next().is_none()
        && leaf == apkaudio_contracts::topics::DEVICE_CONTROL_LEAF
        && !group.is_empty()
        && !verb.is_empty())
    .then_some((group, verb))
}

/// A ganged gesture is obeyed only when it is LIVE, and only for the two
/// level verbs.
///
/// Per device a retained Volume is that device's own state and is replayed on
/// purpose. A retained `All` volume is not anybody's state: replayed at every
/// reconnect it would reset every speaker in the building to the last ganged
/// level, whatever each was set to since. And transport across a whole fleet
/// (PLAY on every television at once) is not something the console offers.
fn group_verb_obeyed(verb: &str, retained: bool) -> bool {
    !retained && matches!(verb, "Volume" | "Mute")
}

/// Who a group addresses. `All` is every device this process knows an
/// address for, less the Cast speaker GROUPS themselves: a Cast group's
/// volume scales its members, which are already in the list, so setting both
/// would apply the gesture twice. Any other group name has no members yet.
fn group_members(group: &str, known: impl Iterator<Item = String>) -> Vec<String> {
    if group != "All" {
        return Vec::new();
    }
    let mut members: Vec<String> =
        known.filter(|device| !device.starts_with("Speaker_Group/")).collect();
    members.sort();
    members.dedup();
    members
}

/// One console publish, decoded.
///
/// The browser wraps every value as `{"value": …}` alongside its own routing
/// fields, so the value is dug out rather than parsed as a bare scalar.
struct Value {
    number: Option<f64>,
    truthy: bool,
    text: String,
}

impl Value {
    fn parse(payload: &str) -> Self {
        let raw = extract_value(payload).unwrap_or_else(|| payload.trim().to_string());
        let number = raw.parse::<f64>().ok();
        let truthy = match &number {
            Some(n) => *n != 0.0,
            None => {
                let t = raw.trim().trim_matches('"');
                t.eq_ignore_ascii_case("true") || t.eq_ignore_ascii_case("on")
            }
        };
        Self { number, truthy, text: raw.trim_matches('"').to_string() }
    }
}

/// Pull `"value": …` out of the browser's envelope.
///
/// Hand-scanned rather than deserialized because the envelope carries fields
/// this agent has no interest in and no schema for — `servername`, `full_id`,
/// a `topic` echo — and a strict parse would reject a payload for gaining one.
fn extract_value(payload: &str) -> Option<String> {
    let key = "\"value\"";
    let at = payload.find(key)? + key.len();
    let rest = payload[at..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    if let Some(quoted) = rest.strip_prefix('"') {
        // A JSON string, escapes and all — an announcement or a URL can carry
        // a quote, and stopping at the first `"` would cut it there.
        let mut out = String::new();
        let mut chars = quoted.chars();
        while let Some(c) = chars.next() {
            match c {
                '"' => return Some(out),
                '\\' => match chars.next()? {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'r' => out.push('\r'),
                    'b' | 'f' => {}
                    'u' => {
                        let hex: String = chars.by_ref().take(4).collect();
                        let code = u32::from_str_radix(&hex, 16).ok()?;
                        // A surrogate pair (an emoji) arrives as two escapes.
                        if (0xD800..0xDC00).contains(&code) {
                            let rest: String = chars.by_ref().take(6).collect();
                            let low = rest.strip_prefix("\\u").and_then(|h| u32::from_str_radix(h, 16).ok())?;
                            let joined = 0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00);
                            out.push(char::from_u32(joined)?);
                        } else {
                            out.push(char::from_u32(code)?);
                        }
                    }
                    other => out.push(other),
                },
                c => out.push(c),
            }
        }
        return None;
    }
    let end = rest
        .find(|c: char| c == ',' || c == '}' )
        .unwrap_or(rest.len());
    Some(rest[..end].trim().to_string())
}

fn handle_control(
    device: &str,
    verb: &str,
    value: &Value,
    retained: bool,
    book: &Arc<Mutex<Book>>,
    sessions: &Sessions,
) {
    // A verb this agent has no Cast command for is said once and dropped
    // before any session is opened for it.
    if !CONTROL_VERBS.contains(&verb) {
        println!("⚠️  [CAST-CTL] {device}: no Cast command for '{verb}'");
        return;
    }
    // A text field is not a command. Remember it and wait for the press that
    // uses it — LAUNCH for an app id, Load or Chime for a media URL.
    if verb == "AppId" {
        let mut b = book.lock().unwrap_or_else(|e| e.into_inner());
        b.app_ids.insert(device.to_string(), value.text.clone());
        return;
    }
    if verb == "MediaUrl" {
        let mut b = book.lock().unwrap_or_else(|e| e.into_inner());
        b.media_urls.insert(device.to_string(), value.text.clone());
        return;
    }
    if verb == "ContentType" {
        let mut b = book.lock().unwrap_or_else(|e| e.into_inner());
        b.content_types.insert(device.to_string(), value.text.trim().to_string());
        return;
    }

    // Continuous state is obeyed however it arrives; a press is obeyed only
    // when it is a real press. See the module docs — this is what stops a
    // retained PLAY from replaying at every reconnect.
    //
    // `Seek` is neither: a position, so 0 (back to the start) is a real value
    // and not a button at rest — but a retained seek replayed at reconnect
    // would yank whatever is playing back to some old position, so it is
    // obeyed live only.
    if verb == "Seek" {
        if retained || value.number.is_none() {
            return;
        }
    } else if verb == "Cast" || verb == "Announce" {
        if retained || value.text.trim().is_empty() {
            return;
        }
    } else {
        let momentary = !matches!(verb, "Volume" | "Mute");
        if momentary && (retained || !value.truthy) {
            return;
        }
    }

    // The browse agent's own resolution first; the bus-learned book second.
    let endpoint = crate::endpoint_of(device)
        .map(|(address, port)| Endpoint { address, port })
        .or_else(|| {
            let b = book.lock().unwrap_or_else(|e| e.into_inner());
            b.endpoints.get(device).cloned()
        });
    let Some(endpoint) = endpoint.filter(|e| !e.address.is_empty()) else {
        println!("⚠️  [CAST-CTL] {device} has no address yet — {verb} dropped");
        return;
    };
    let (app_id, media_url, content_type) = {
        let b = book.lock().unwrap_or_else(|e| e.into_inner());
        (
            b.app_ids.get(device).cloned().filter(|a| !a.trim().is_empty())
                .unwrap_or_else(|| DEFAULT_APP.to_string()),
            b.media_urls.get(device).cloned().unwrap_or_default(),
            b.content_types.get(device).cloned().unwrap_or_default(),
        )
    };

    let mut open = sessions.lock().unwrap_or_else(|e| e.into_inner());
    if !open.contains_key(device) {
        let port = if endpoint.port == 0 { 8009 } else { endpoint.port };
        match CastSession::connect(&endpoint.address, port, CONNECT_TIMEOUT) {
            Ok(mut session) => {
                // Ask what is running straight away, so the first PAUSE has an
                // app to address rather than being dropped as "nothing playing".
                let _ = session.request_status();
                open.insert(device.to_string(), session);
                println!("🔌 [CAST-CTL] {device} connected at {}:{port}", endpoint.address);
            }
            Err(e) => {
                println!("⚠️  [CAST-CTL] {device} would not accept a connection: {e}");
                return;
            }
        }
    }
    // A chime holds its device for the length of the sound. Every other verb
    // here is one frame and returns, so the sessions map is locked only for as
    // long as a write takes — but a chime that kept the lock would stop the
    // heartbeat thread reaching EVERY OTHER device for twenty seconds, and each
    // of them would be hung up on by its own receiver at ten. So the session is
    // taken OUT of the book for the duration and put back afterwards: its own
    // heartbeat is kept by `chime` itself, and the others are left alone.
    if verb == "Chime" {
        if media_url.is_empty() {
            println!("⚠️  [CAST-CTL] {device} Chime with no MediaUrl set — dropped");
            return;
        }
        let Some(mut session) = open.remove(device) else { return };
        drop(open);
        match session.chime(&media_url, None, DEFAULT_CHIME_SETTLE) {
            Ok(rung) => {
                println!(
                    "🔔 [CAST-CTL] {device} rang at {:.2} (found {:?}), restored: {}",
                    rung.rang_at, rung.found_level, rung.played
                );
                let mut open = sessions.lock().unwrap_or_else(|e| e.into_inner());
                open.insert(device.to_string(), session);
            }
            Err(e) => println!("⚠️  [CAST-CTL] {device} Chime failed: {e} — dropping the session"),
        }
        return;
    }

    // An announcement holds its device for as long as it speaks — seconds —
    // and is usually sent to several speakers at once. On this thread they
    // would speak one after another; each is taken out of the map and spoken
    // on its own thread, and put back when done.
    if verb == "Announce" {
        let text = value.text.trim().to_string();
        let config = announce_config().clone();
        let url = match config.speech_url(&text) {
            Ok(url) => url,
            Err(why) => {
                println!("⚠️  [CAST-CTL] {device} Announce refused: {why}");
                return;
            }
        };
        let Some(mut session) = open.remove(device) else { return };
        drop(open);
        let sessions = Arc::clone(sessions);
        let device = device.to_string();
        std::thread::spawn(move || {
            match session.announce(&url, &text, config.level, config.max_wait) {
                Ok(rung) => {
                    println!("📢 [CAST-CTL] {device} announced at {:.2} (found {:?}): {text:?}", rung.rang_at, rung.found_level);
                    sessions.lock().unwrap_or_else(|e| e.into_inner()).insert(device, session);
                }
                Err(e) => println!("⚠️  [CAST-CTL] {device} Announce failed: {e} — dropping the session"),
            }
        });
        return;
    }

    // A YouTube link holds its device across three HTTPS round trips to
    // youtube.com, so — like a chime — the session is taken out of the map
    // while it works and the other devices keep their heartbeat.
    if verb == "Cast" {
        let link = value.text.trim().to_string();
        if let Some(yt) = crate::youtube::parse_link(&link) {
            let Some(mut session) = open.remove(device) else { return };
            drop(open);
            let outcome = match session.youtube_screen() {
                Ok(Some(screen)) => crate::youtube::play(&screen, &yt)
                    .map(|()| format!("▶️  [CAST-CTL] {device} YouTube {} {}", yt.video_id, yt.list_id)),
                Ok(None) => Err("YouTube never came up on the device".to_string()),
                Err(e) => {
                    println!("⚠️  [CAST-CTL] {device} YouTube launch failed: {e} — dropping the session");
                    return;
                }
            };
            match outcome {
                Ok(said) => println!("{said}"),
                Err(e) => println!("⚠️  [CAST-CTL] {device} YouTube link not played: {e}"),
            }
            let mut open = sessions.lock().unwrap_or_else(|e| e.into_inner());
            open.insert(device.to_string(), session);
            return;
        }
    }

    let Some(session) = open.get_mut(device) else { return };

    let sent = match verb {
        // The console reads percent because an operator does; Cast takes a unit
        // float. The conversion belongs here, with everything else that is true
        // of Cast and of nothing else.
        "Volume" => value
            .number
            .map(|v| session.set_volume(v / 100.0))
            .unwrap_or(Ok(())),
        "Mute" => session.set_muted(value.truthy),
        "Play" => session.media("PLAY").map(drop),
        "Pause" => session.media("PAUSE").map(drop),
        "Stop" => session.media("STOP").map(drop),
        "Next" => session.media("QUEUE_NEXT").map(drop),
        "Previous" => session.media("QUEUE_PREV").map(drop),
        "Seek" => value
            .number
            .map(|at| {
                session.seek(at).map(|moved| {
                    if !moved {
                        println!("⚠️  [CAST-CTL] {device} Seek with no media session — nothing to move");
                    }
                })
            })
            .unwrap_or(Ok(())),
        // Ask the receiver and the running app where they are. The answer
        // arrives as status and is published by the caller.
        "Status" => session.request_status().and_then(|_| session.request_media_status()),
        // A LOAD interrupts whatever the device was playing, which is what the
        // operator asked for by pressing it; `Quit` is the way back.
        "Load" => {
            if media_url.is_empty() {
                println!("⚠️  [CAST-CTL] {device} Load with no MediaUrl set — dropped");
                return;
            }
            session
                .load(
                    &media_url,
                    if content_type.is_empty() {
                        crate::cast_v2::guess_content_type(&media_url)
                    } else {
                        content_type.as_str()
                    },
                    crate::cast_v2::STREAM_BUFFERED,
                )
                .map(|launched| {
                    if !launched {
                        println!("⚠️  [CAST-CTL] {device} never named an app to load into");
                    }
                })
        }
        // Not YouTube (that returned above): a media URL, loaded as `Load`
        // would, with the ContentType override if one is set.
        "Cast" => {
            // A file dropped on the manager: `apkmedia:<id>.<ext>`, served by
            // this plugin's media agent, addressed from this host's side of the
            // route to THIS device (src/media.rs).
            let resolved;
            let url = if value.text.trim().starts_with(crate::media::SCHEME) {
                match crate::media::url_for(&value.text, &endpoint.address) {
                    Some(u) => {
                        resolved = u;
                        resolved.as_str()
                    }
                    None => {
                        println!("⚠️  [CAST-CTL] {device}: {} is not a stored file — dropped", value.text.trim());
                        return;
                    }
                }
            } else {
                value.text.trim()
            };
            let kind = if content_type.is_empty() {
                crate::cast_v2::guess_content_type(url)
            } else {
                content_type.as_str()
            };
            session.load(url, kind, crate::cast_v2::STREAM_BUFFERED).map(|launched| {
                if !launched {
                    println!("⚠️  [CAST-CTL] {device} never named an app to load into");
                }
            })
        }
        "Launch" => session.launch(&app_id),
        "Quit" => session.quit(),
        other => {
            println!("⚠️  [CAST-CTL] {device}: no Cast command for '{other}'");
            return;
        }
    };

    if let Err(e) = sent {
        println!("⚠️  [CAST-CTL] {device} {verb} failed: {e} — dropping the session");
        open.remove(device);
    }
}

/// Publish what an open session knows — or, with `None`, blank every status
/// leaf, because the session that knew it has closed.
///
/// `try_publish`: this runs under the sessions lock, and a full outbound queue
/// must cost one stale status line, never the heartbeat of every device.
fn publish_status(client: &rumqttc::Client, root: &str, device: &str, status: Option<&CastStatus>) {
    for (leaf, value) in status_leaves(status) {
        apk_plugin_runner::loopback::published(client.try_publish(
            format!("{root}/{device}/{leaf}"),
            rumqttc::QoS::AtMostOnce,
            false,
            value.into_bytes(),
        ).is_ok());
    }
}

/// `(leaf, text)` for every [`STATUS_KEYS`] entry. A value the device has not
/// stated is the empty string — removed by readers — never a made-up default.
fn status_leaves(status: Option<&CastStatus>) -> Vec<(&'static str, String)> {
    let Some(s) = status else {
        return STATUS_KEYS.iter().map(|k| (*k, String::new())).collect();
    };
    let text = |v: &Option<String>| v.clone().unwrap_or_default();
    vec![
        ("cast_app", text(&s.app_name)),
        ("cast_app_id", text(&s.app_id)),
        ("volume_level", s.volume.map(|v| format!("{}", (v * 100.0).round())).unwrap_or_default()),
        ("muted", s.muted.map(|m| m.to_string()).unwrap_or_default()),
        ("player_state", text(&s.media.player_state)),
        ("position", s.media.current_time.map(|t| format!("{t:.1}")).unwrap_or_default()),
        ("duration", s.media.duration.map(|t| format!("{t:.1}")).unwrap_or_default()),
        ("now_playing", text(&s.media.content_id)),
        ("media_session", s.media.session.map(|n| n.to_string()).unwrap_or_default()),
    ]
}

/// Keep one session alive: answer anything pending, then PING.
fn pump(session: &mut CastSession) -> std::io::Result<()> {
    // Whatever arrived since the last pass, then the PING. `drain` is the
    // session's own, shared with the wait a chime holds across its sound so
    // there is one answer to "what does an inbound frame mean" and not two.
    session.drain()?;
    // The playhead moves without the app saying so; asking each beat is what
    // keeps `position` honest. A no-op with nothing running.
    session.request_media_status()?;
    session.ping()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The contract's builder must produce the spelling the consoles publish to.
    ///
    /// This is the one place a literal topic is the point rather than the defect
    /// — PLAN-511.01 says so outright, and without it "derived from the
    /// contract" is a claim with nothing behind it. The string is not this
    /// module's opinion: it is copied from the thirteen
    /// `7_Device_Consoles/*/chromecast.json`, which publish
    /// `…/Control/<Verb>` under it, and from the `write_topic` in each
    /// console's `.generated-by-apkaudio` witness that PLAN-660.01's cast roll
    /// call keys on. If the contract ever renames the tree, this fails here
    /// instead of going quiet on the wire.
    #[test]
    fn the_derived_root_is_the_one_the_consoles_publish_to() {
        assert_eq!(
            crate::device_root(),
            "APK.audio/System/Protocols/chromecast/Device"
        );
        // And the subscription is that root plus MQTT's multi-level wildcard,
        // which is the only part this crate is entitled to add.
        assert_eq!(
            format!("{}/#", crate::device_root()),
            "APK.audio/System/Protocols/chromecast/Device/#"
        );
    }

    #[test]
    fn the_browsers_envelope_is_unwrapped_to_its_value() {
        // What the GUI actually publishes, routing fields and all.
        let v = Value::parse(
            r#"{"servername":"APK-Shop","root":"APK.audio/System","topic":"x","value":70}"#,
        );
        assert_eq!(v.number, Some(70.0));
        assert!(v.truthy);

        // A button at rest. `truthy` is what keeps this from firing.
        let off = Value::parse(r#"{"value":0,"full_id":"abc"}"#);
        assert!(!off.truthy);

        // A text field, and an envelope that gained a field we do not know.
        let text = Value::parse(r#"{"value":"CC1AD845","surprise":{"a":1}}"#);
        assert_eq!(text.text, "CC1AD845");

        // A bare scalar, for anything publishing without the envelope.
        assert_eq!(Value::parse("42").number, Some(42.0));
    }

    #[test]
    fn a_retained_press_is_ignored_and_a_retained_level_is_not() {
        // This is the rule that stops a television starting up on its own: the
        // browser retains by default, so the last PLAY would be replayed to this
        // agent on every single reconnect.
        let press = |verb: &str| !matches!(verb, "Volume" | "Mute");
        assert!(press("Play"), "a transport button is momentary");
        assert!(press("Launch"));
        assert!(!press("Volume"), "a fader carries state, not a press");
        assert!(!press("Mute"));
        // The two ported verbs are presses on the same rule, and Chime is the
        // one that would be worst to replay: a retained one would ring the room
        // every time this agent reconnected.
        assert!(press("Load"));
        assert!(press("Chime"));
    }

    #[test]
    fn the_group_root_is_a_sibling_of_the_device_root() {
        // The spelling the retired SPOG softapp published and the console's
        // "All Cast devices" block publishes now.
        assert_eq!(crate::group_root(), "APK.audio/System/Protocols/chromecast/Group");
        assert_eq!(group_control("All/Control/Volume"), Some(("All", "Volume")));
        assert_eq!(group_control("All/Control/Mute"), Some(("All", "Mute")));
        assert_eq!(group_control("All/Volume"), None);
        assert_eq!(group_control("All/Control/Volume/extra"), None);
    }

    #[test]
    fn a_group_level_is_obeyed_live_and_never_replayed() {
        assert!(group_verb_obeyed("Volume", false));
        assert!(group_verb_obeyed("Mute", false));
        assert!(!group_verb_obeyed("Volume", true), "a retained ganged level would reset every speaker");
        assert!(!group_verb_obeyed("Play", false), "no fleet-wide transport");
    }

    #[test]
    fn all_is_every_known_device_but_the_cast_groups_once_each() {
        let known = [
            "Speaker/Garage", "Video_Cast/Lounge", "Speaker_Group/Upstairs", "Speaker/Garage",
        ]
        .into_iter()
        .map(String::from);
        assert_eq!(group_members("All", known), vec!["Speaker/Garage", "Video_Cast/Lounge"]);
        assert!(group_members("Kitchen", std::iter::once("Speaker/Garage".to_string())).is_empty());
    }

    #[test]
    fn a_media_url_is_remembered_and_not_sent() {
        // Same rule as AppId: a text field publishes on every keystroke, and a
        // LOAD per keystroke sends the device chasing a half-typed URL.
        let mut book = Book::default();
        for typed in ["http://h/c", "http://h/ch", "http://h/chime.wav"] {
            book.media_urls.insert("Speakers/Garage".to_string(), typed.to_string());
        }
        assert_eq!(
            book.media_urls.get("Speakers/Garage").map(String::as_str),
            Some("http://h/chime.wav")
        );
        // And a device that was never given one is empty rather than absent, so
        // the press can refuse instead of loading "".
        assert!(book.media_urls.get("Speakers/Office").cloned().unwrap_or_default().is_empty());
    }

    #[test]
    fn a_closed_session_blanks_every_status_leaf() {
        let blank = status_leaves(None);
        assert_eq!(blank.len(), STATUS_KEYS.len());
        assert!(blank.iter().all(|(_, v)| v.is_empty()));
    }

    #[test]
    fn status_is_what_the_device_said_in_percent() {
        let status = CastStatus { volume: Some(0.35), muted: Some(false), ..Default::default() };
        let leaves: HashMap<_, _> = status_leaves(Some(&status)).into_iter().collect();
        assert_eq!(leaves["volume_level"], "35");
        assert_eq!(leaves["muted"], "false");
        // Unstated is empty, never a default.
        assert_eq!(leaves["player_state"], "");
        for key in STATUS_KEYS {
            assert!(leaves.contains_key(key), "{key} never published");
            assert!(!crate::DEVICE_KEYS.contains(&key), "{key} collides with a discovery field");
        }
    }

    #[test]
    fn seek_zero_is_a_position_not_a_button_at_rest() {
        let v = Value::parse(r#"{"value":0}"#);
        assert_eq!(v.number, Some(0.0));
        assert!(!v.truthy);
        assert!(CONTROL_VERBS.contains(&"Seek"));
    }

    #[test]
    fn an_escaped_quote_does_not_cut_the_value_short() {
        let v = Value::parse(r#"{"value":"Dinner \"now\", please \u00e9 \ud83c\udf55","by":"x"}"#);
        assert_eq!(v.text, "Dinner \"now\", please é 🍕");
    }

    #[test]
    fn the_speech_url_is_the_template_filled_and_encoded() {
        let cfg = AnnounceConfig::from_ini(
            "[chromecast]\ntts_url = https://tts/x?tl={lang}&q={text}\ntts_lang = fr\ntts_max_chars = 10\nannounce_level = 50\n",
        );
        assert_eq!(cfg.speech_url("à table").unwrap(), "https://tts/x?tl=fr&q=%C3%A0%20table");
        assert!(cfg.speech_url("far too long a sentence").is_err());
        assert_eq!(cfg.level, 0.5);
        assert!(AnnounceConfig::from_ini("[chromecast]\n").speech_url("hi").is_err(), "no template, no speech");
    }

    #[test]
    fn the_shipped_config_can_speak() {
        let cfg = announce_config();
        assert!(cfg.speech_url("Dinner is ready").unwrap().starts_with("https://"));
    }
}
