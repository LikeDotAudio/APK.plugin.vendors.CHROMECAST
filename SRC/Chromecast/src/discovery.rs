// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! Where the devices come from.
//!
//! Neither the menu nor the agent should ever ask you to type an IP address:
//! Cast hardware announces itself, and APK.audio already has an agent listening
//! for it. Two sources, same [`CastEndpoint`] out of both:
//!
//! * [`browse_mdns`] — browse `_googlecast._tcp.local.` directly. Self
//!   contained; works with no broker running, which is what you want the first
//!   time you plug something in.
//! * [`from_mqtt`] — read the tree that the crate
//!   `apkaudio-chromecast` (`SRC/Discovery:ChromeCast`) already
//!   publishes. Nothing there is retained: that agent restates every topic
//!   every [`DISCOVERY_RESTATE`], so this call always listens for one whole
//!   restate period, whatever `window` it is given. That agent is long-lived, so it has seen devices that a short
//!   mDNS window would miss, and it has already decoded the TXT record and
//!   resolved the vendor OUI. Reusing its output is the point: the discovery
//!   half of this protocol is written, and writing it twice would give the two
//!   halves two different opinions about what is on the network.

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

/// One reachable Cast endpoint — enough to open a Cast V2 session, plus the
/// identity fields worth showing in a menu row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CastEndpoint {
    pub friendly_name: String,
    pub model: String,
    /// The address to connect to. Always the IPv4 literal when the device has
    /// one — see the note in [`preferred_address`].
    pub host: String,
    pub port: u16,
    /// Cast's own device id (`id` in the TXT record); stable across renames,
    /// which the friendly name is not.
    pub cast_id: String,
    pub capabilities: u64,
}

impl CastEndpoint {
    /// The name this device is filed under on the bus and in the menu.
    ///
    /// Friendly name if it has one, because that is what is written on the
    /// speaker in the room; the Cast id only when it does not.
    pub fn label(&self) -> &str {
        if self.friendly_name.is_empty() {
            &self.cast_id
        } else {
            &self.friendly_name
        }
    }
}

/// The one service type Cast hardware advertises.
pub const CAST_SERVICE: &str = "_googlecast._tcp.local.";

/// Default Cast V2 control port.
pub const CAST_PORT: u16 = 8009;

/// The (unretained, restated) tree published by the sibling discovery agent.
pub const DISCOVERY_TOPIC_ROOT: &str = "APK.audio/System/Protocols/chromecast/Device";

/// How often the sibling discovery agent restates its whole tree — its
/// `RESTATE` in `SRC/Discovery:ChromeCast/src/lib.rs`. Nothing it publishes is
/// retained, so one full period is the shortest listen that can see every
/// device it knows.
pub const DISCOVERY_RESTATE: Duration = Duration::from_secs(30);

/// Slack on top of [`DISCOVERY_RESTATE`]: connect time, plus the restate
/// burst itself, which is not instantaneous.
const RESTATE_SLACK: Duration = Duration::from_secs(5);

/// The listen [`from_mqtt`] actually uses for a requested `window`: never
/// shorter than one restate period plus slack, because a shorter one can end
/// before the agent has said anything and come back empty.
pub fn mqtt_listen_window(window: Duration) -> Duration {
    window.max(DISCOVERY_RESTATE + RESTATE_SLACK)
}

/// Pick the address to dial from everything a device advertises.
///
/// IPv4 first, deliberately. Cast devices advertise link-local IPv6 as well,
/// and a link-local address is only routable with a scope id that the mDNS
/// record does not carry — dialling one fails with "invalid argument" on a
/// multi-homed host. The IPv6 address is still useful to the discovery agent,
/// which reads the MAC out of it; it is not useful to dial.
fn preferred_address<'a, I: Iterator<Item = &'a str>>(addresses: I) -> Option<String> {
    let mut v6: Option<String> = None;
    for addr in addresses {
        if !addr.contains(':') {
            return Some(addr.to_string());
        }
        if v6.is_none() && !addr.starts_with("fe80") {
            v6 = Some(addr.to_string());
        }
    }
    v6
}

/// Browse mDNS for `window`, then return everything that resolved.
///
/// This is a fixed window rather than a live subscription because both callers
/// want a list to choose from, not a stream. A device that is asleep may not
/// answer inside the window; the agent re-browses on a cycle for exactly that
/// reason.
pub fn browse_mdns(window: Duration) -> Result<Vec<CastEndpoint>, String> {
    use mdns_sd::{ServiceDaemon, ServiceEvent};

    let daemon = ServiceDaemon::new().map_err(|e| format!("mDNS daemon: {e}"))?;
    let receiver = daemon
        .browse(CAST_SERVICE)
        .map_err(|e| format!("browse {CAST_SERVICE}: {e}"))?;

    // Keyed by cast id so a device answering on several interfaces lands once.
    let mut found: BTreeMap<String, CastEndpoint> = BTreeMap::new();
    let deadline = Instant::now() + window;

    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        let Ok(event) = receiver.recv_timeout(remaining) else {
            break;
        };
        let ServiceEvent::ServiceResolved(info) = event else {
            continue;
        };

        // Cast TXT keys: fn = friendly name, md = model, id = device id,
        // ca = capability bitmask.
        let mut txt: HashMap<String, String> = HashMap::new();
        for prop in info.get_properties().iter() {
            txt.insert(prop.key().to_ascii_lowercase(), prop.val_str().to_string());
        }
        let get = |k: &str| txt.get(k).cloned().unwrap_or_default();

        let addresses: Vec<String> = info.get_addresses().iter().map(|a| a.to_string()).collect();
        let Some(host) = preferred_address(addresses.iter().map(String::as_str)) else {
            continue;
        };

        let cast_id = get("id");
        let friendly = get("fn");
        // Without an id, the friendly name is the only stable key there is.
        let key = if cast_id.is_empty() {
            friendly.clone()
        } else {
            cast_id.clone()
        };
        if key.is_empty() {
            continue;
        }

        found.insert(
            key,
            CastEndpoint {
                friendly_name: friendly,
                model: get("md"),
                host,
                port: info.get_port(),
                cast_id,
                capabilities: get("ca").parse().unwrap_or(0),
            },
        );
    }

    let _ = daemon.shutdown();
    Ok(found.into_values().collect())
}

/// Read the devices the sibling discovery agent publishes.
///
/// Subscribes to its tree and listens for [`mqtt_listen_window`]`(window)` —
/// at least one full restate period, since there is no retained replay to
/// read — then reassembles one endpoint per device. Returns an empty list —
/// not an error — when nothing was heard, because "the discovery agent is not
/// running" is a legitimate state, not a failure of this call.
pub fn from_mqtt(
    mqtt_host: &str,
    mqtt_port: u16,
    window: Duration,
) -> Result<Vec<CastEndpoint>, String> {
    use rumqttc::{Client, Event, MqttOptions, Packet, QoS};

    // Pid in the client id for the same reason the agent does it: this call is
    // made on a cycle and possibly by more than one process at once, and a
    // shared client id would have them evicting each other mid-read.
    let client_id = format!("apkaudio-google-cast-discover-{}", std::process::id());
    let mut opts = MqttOptions::new(client_id, mqtt_host, mqtt_port);
    opts.set_keep_alive(Duration::from_secs(30));
    if let Some((username, password)) = apkaudio_contracts::broker_auth::credentials() {
        opts.set_credentials(username, password);
    }
    let (client, mut connection) = Client::new(opts, 64);
    client
        .subscribe(format!("{DISCOVERY_TOPIC_ROOT}/+/+/#"), QoS::AtMostOnce)
        .map_err(|e| format!("subscribe: {e}"))?;

    // device topic prefix -> { key: value }
    let mut devices: BTreeMap<String, HashMap<String, String>> = BTreeMap::new();
    let deadline = Instant::now() + mqtt_listen_window(window);

    // recv_timeout, not iter(): on a quiet bus iter() blocks until the next
    // packet (a keep-alive ping 30 s out), so the deadline was only checked
    // when something happened to arrive.
    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        let notification = match connection.recv_timeout(remaining) {
            Ok(n) => n,
            Err(_) => break, // timed out, or the event loop is gone
        };
        match notification {
            Ok(Event::Incoming(Packet::Publish(p))) => {
                // .../Device/<Category>/<Name>/<key>
                let Some(tail) = p.topic.strip_prefix(&format!("{DISCOVERY_TOPIC_ROOT}/")) else {
                    continue;
                };
                let parts: Vec<&str> = tail.split('/').collect();
                if parts.len() != 3 {
                    continue;
                }
                let payload = String::from_utf8_lossy(&p.payload).to_string();
                // That agent deletes by falling silent, but an empty payload
                // (an old retained delete still on a broker) is still a delete.
                if payload.is_empty() {
                    devices.remove(&format!("{}/{}", parts[0], parts[1]));
                    continue;
                }
                devices
                    .entry(format!("{}/{}", parts[0], parts[1]))
                    .or_default()
                    .insert(parts[2].to_string(), payload);
            }
            Err(e) => return Err(format!("broker {mqtt_host}:{mqtt_port}: {e}")),
            _ => {}
        }
    }
    let _ = client.disconnect();

    let mut out = Vec::new();
    for fields in devices.into_values() {
        let get = |k: &str| fields.get(k).cloned().unwrap_or_default();
        // `addresses` is published as a comma-joined list by that agent.
        let addresses = get("addresses");
        let Some(host) = preferred_address(addresses.split(',').map(str::trim)) else {
            continue;
        };
        if host.is_empty() {
            continue;
        }
        out.push(CastEndpoint {
            friendly_name: get("friendly_name"),
            model: get("model"),
            host,
            port: get("port").parse().unwrap_or(CAST_PORT),
            cast_id: get("cast_id"),
            // That agent publishes capabilities decoded, keeping the raw value
            // in a "(raw:N)" tail. Recover N; a decoded string is not a number.
            capabilities: parse_raw_capabilities(&get("capabilities")),
        });
    }
    Ok(out)
}

/// Recover the raw `ca` bitmask from the discovery agent's decoded rendering,
/// which looks like `audio_out, … (raw:198660)` or just `raw:4`.
fn parse_raw_capabilities(decoded: &str) -> u64 {
    match decoded.rsplit_once("raw:") {
        Some((_, tail)) => tail
            .trim_end_matches(')')
            .trim()
            .parse()
            .unwrap_or(0),
        None => decoded.trim().parse().unwrap_or(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Nothing on the discovery tree is retained, so a 3 s window would end
    /// before the agent's next restate and read an empty network.
    #[test]
    fn mqtt_listen_covers_a_whole_restate_period() {
        assert!(mqtt_listen_window(Duration::from_secs(3)) > DISCOVERY_RESTATE);
        assert!(mqtt_listen_window(Duration::ZERO) > DISCOVERY_RESTATE);
        assert_eq!(mqtt_listen_window(Duration::from_secs(90)), Duration::from_secs(90));
    }

    #[test]
    fn ipv4_wins_over_any_ipv6() {
        let addrs = ["fe80::1", "2001:db8::5", "10.0.0.7"];
        assert_eq!(
            preferred_address(addrs.into_iter()),
            Some("10.0.0.7".to_string())
        );
    }

    /// Link-local IPv6 needs a scope id the mDNS record does not carry, so it
    /// is the last resort, never the choice while a routable v6 exists.
    #[test]
    fn link_local_v6_is_skipped_when_a_routable_v6_exists() {
        let addrs = ["fe80::1", "2001:db8::5"];
        assert_eq!(
            preferred_address(addrs.into_iter()),
            Some("2001:db8::5".to_string())
        );
        assert_eq!(preferred_address(["fe80::1"].into_iter()), None);
        assert_eq!(preferred_address([].into_iter()), None);
    }

    #[test]
    fn capabilities_survive_the_discovery_agents_decoding() {
        assert_eq!(
            parse_raw_capabilities("audio_out, multizone_group, … (raw:198660)"),
            198660
        );
        assert_eq!(parse_raw_capabilities("raw:4"), 4);
        assert_eq!(parse_raw_capabilities("5"), 5);
        assert_eq!(parse_raw_capabilities(""), 0);
    }

    #[test]
    fn label_falls_back_to_the_cast_id_when_unnamed() {
        let mut ep = CastEndpoint {
            friendly_name: "Kitchen".into(),
            model: "Nest Mini".into(),
            host: "10.0.0.5".into(),
            port: CAST_PORT,
            cast_id: "abc123".into(),
            capabilities: 4,
        };
        assert_eq!(ep.label(), "Kitchen");
        ep.friendly_name.clear();
        assert_eq!(ep.label(), "abc123");
    }
}
