// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! `apkaudio-chromecast` — Google Cast device **discovery**.
//!
//! Browses `_googlecast._tcp` and publishes one topic tree per device —
//! unretained, restated every 30 s (`RESTATE`) —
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
//! # ONE CAST V2 IMPLEMENTATION, AND THIS CRATE OWNS CONTROL
//!
//! There used to be a second one: `SRC/Chromecast` (crate
//! `apkaudio-google-cast`), built on `rust_cast`, with its own `_googlecast`
//! browser, its own rumqttc sessions and a hand-typed second topic tree
//! (`APK.audio/System/Vendors/Google/Chromecast/…`) that nothing but its own
//! never-launched `cast-agent` read or wrote. It was retired on 2026-10-30
//! (architecture audit, "two Cast V2 stacks") — REVERSIBLY: it is whole in this
//! repository's history at `ce90ef8`, and
//! `git checkout ce90ef8 -- SRC/Chromecast` puts it back.
//! **This crate is the owner of Cast control, and the ruling is PLAN-661.01's.**
//! It was taken on measurement, not preference:
//!
//! - `src/bin/apk-chromecast.rs` runs this crate's two agents under
//!   `apk-plugin-runner` as the container `Plugin-CHROMECAST` (PLAN-3316.01).
//! - This crate is a member of the plugin workspace
//!   (`PODS/POD.THICK/DISCOVERY.Engine/SRC/Cargo.toml`).
//! - The device consoles publish onto
//!   `…/Device/<category>/<device>/Control/<Verb>`, which [`control`] serves.
//! - `System/Protocols/{proto}/…` is the root the CONTRACT declares
//!   (`contracts/src/topics/tree.ts`, and `topics::protocols` here). The
//!   word `Vendors` appears nowhere in `contracts/src/`.
//!
//! So a verb belongs here — and as of PLAN-1043.01 every verb is. `LOAD` and
//! `chime` were the two this crate was missing; they are now
//! [`cast_v2::CastSession::load`] and [`cast_v2::CastSession::chime`], written
//! onto this crate's own hand-rolled Cast V2 path rather than moved across,
//! because the `rust_cast` dependency the research crate carried is exactly what
//! this one does not have and must not take on. [`control`] already had the
//! `Quit` the other crate lacked, so the receiver a `LOAD` opens here can be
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
pub mod youtube;
pub mod media;

pub use control::run_control_agent;
pub use media::run_media_agent;

use mdns_sd::{ServiceDaemon, ServiceEvent};
use apkaudio_contracts::device_publish::Sighting;
use apkaudio_contracts::device_record::DeviceRecordStatus;
use apkaudio_contracts::presence;
use apkaudio_contracts::topics::{self, sanitize_segment};

/// The service type Cast hardware advertises, and mDNS's own domain — the
/// defaults when config.ini's `service_type` / `domain` are absent or empty.
const DEFAULT_SERVICE_TYPE: &str = "_googlecast._tcp";
const DEFAULT_DOMAIN: &str = "local.";

/// The fully qualified type to browse — `service_type` + `.` + `domain` from
/// `[chromecast]` — e.g. `_googlecast._tcp.local.`. mdns-sd browses only
/// `local.`; another domain is refused at browse time and said (`fatal`), the
/// truth about a domain mDNS cannot reach.
pub(crate) fn browse_service_from(config_ini: &str) -> String {
    let config = apk_plugin_runner::ini_to_json(config_ini);
    let section = config
        .as_object()
        .and_then(|o| o.iter().find(|(name, _)| name.eq_ignore_ascii_case(PROTO)).map(|(_, v)| v.clone()));
    let get = |key: &str| {
        section
            .as_ref()
            .and_then(|s| s.get(key))
            .and_then(|v| v.as_str())
            .map(|v| v.trim().trim_matches('.').to_string())
            .filter(|v| !v.is_empty())
    };
    let service_type = get("service_type").unwrap_or_else(|| DEFAULT_SERVICE_TYPE.to_string());
    let domain = get("domain").unwrap_or_else(|| DEFAULT_DOMAIN.trim_matches('.').to_string());
    format!("{service_type}.{domain}.")
}

fn browse_service() -> String {
    browse_service_from(include_str!("../config.ini"))
}

/// The protocol segment this agent files itself under.
pub(crate) const PROTO: &str = "chromecast";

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

/// `…/Protocols/chromecast/Group` — where a ganged control addresses many
/// devices at once (`Group/All/Control/<Verb>`, LOOSE-device-panel-gaps).
/// Built by the same contract call as [`device_root`], so the two roots are
/// siblings by construction.
fn group_root() -> String {
    topics::protocols(PROTO, &["Group"])
        .expect("`chromecast` and `Group` are plain segments the contract cannot refuse")
}

/// How often the whole known picture is restated.
///
/// Nothing this agent publishes is kept, so this is not a refresh of a stored
/// value — between mDNS events it is the only reason a device is on the bus.
const RESTATE: std::time::Duration = std::time::Duration::from_secs(30);

// Every publish this agent makes is `apk_plugin_runner::unkept::say` — at most
// once, never retained, never stored: the one combination MQTT offers that the
// broker neither stores on the topic, nor queues for an absent subscriber, nor
// writes to its persistence file — and `unkept::restate` says every known field
// again from values in hand. One copy of that policy, the runner's (audit
// 2026-10-30), instead of this crate's own.
use apk_plugin_runner::unkept::{restate, say};

/// Attribute keys published per device (unretained, restated every `RESTATE`).
/// The Discovered-tab builder renders these as columns, so order here is the
/// natural column order.
pub(crate) const DEVICE_KEYS: [&str; 15] = [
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
/// `categorise()` and a device MOVES. Its old topics must leave the restate
/// register or it appears twice — which is exactly what happened when "Chromecast Audio" was
/// reclassified from Video Cast to Speaker.
const ALL_CATEGORIES: [&str; 5] = [
    "Speaker",
    "Video_Cast",
    "Smart_Display",
    "Speaker_Group",
    "Cast_Device",
];

/// Drop this device's topics under every category except `keep`.
///
/// Nothing is retained, so there is no empty payload to publish and no delete
/// to perform: a category this device is no longer filed under leaves the bus
/// by falling out of the restate register. Recategorising therefore MOVES a
/// device rather than cloning it, which is what this has always been for —
/// it just no longer has to say anything to do it.
fn drop_other_categories(
    published: &mut std::collections::HashMap<String, String>,
    device_seg: &str,
    keep: Option<&str>,
) {
    let root = device_root();
    for category in ALL_CATEGORIES {
        if Some(category) == keep {
            continue;
        }
        let prefix = format!("{root}/{category}/{device_seg}/");
        published.retain(|topic, _| !topic.starts_with(&prefix));
    }
}

/// Where each resolved device can be reached: `{<category>/<device>:
/// (address, port)}`, written by the browse agent the moment mDNS resolves a
/// device and read by the control agent in the same process.
///
/// IN-PROCESS, NOT OVER THE BUS. The control agent used to learn addresses
/// only from the `addresses`/`port` topics — which are published unretained
/// and restated every 30 s — so after a restart a console press could wait up
/// to 30 s for an endpoint. Both agents are one binary (`apk-chromecast`), so
/// the browse agent hands the endpoint over directly. LOOSE-chromecast-discovery-chromecast.
fn endpoints() -> &'static std::sync::Mutex<std::collections::HashMap<String, (String, u16)>> {
    static BOOK: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, (String, u16)>>> =
        std::sync::OnceLock::new();
    BOOK.get_or_init(Default::default)
}

/// Record where `device` (`<category>/<device>`) is, dropping the same device
/// under any other category so a recategorised device has one endpoint.
pub(crate) fn remember_endpoint(category: &str, device: &str, address: &str, port: u16) {
    let mut book = endpoints().lock().unwrap_or_else(|e| e.into_inner());
    let tail = format!("/{device}");
    book.retain(|key, _| !key.ends_with(&tail));
    book.insert(format!("{category}/{device}"), (address.to_string(), port));
}

/// Forget `device` under every category.
pub(crate) fn forget_endpoint(device: &str) {
    let tail = format!("/{device}");
    endpoints().lock().unwrap_or_else(|e| e.into_inner()).retain(|key, _| !key.ends_with(&tail));
}

/// Every `<category>/<device>` the browse agent has resolved and not yet seen
/// leave — the membership of the `All` group.
pub(crate) fn resolved_devices() -> Vec<String> {
    let mut keys: Vec<String> =
        endpoints().lock().unwrap_or_else(|e| e.into_inner()).keys().cloned().collect();
    keys.sort();
    keys
}

/// The endpoint the browse agent last resolved for `<category>/<device>`.
pub(crate) fn endpoint_of(key: &str) -> Option<(String, u16)> {
    endpoints().lock().unwrap_or_else(|e| e.into_inner()).get(key).cloned()
}

/// Blocking browse loop — run this on a dedicated thread.
///
/// Publishes each device's topics as it resolves (unretained, restated every
/// `RESTATE`), and drops them from the restate register when it leaves, so
/// the Discovered tab reflects what is present rather than everything ever
/// seen. Hands each endpoint to the control agent through `remember_endpoint`.
pub fn run_browse_agent(mqtt_host: &str, mqtt_port: u16) {
    // The runner's session: client id unique per node and process (the fixed
    // `apkaudio-chromecast` had two nodes on one broker evicting each other),
    // credentials, keep-alive, backoff-paced drain.
    let mqtt_client = apk_plugin_runner::session::Session::new("chromecast", "browse")
        .to(mqtt_host, mqtt_port)
        .capacity(32)
        .spawn_drained();
    let vendors = apkaudio_maclookup::MacVendors::start();

    let mdns = match ServiceDaemon::new() {
        Ok(d) => d,
        Err(e) => {
            apk_plugin_runner::elog!(error, "❌ [CAST] could not start mDNS daemon: {e}");
            apk_plugin_runner::loopback::fatal(format!("could not start the mDNS daemon: {e}"));
            return;
        }
    };

    let cast_service = browse_service();
    let receiver = match mdns.browse(&cast_service) {
        Ok(r) => r,
        Err(e) => {
            apk_plugin_runner::elog!(error, "❌ [CAST] could not browse {cast_service}: {e}");
            apk_plugin_runner::loopback::fatal(format!("could not browse {cast_service}: {e}"));
            return;
        }
    };

    println!("🚀 [CAST] browsing {cast_service}");

    // mdns-sd hands back a flume receiver; forward it into a std channel so the
    // loop below can wait with a timeout and restate on a schedule. The same
    // shape the other mDNS agents here use.
    let (event_tx, event_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        while let Ok(ev) = receiver.recv() {
            if event_tx.send(ev).is_err() {
                break;
            }
        }
    });

    // What was last published per topic, and when each device arrived. A Cast
    // speaker re-announces every few seconds forever; the log line still
    // dedupes on that, and the topics deliberately no longer do.
    // Built once: the root is a constant of the crate, not of the device.
    let root = device_root();
    let mut published: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    let mut arrived = presence::Presence::new();
    // The same devices as one presence document each (PLAN-3318.01), on the
    // topic the NMOS bridge reads, through `apk_plugin_runner::presence`.
    // Additive to the fifteen restated fields above, which the Discovered table
    // draws and `element.rs` deliberately will not register: `System/Protocols/…`
    // is an agent root there, whatever hangs below it.
    // The last sighting per mDNS instance, so a removal — which carries no TXT
    // record and therefore cannot rebuild one — can still name the device it
    // has to retract.
    let mut sightings: std::collections::HashMap<String, Sighting> =
        std::collections::HashMap::new();
    // mDNS instance → the device segment its topics are filed under. A removal
    // names the INSTANCE (`Chromecast-Audio-<uuid>`), the topics name the
    // friendly name, so without this a removed device kept being restated.
    let mut devices: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();

    // The restate clock. Unkept, publishing nothing between mDNS events means
    // being invisible rather than being unchanged.
    let mut last_restate = std::time::Instant::now();

    loop {
        // Ticks the runner's watchdog: the wait is bounded by RESTATE, so an
        // idle LAN still comes round; a loop that stops coming round is a stall.
        apk_plugin_runner::tick();
        let received = match event_rx.recv_timeout(RESTATE) {
            Ok(v) => Some(v),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        };

        if last_restate.elapsed() >= RESTATE {
            last_restate = std::time::Instant::now();
            restate(&mqtt_client, &published);
        }

        let Some(event) = received else { continue };
        // TRAFFIC, counted for the loopback telemetry (ROAD-3478): an mDNS
        // answer about a Cast device — found, resolved or removed. The
        // daemon's own SearchStarted / SearchStopped are not traffic.
        if matches!(
            event,
            ServiceEvent::ServiceFound(..) | ServiceEvent::ServiceResolved(_) | ServiceEvent::ServiceRemoved(..)
        ) {
            apk_plugin_runner::loopback::packet_received();
        }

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
                drop_other_categories(&mut published, &sanitize_segment(&friendly), Some(&sanitize_segment(category)));
                if let Some(address) = addresses.first() {
                    remember_endpoint(
                        &sanitize_segment(category),
                        &sanitize_segment(&friendly),
                        address,
                        info.get_port(),
                    );
                }

                // EVERY field, EVERY resolution — and again on the restate
                // timer. The dedupe that used to live here was free only while
                // the broker held the last copy; unkept, a skipped write is a
                // value no later subscriber can ever see. `wrote` now counts
                // what is NEWS, for the log line only.
                let mut wrote = 0usize;
                for (key, value) in DEVICE_KEYS.iter().zip(values) {
                    let topic = format!("{prefix}/{key}");
                    if published.get(&topic).is_none_or(|prev| *prev != value) {
                        wrote += 1;
                    }
                    published.insert(topic.clone(), value.clone());
                    say(&mqtt_client, topic, value.into_bytes());
                }

                // And the same device as presence.
                //
                // IDENTITY IS THE CAST `id`, WHICH IS THE DEVICE'S OWN UUID —
                // not the friendly name, which a person renames, and not the
                // address, which DHCP moves. The category above is derived and
                // this agent already knows it can be wrong (see `categorise`),
                // so it must not reach identity either: recategorising a
                // speaker must move one row, not mint a second device.
                let instance =
                    sanitize_segment(info.get_fullname().trim_end_matches(cast_service.as_str()));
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
                apk_plugin_runner::presence::seen(&sighting, Some(&prefix));
                devices.insert(instance.clone(), sanitize_segment(&friendly));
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
                // it was filed under is unknown here. Drop the name under every
                // category rather than leave one restating in whichever it used.
                let instance = sanitize_segment(fullname.trim_end_matches(cast_service.as_str()));
                println!("   👋 [CAST] removed {fullname}");
                // keep = None: drop it everywhere — under the device segment
                // its topics were filed under, and the instance as before.
                if let Some(device) = devices.remove(&instance) {
                    drop_other_categories(&mut published, &device, None);
                    forget_endpoint(&device);
                }
                drop_other_categories(&mut published, &instance, None);
                // Forget both, so a device that comes back is published in full
                // and starts a NEW spell rather than resuming the old one.
                published.retain(|topic, _| !topic.contains(&format!("/{instance}/")));
                arrived.forget(&instance);
                // And say the device inactive. The stored sighting is the only
                // way back to its `deviceId` from here — the removal event
                // carries no TXT record, so the Cast `id` that identity was
                // derived from is not in this message.
                //
                // Only when no OTHER instance still carries that id. A Cast group
                // whose leader moves re-registers as `…-1` on the new speaker
                // before the old instance's goodbye — measured 2026-09-17, WHOLE
                // SHABANG and Upstairs said offline at 12:06:20 while both played.
                if let Some(gone) = sightings.remove(&instance) {
                    let id = gone.device_id();
                    if !sightings.values().any(|s| s.device_id() == id) {
                        apk_plugin_runner::presence::gone(&id);
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    /// The manifest the binary compiles in parses, declares the loopback port
    /// and lists every key of config.ini's [chromecast] that code reads
    /// (ROAD-3478): `enabled` by apk-plugin-runner (module_enabled),
    /// `service_type` and `domain` by browse_service, so none is unread.
    #[test]
    fn the_compiled_in_manifest_parses_and_reads_every_config_key() {
        let manifest = apkaudio_contracts::embedded_manifest!().expect("agent.toml parses");
        assert_eq!(manifest.name, "chromecast");
        assert_eq!(manifest.telemetry_port, 8196);
        let config = apk_plugin_runner::ini_to_json(include_str!("../config.ini"));
        let keys: Vec<&str> = config["chromecast"].as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(
            manifest.unread_config_keys(keys),
            Some(0),
            "every [chromecast] key is read"
        );
    }

    /// The browse type is config.ini's `service_type` + `domain`; the shipped
    /// config and absent keys both mean the old constant, `_googlecast._tcp.local.`.
    #[test]
    fn the_browse_type_is_read_from_service_type_and_domain() {
        assert_eq!(super::browse_service(), "_googlecast._tcp.local.");
        assert_eq!(super::browse_service_from("[chromecast]
raise = on-sighting
"), "_googlecast._tcp.local.");
        assert_eq!(super::browse_service_from("[chromecast]
service_type =
domain = 
"), "_googlecast._tcp.local.");
        assert_eq!(
            super::browse_service_from("[CHROMECAST]
service_type = _googlezone._tcp.
domain = local
"),
            "_googlezone._tcp.local."
        );
        assert_eq!(super::browse_service_from("[chromecast]
domain = lab.example.
"), "_googlecast._tcp.lab.example.");
    }

    use super::*;

    /// The control agent finds an endpoint the moment browse resolves it — no
    /// bus round trip, no 30 s restate to wait for — and a recategorised or
    /// removed device leaves no stale endpoint behind.
    #[test]
    fn a_resolved_endpoint_is_in_hand_for_control_at_once() {
        remember_endpoint("Video_Cast", "Den_TV_test", "192.0.2.7", 8009);
        assert_eq!(endpoint_of("Video_Cast/Den_TV_test"), Some(("192.0.2.7".into(), 8009)));
        remember_endpoint("Speaker", "Den_TV_test", "192.0.2.8", 8009);
        assert_eq!(endpoint_of("Video_Cast/Den_TV_test"), None, "recategorised: one endpoint");
        assert_eq!(endpoint_of("Speaker/Den_TV_test"), Some(("192.0.2.8".into(), 8009)));
        forget_endpoint("Den_TV_test");
        assert_eq!(endpoint_of("Speaker/Den_TV_test"), None);
    }

    /// The unkept policy, enforced rather than merely documented.
    ///
    /// Every publish in this agent goes through the runner's `unkept::say` /
    /// `unkept::restate`, the single place the QoS and retain flags are chosen
    /// (held there by the runner's own tests). Most other agents in this tree publish
    /// retained at QoS 1, so reaching for the client directly is the natural
    /// thing for a later edit to do — and one such call would put a Cast device announcement
    /// back into the broker's store, where it keeps answering after the thing
    /// it describes has left the network. Checked at the source rather than
    /// left to review.
    ///
    /// The needles are assembled at runtime: spelled out literally they would
    /// appear in this test and match themselves.
    #[test]
    fn nothing_this_agent_publishes_is_kept() {
        let source = include_str!("lib.rs");
        let call = format!(".{}(", "publish");
        assert_eq!(source.matches(&call).count(), 0, "every publish must go through unkept::say; found a direct client call");
        assert!(source.contains(&format!("use apk_plugin_runner::{}::{{restate, say}};", "unkept")));
        for kept in [format!("At{}Once", "Least"), format!("Exactly{}", "Once"), format!("At{}Once", "Most")] {
            assert!(!source.contains(&kept), "{kept}: this crate chooses no QoS of its own");
        }
    }

    /// THE PANEL AGAINST THE ROW (audit 2026-10-30). Every leaf the published
    /// panel (`gui/chromecast/chromecast.json`) binds is one this agent
    /// publishes, and every control it writes is a verb the control agent
    /// obeys — a binding to a leaf nobody says is a blank widget, and a button
    /// for a verb nobody hears is a press that does nothing.
    #[test]
    fn the_panel_binds_only_what_is_published_and_obeyed() {
        let panel = include_str!("../gui/chromecast/chromecast.json");
        let bound = |kind: &str| -> std::collections::BTreeSet<String> {
            let needle = format!("\"{kind}\"");
            panel
                .match_indices(&needle)
                .filter_map(|(at, _)| {
                    let rest = panel[at + needle.len()..].trim_start().strip_prefix(':')?.trim_start();
                    let rest = rest.strip_prefix('"')?;
                    Some(rest[..rest.find('"')?].to_string())
                })
                .collect()
        };
        let state = bound("device_state");
        let control = bound("device_control");
        assert!(!state.is_empty() && !control.is_empty(), "the panel binds something");
        for leaf in &state {
            assert!(
                DEVICE_KEYS.contains(&leaf.as_str()) || control::STATUS_KEYS.contains(&leaf.as_str()),
                "panel binds `{leaf}`, which is never published"
            );
        }
        for verb in &control {
            assert!(control::CONTROL_VERBS.contains(&verb.as_str()), "panel writes `{verb}`, which nothing obeys");
        }
        // And the other way (ROAD-3523): every verb the plugin obeys is a listed
        // control, so the touch panel can send everything the plugin can.
        for verb in control::CONTROL_VERBS {
            assert!(control.contains(verb), "the plugin obeys `{verb}` and the panel has no control for it");
        }
        // `${model}` and `${name}` in the titles are bound from the row too.
        assert_eq!(panel.matches("${").count(), panel.matches("${model}").count() + panel.matches("${name}").count());
        assert!(DEVICE_KEYS.contains(&"model"));
    }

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
