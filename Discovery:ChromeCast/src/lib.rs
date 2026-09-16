// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! `apkaudio-chromecast` — Google Cast device **discovery**.
//!
//! Browses `_googlecast._tcp` and publishes one retained topic tree per device,
//! with the mDNS TXT record decoded into named properties rather than left as an
//! opaque `k=v | k=v` blob.
//!
//! # Scope: discovery, and now control
//!
//! Discovery is the cheap half: passive, needs no pairing, and cannot disturb a
//! device someone is listening to. It answers *what Cast hardware is on this
//! network, and what can it do?* — and for a long time that was the whole of
//! this agent, deliberately.
//!
//! It is no longer enough, because every discovered device now gets a console,
//! and a console whose fader moves nothing is worse than no console: it reports
//! a state it is not in a position to know. So the control half is here too, in
//! its own modules — [`cast_v2`] for the protocol (a TLS socket to port 8009, a
//! constant heartbeat, and protobuf multiplexed over virtual channels), and
//! [`control`] for the bridge from the console's topics to a live session.
//!
//! The two stay apart because they fail differently, and because the browse
//! loop must keep working whatever control is doing: a television that refuses
//! a connection is not a reason for the Discovered tab to lose a row.
//!
//! # Why not just read the DNS-SD agent's output?
//!
//! `apkaudio-dnssd` already sees these devices — it browses every service type —
//! but it publishes the TXT record verbatim, because it cannot know what any
//! given service's keys mean. Cast TXT keys are well defined, so this agent
//! turns them into columns you can sort a table by: friendly name, model,
//! capabilities, status. That is the difference between "42 services found" and
//! "a Nest Mini in the garage that is audio-out only and currently idle".
//!
//! # THERE IS A SECOND CHROMECAST IMPLEMENTATION, AND THIS CRATE OWNS CONTROL
//!
//! `Vendors/Google/Chromecast` (crate `apkaudio-google-cast`) is the larger one
//! — 2,055 lines with 16 tests against this crate's 1,174 — and it is research.
//! **This crate is the owner of Cast control, and the ruling is PLAN-661.01's.**
//! It was taken on measurement, not preference:
//!
//! - `Core/orchestrator/src/workers/discovery.rs:12,17` spawns this crate's two
//!   agents. Nothing anywhere launches `cast-agent`; that binary has no caller.
//! - This crate is a workspace member (`APK:BareMetal/Cargo.toml:149`) and an
//!   orchestrator dependency. The other crate is its own workspace island.
//! - Thirteen `7_Device_Consoles/*/chromecast.json` publish onto
//!   `…/Device/<category>/<device>/Control/<Verb>`, which [`control`] serves.
//!   **Nothing in this repository publishes or subscribes to
//!   `APK.audio/System/Vendors/Google/Chromecast/…` except that crate's own
//!   never-launched agent — the tree has no second subscriber, it has a first
//!   one and an orphan.**
//! - `System/Protocols/{proto}/…` is the root the CONTRACT declares
//!   (`contracts/src/topics/tree.ts:369`, and `topics::protocols` here). The
//!   word `Vendors` appears nowhere in `contracts/src/`.
//!
//! So a verb belongs here — and as of PLAN-1043.01 every verb is. `LOAD` and
//! `chime` were the two this crate was missing; they are now
//! [`cast_v2::CastSession::load`] and [`cast_v2::CastSession::chime`], written
//! onto this crate's own hand-rolled Cast V2 path rather than moved across,
//! because the `rust_cast` dependency the research crate carries is exactly what
//! this one does not have and must not take on. [`control`] already had the
//! `Quit` the other crate lacks, so the receiver a `LOAD` opens here can be
//! closed — which is the asymmetry the ruling removes on its own.
//!
//! PLAN-658.01 and PLAN-659.01 were named here as holding the port. Neither did
//! it: 658.01 diagnosed a host firewall dropping the device's fetch, 659.01
//! found there was no sound on the bench to ring. Both closed, and for nine days
//! this header pointed at them anyway.
//!
//! The two crates deferred this decision to PLAN-133.01 and PLAN-142.02 for
//! eleven days. **Both plans have been closed and swept off disk** — 133.01
//! `DONE-` on 2026-08-31, 142.02 pruned on 2026-08-30 — so the contention that
//! was said to block the choice had already dissolved and nobody repointed the
//! deferral. PLAN-661.01.

pub mod cast_v2;
pub mod control;

pub use control::run_control_agent;

use mdns_sd::{ServiceDaemon, ServiceEvent};
use apkaudio_contracts::device_publish::{Register, Sighting};
use apkaudio_contracts::device_record::DeviceRecordStatus;
use apkaudio_contracts::presence;
use apkaudio_contracts::topics::{self, sanitize_segment};

/// The one service type Cast hardware advertises.
const CAST_SERVICE: &str = "_googlecast._tcp.local.";

/// The protocol segment this agent files itself under.
const PROTO: &str = "chromecast";

/// `APK.audio/System/Protocols/chromecast/Device` — the root the browse half
/// publishes under and the control half subscribes to.
///
/// **Derived, never typed.** `apkaudio_contracts::topics::protocols` owns the
/// `System/Protocols/{proto}/{...path}` shape and is the only thing entitled to
/// know it; this crate spelled it out at four sites, which is four chances for
/// a rename of the tree to leave the browser publishing where the controller is
/// not listening. Guideline T2 — PLAN-511.01 counts the Rust files that still
/// do it by hand, and this crate is no longer two of them.
///
/// The builder returns `Result` because a caller can hand it a segment with a
/// `/` in it. These two are literals of this crate, so the refusal is
/// unreachable; it is unwrapped at startup rather than threaded through every
/// publish, and a panic here would mean the contract's segment rule changed
/// under a constant, which is a build-time fact and not a runtime one.
fn device_root() -> String {
    topics::protocols(PROTO, &["Device"])
        .expect("`chromecast` and `Device` are plain segments the contract cannot refuse")
}

/// Retained attribute keys published per device. The Discovered-tab builder
/// renders these as columns, so order here is the natural column order.
const DEVICE_KEYS: [&str; 15] = [
    "friendly_name",
    "model",
    "device_type",
    "capabilities",
    "addresses",
    // Who built the hardware, from the OUI inside the SLAAC address. `model`
    // is what the device calls itself ("Chromecast Audio"); this is who holds
    // the IEEE block, which is how a JBL or Sony Cast speaker gives itself away.
    // The address `vendor` was read out of — the evidence for the name.
    "mac",
    "vendor",
    "port",
    "hostname",
    "cast_id",
    "protocol_version",
    "status_text",
    "status",
    // `-1` while the device is advertising — see
    // `apkaudio_contracts::presence`.
    "last_online",
    "online_since",
];


/// Decode the Cast `ca` capability bitmask into human-readable flags.
///
/// Only the low bits are publicly documented and stable; higher bits vary by
/// firmware and are not guessed at here. The raw value is always published
/// alongside so nothing is lost to this interpretation — a wrong guess dressed
/// as a fact would be worse than an undecoded number.
fn decode_capabilities(ca: u64) -> String {
    const FLAGS: [(u64, &str); 6] = [
        (1 << 0, "video_out"),
        (1 << 1, "video_in"),
        (1 << 2, "audio_out"),
        (1 << 3, "audio_in"),
        (1 << 4, "dev_mode"),
        (1 << 5, "multizone_group"),
    ];
    let mut out: Vec<&str> = FLAGS
        .iter()
        .filter(|(bit, _)| ca & bit != 0)
        .map(|(_, name)| *name)
        .collect();
    if out.is_empty() {
        return format!("raw:{ca}");
    }
    // Keep the raw value visible: the decoded flags are a subset of the truth.
    out.push("…");
    format!("{} (raw:{})", out.join(", "), ca)
}

/// Classify a device from its model string, for grouping in the UI.
///
/// Model (`md`) is a free-text marketing name, so this is a best-effort bucket,
/// not an identity. Anything unrecognised lands in "Cast Device" rather than
/// being forced into a category it may not belong to.
fn categorise(model: &str, capabilities: u64) -> &'static str {
    let m = model.to_ascii_lowercase();
    if m.contains("group") {
        return "Speaker Group";
    }
    if m.contains("nest hub") || m.contains("home hub") {
        return "Smart Display";
    }
    // "Chromecast Audio" is an audio-only puck — it must be tested BEFORE the
    // generic "chromecast" match, or the substring wins and a speaker is filed
    // under video. Real device on this bench; caught by category review.
    if m.contains("chromecast audio") {
        return "Speaker";
    }
    if m.contains("chromecast") || m.contains("android tv") || m.contains("google tv") {
        return "Video Cast";
    }
    if m.contains("nest mini") || m.contains("home mini") || m.contains("nest audio") || m.contains("google home") {
        return "Speaker";
    }
    // Fall back to the capability bits: audio-out without video-out is a speaker.
    let video_out = capabilities & 1 != 0;
    let audio_out = capabilities & 4 != 0;
    match (video_out, audio_out) {
        (true, _) => "Video Cast",
        (false, true) => "Speaker",
        _ => "Cast Device",
    }
}

/// Every category this agent can file a device under.
///
/// Needed because a device's category is derived, not intrinsic: improve
/// `categorise()` and a device MOVES. Its old retained topics must be cleared or
/// it appears twice — which is exactly what happened when "Chromecast Audio" was
/// reclassified from Video Cast to Speaker.
const ALL_CATEGORIES: [&str; 5] = [
    "Speaker",
    "Video_Cast",
    "Smart_Display",
    "Speaker_Group",
    "Cast_Device",
];

/// Clear this device's retained topics under every category except `keep`.
///
/// Retained state is the database, so a stale entry is indistinguishable from a
/// live one to anything reading the bus. Publishing an empty retained payload is
/// the only way to delete.
fn clear_other_categories(
    client: &rumqttc::Client,
    device_seg: &str,
    keep: Option<&str>,
) {
    let root = device_root();
    for category in ALL_CATEGORIES {
        if Some(category) == keep {
            continue;
        }
        let prefix = format!("{root}/{category}/{device_seg}");
        for key in DEVICE_KEYS {
            let _ = client.publish(
                format!("{prefix}/{key}"),
                rumqttc::QoS::AtLeastOnce,
                true,
                Vec::new(),
            );
        }
    }
}

/// Blocking browse loop — run this on a dedicated thread.
///
/// Publishes retained device topics as devices resolve, and clears them (empty
/// retained payload) when a device leaves, so the Discovered tab reflects what
/// is actually present rather than everything ever seen.
pub fn run_browse_agent(mqtt_host: &str, mqtt_port: u16) {
    let mut opts = rumqttc::MqttOptions::new("apkaudio-chromecast", mqtt_host, mqtt_port);
    opts.set_keep_alive(std::time::Duration::from_secs(30));
    if let Some((username, password)) = apkaudio_contracts::broker_auth::credentials() {
        opts.set_credentials(username, password);
    }
    let (mqtt_client, mut connection) = rumqttc::Client::new(opts, 32);
    let vendors = apkaudio_maclookup::MacVendors::start();
    std::thread::spawn(move || {
        apkaudio_contracts::broker_backoff::drain(
            "chromecast",
            connection.iter(),
            |e| matches!(e, rumqttc::ConnectionError::ConnectionRefused(_)),
            |_| {},
        );
    });

    let mdns = match ServiceDaemon::new() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("❌ [CAST] could not start mDNS daemon: {e}");
            return;
        }
    };

    let receiver = match mdns.browse(CAST_SERVICE) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("❌ [CAST] could not browse {CAST_SERVICE}: {e}");
            return;
        }
    };

    println!("🚀 [CAST] browsing {CAST_SERVICE}");

    // What was last published per topic, and when each device arrived. A Cast
    // speaker re-announces every few seconds forever; without these, all
    // fifteen attributes and a log line went out each time, saying nothing new.
    // Built once: the root is a constant of the crate, not of the device.
    let root = device_root();
    let mut published: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    let mut arrived = presence::Presence::new();
    // The same devices as one document each, on the topic the NMOS bridge
    // reads. Additive to the fifteen retained fields above, which the
    // Discovered table draws and `element.rs` deliberately will not register:
    // `System/Protocols/…` is an agent root there, whatever hangs below it.
    let mut discovered = Register::new();
    // The last sighting per mDNS instance, so a removal — which carries no TXT
    // record and therefore cannot rebuild one — can still name the device it
    // has to retract.
    let mut sightings: std::collections::HashMap<String, Sighting> =
        std::collections::HashMap::new();

    while let Ok(event) = receiver.recv() {
        match event {
            ServiceEvent::ServiceResolved(info) => {
                // TXT keys are Cast-defined:
                //   fn = friendly name   md = model         id = device id
                //   ve = protocol ver    ca = capabilities  rs = status text
                let mut txt: std::collections::HashMap<String, String> =
                    std::collections::HashMap::new();
                for prop in info.get_properties().iter() {
                    txt.insert(prop.key().to_ascii_lowercase(), prop.val_str().to_string());
                }
                let get = |k: &str| txt.get(k).cloned().unwrap_or_default();

                let friendly = {
                    let f = get("fn");
                    if f.is_empty() { sanitize_segment(&info.get_fullname().to_string()) } else { f }
                };
                let model = get("md");
                let ca: u64 = get("ca").parse().unwrap_or(0);
                let category = categorise(&model, ca);

                let mut addresses: Vec<String> =
                    info.get_addresses().iter().map(|a| a.to_string()).collect();
                addresses.sort();

                let now_secs = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);

                let prefix = format!(
                    "{root}/{}/{}",
                    sanitize_segment(category),
                    sanitize_segment(&friendly)
                );

                let values = [
                    friendly.clone(),
                    if model.is_empty() { "Unknown".into() } else { model.clone() },
                    category.to_string(),
                    decode_capabilities(ca),
                    addresses.join(", "),
                    vendors
                        .mac_of_any(addresses.iter().map(String::as_str))
                        .map(|m| m.to_string())
                        .unwrap_or_else(|| "-".to_string()),
                    vendors
                        .vendor_of_any(addresses.iter().map(String::as_str))
                        .unwrap_or_else(|| "-".to_string()),
                    info.get_port().to_string(),
                    info.get_hostname().trim_end_matches('.').to_string(),
                    get("id"),
                    get("ve"),
                    { let rs = get("rs"); if rs.is_empty() { "idle".into() } else { rs } },
                    "identified".to_string(),
                    presence::ONLINE_NOW.to_string(),
                    arrived.since(&sanitize_segment(&friendly), now_secs).to_string(),
                ];

                // Drop any entry this device left under a different category
                // before publishing the current one, so recategorisation moves a
                // device rather than cloning it.
                clear_other_categories(&mqtt_client, &sanitize_segment(&friendly), Some(&sanitize_segment(category)));

                let mut wrote = 0usize;
                for (key, value) in DEVICE_KEYS.iter().zip(values) {
                    let topic = format!("{prefix}/{key}");
                    if published.get(&topic).is_some_and(|prev| *prev == value) {
                        continue;
                    }
                    published.insert(topic.clone(), value.clone());
                    wrote += 1;
                    let _ = mqtt_client.publish(
                        topic,
                        rumqttc::QoS::AtLeastOnce,
                        true,
                        value.into_bytes(),
                    );
                }

                // And the same device as a DeviceRecord.
                //
                // IDENTITY IS THE CAST `id`, WHICH IS THE DEVICE'S OWN UUID —
                // not the friendly name, which a person renames, and not the
                // address, which DHCP moves. The category above is derived and
                // this agent already knows it can be wrong (see `categorise`),
                // so it must not reach identity either: recategorising a
                // speaker must move one row, not mint a second device.
                let instance =
                    sanitize_segment(info.get_fullname().trim_end_matches(CAST_SERVICE));
                let mut sighting = Sighting::new(
                    "chromecast",
                    addresses.first().map(String::as_str).unwrap_or(&instance),
                )
                .class(category)
                .made_by(
                    &vendors
                        .vendor_of_any(addresses.iter().map(String::as_str))
                        .unwrap_or_else(|| "Google".to_string()),
                    if model.is_empty() { "Unknown" } else { &model },
                )
                .notes(&friendly)
                .status(DeviceRecordStatus::Identified);
                let cast_id = get("id");
                if !cast_id.is_empty() {
                    sighting = sighting.serial(&cast_id);
                }
                let version = get("ve");
                if !version.is_empty() {
                    sighting = sighting.firmware(&version);
                }
                match discovered.observe(&sighting, now_secs as i64 * 1_000) {
                    Ok(Some(publication)) => {
                        let _ = mqtt_client.publish(
                            publication.topic,
                            rumqttc::QoS::AtLeastOnce,
                            true,
                            publication.payload.into_bytes(),
                        );
                    }
                    Ok(None) => {}
                    Err(e) => {
                        eprintln!("   ⚠️  [CAST] {friendly} not published as a DeviceRecord: {e}")
                    }
                }
                sightings.insert(instance, sighting);

                // Only when it is news — a speaker re-announcing is not an
                // event, and this bench has six of them doing it all day.
                if wrote > 0 {
                    println!(
                        "   ✅ [CAST] {} — {} ({}) @ {}:{}",
                        friendly,
                        if model.is_empty() { "unknown model" } else { &model },
                        category,
                        addresses.first().map(String::as_str).unwrap_or("?"),
                        info.get_port()
                    );
                }
            }
            ServiceEvent::ServiceRemoved(_stype, fullname) => {
                // A removal event does not carry the TXT record, so the category
                // it was filed under is unknown here. Clear the name under every
                // category rather than leave a ghost in whichever one it used.
                let instance = sanitize_segment(fullname.trim_end_matches(CAST_SERVICE));
                println!("   👋 [CAST] removed {fullname}");
                // keep = None: clear it everywhere.
                clear_other_categories(&mqtt_client, &instance, None);
                // Forget both, so a device that comes back is published in full
                // and starts a NEW spell rather than resuming the old one.
                published.retain(|topic, _| !topic.contains(&format!("/{instance}/")));
                arrived.forget(&instance);
                // And clear the device's DeviceRecord. The stored sighting is
                // the only way back to its `deviceId` from here — the removal
                // event carries no TXT record, so the Cast `id` that identity
                // was derived from is not in this message.
                if let Some(gone) = sightings.remove(&instance) {
                    match discovered.retract(&gone) {
                        Ok(Some(publication)) => {
                            let _ = mqtt_client.publish(
                                publication.topic,
                                rumqttc::QoS::AtLeastOnce,
                                true,
                                Vec::new(),
                            );
                        }
                        Ok(None) => {}
                        Err(e) => eprintln!(
                            "   ⚠️  [CAST] DeviceRecord for {instance} not retracted: {e}"
                        ),
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capabilities_decode_known_bits() {
        assert!(decode_capabilities(4).starts_with("audio_out"));
        assert!(decode_capabilities(5).contains("video_out"));
        assert!(decode_capabilities(5).contains("audio_out"));
    }

    /// The raw value must survive decoding — the flag list is a subset of the
    /// truth, and a real device on this bench reports ca=198660.
    #[test]
    fn capabilities_always_keep_the_raw_value() {
        assert!(decode_capabilities(198660).contains("raw:198660"));
        assert!(decode_capabilities(0).contains("raw:0"));
    }

    #[test]
    fn categorise_prefers_model_then_falls_back_to_capabilities() {
        assert_eq!(categorise("Google Nest Mini", 4), "Speaker");
        assert_eq!(categorise("Chromecast Ultra", 5), "Video Cast");
        // Substring order matters: "Chromecast Audio" must not match the
        // generic "chromecast" -> Video Cast rule.
        assert_eq!(categorise("Chromecast Audio", 4), "Speaker");
        assert_eq!(categorise("Nest Hub Max", 5), "Smart Display");
        assert_eq!(categorise("Google Cast Group", 4), "Speaker Group");
        // Unknown model, audio-only bits -> Speaker via capabilities.
        assert_eq!(categorise("", 4), "Speaker");
        // Unknown model, no useful bits -> not forced into a category.
        assert_eq!(categorise("", 0), "Cast Device");
    }

    #[test]
    fn sanitize_segment_neutralises_topic_metacharacters() {
        assert_eq!(sanitize_segment("Garage speaker"), "Garage_speaker");
        assert_eq!(sanitize_segment("a/b+c#d"), "a_b_c_d");
    }
}

/// This crate's own self test — what it can prove about itself with nothing
/// plugged in. Reached from the bus through `outgoing/selftest_run`; see
/// `apkaudio_contracts::self_test` for the two inputs and the withdrawal the
/// first of them performs. PLAN-459.01.
pub mod self_test;
