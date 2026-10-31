// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! `cast-agent` — the bare-metal MQTT agent for Google Cast hardware.
//!
//! Discovers every Cast device on the network, polls each one on its own
//! thread, publishes retained state, and executes commands arriving on
//! `cmd/` topics. Run it and forget it; it survives devices coming and going.
//!
//! Usage:
//!   cast-agent [--mqtt-host H] [--mqtt-port N] [--interval S]
//!              [--rediscover S] [--source mdns|mqtt] [--chime-url URL]
//!
//! The broker is `MQTT_HOST` / `MQTT_PORT` from the environment, as every
//! plugin container gets it; the flags override them for a one-off run. There
//! is NO literal default host: an agent told no broker says so and stops
//! rather than guess `127.0.0.1` (RP-08, LOOSE-sdk-plugin-chromecast).
//!
//! # Liveness, in the contract's words
//!
//! This binary runs without the plugin runner, so it states its own liveness
//! the way the runner does for a plugin, under its own token
//! [`AGENT_TOKEN`] (`google_cast`, not `chromecast`, whose `incoming/state` the
//! runner of `apk-chromecast` owns): `AgentReport::listening(..).publications()`
//! on every CONNACK, and a Last Will of `unavailable` on
//! `System/Protocols/google_cast/incoming/state`. The old
//! `Vendors/Google/Chromecast/_agent/online` true/false leaf is gone — those
//! were not words in `AGENT_STATES`. The session is drained by
//! `broker_backoff::drain`, so a refused or absent broker is paced and logged
//! once, not retried in a tight loop.
//!
//! `--source mqtt` takes the device list from the tree that
//! `apkaudio-chromecast` already publishes (restated every 30 s, not retained,
//! so each rediscovery listens one whole restate period) instead of browsing
//! mDNS here. Use
//! it when that agent is running: it is the same discovery, done once.
//!
//! # The chime URL is configuration, not a command
//!
//! `--chime-url` (or `APKAUDIO_CHIME_URL`) is the ONE sound a `cmd/chime`
//! rings, and it is set where the agent is started rather than sent over the
//! bus. The device fetches that URL itself, so it must name a host reachable
//! from the DEVICE's network — not `localhost`, not a `file://` path on this
//! machine. There is no default: an agent with no chime configured refuses the
//! verb and says so, because guessing a host here would be inventing an
//! answer nobody decided.
//!
//! ## The port is 8767, and the server is a container — PLAN-895.01
//!
//! **The number.** `8767` is the port a Cast device is expected to fetch a chime
//! from on this bench. It was an argument that happened to work on one machine
//! and is now written down, because the alternative is an operator and a
//! firewall rule guessing separately. Nothing here binds it — this agent is a
//! Cast controller, not a web server — so it is a declaration for whoever serves
//! the file and whoever writes the rule, and those are the two readers who have
//! to agree.
//!
//! **The shape that works, and why the obvious one does not.** Serve the chime
//! from a container with a published port, not from a process bound on the
//! host. The host runs `ufw` with `DEFAULT_INPUT_POLICY="DROP"` and no media
//! rule; Docker's DNAT sits AHEAD of ufw's INPUT chain, so a published port is
//! reachable from the device and a host-bound one is not. Measured 2026-09-07:
//! a range-capable server on `0.0.0.0:8767` answered `200` and `206` to a curl
//! from the host, and the speaker's four attempts appear in `/var/log/ufw.log`
//! as `DPT=8767` drops. **Every layer said yes except the one nobody asked.**
//!
//! A host-bound server is legal if somebody adds the `ufw` rule for `8767`,
//! scoped to the bench `/16` rather than to the world. That is a `sudo` change
//! to this host's security posture and belongs to whoever owns it; it is not in
//! this repository and this paragraph is not a claim that it has been made.
//!
//! # Shape
//!
//! One thread per device, because [`session`](apkaudio_google_cast::session)
//! cannot bound a read on a device that goes quiet mid-conversation. A wedged
//! speaker therefore costs one stalled thread and one stale device, not the
//! whole agent. Commands run on their own thread for the same reason — the
//! broker event loop must never block on a Cast device.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rumqttc::{Client, Event, LastWill, MqttOptions, Packet, QoS};

use apkaudio_contracts::agent_state::{AgentReport, AgentState};
use apkaudio_contracts::{baremetal_io, broker_backoff};
use apkaudio_google_cast::discovery::{self, CastEndpoint};
use apkaudio_google_cast::mqtt::{
    self, Command, TOPIC_ROOT, parse_command, parse_command_topic,
};

/// The bus token this binary states its liveness under. Not `chromecast`:
/// that token's `incoming/state` is the runner's, for `apk-chromecast`.
const AGENT_TOKEN: &str = "google_cast";

/// The standard MQTT port (IANA 1883), used only when `MQTT_PORT` is unset —
/// a wire constant, not a guess at where a broker lives.
const MQTT_DEFAULT_PORT: u16 = 1883;
use apkaudio_google_cast::session::{
    self, BoundedStatus, CastError, ChimeVerdict, DEFAULT_CHIME_SETTLE, DEFAULT_CONNECT_TIMEOUT,
    DEFAULT_STATUS_CEILING, RestoreOutcome, Session,
};
use apkaudio_google_cast::{device_segment, status::DeviceStatus};

struct Config {
    mqtt_host: String,
    mqtt_port: u16,
    interval: Duration,
    rediscover: Duration,
    source: Source,
    /// Where the chime sound lives, as the DEVICES will fetch it. `None` means
    /// no chime is configured and the verb is refused rather than guessed.
    chime_url: Option<String>,
}

#[derive(Clone, Copy, PartialEq)]
enum Source {
    Mdns,
    Mqtt,
}

/// Consecutive failed polls before a device is declared offline.
///
/// Not one: a single missed poll is normal — devices drop a connection while
/// switching apps, and Wi-Fi speakers miss a beat. Three in a row is a device
/// that is actually gone.
const FAILURES_BEFORE_OFFLINE: u32 = 3;

fn main() {
    let config = match parse_args() {
        Ok(c) => c,
        Err(msg) => {
            eprintln!("{msg}");
            eprintln!(
                "usage: cast-agent [--mqtt-host H] [--mqtt-port N] [--interval S] [--rediscover S] [--source mdns|mqtt] [--chime-url URL]"
            );
            std::process::exit(2);
        }
    };

    // The client id carries the pid. MQTT client ids are exclusive: a broker
    // evicts the existing holder when a second client connects with the same
    // one, and two agents sharing a fixed id do not coexist — they take turns
    // kicking each other off in a reconnect loop, publishing nothing. This
    // agent keeps no broker-side session (clean session; all its state is in
    // retained topics, not in the session), so a stable id would buy nothing
    // and cost that. Observed live: a second instance started while the first
    // was still running produced 26 disconnects in three seconds.
    let client_id = format!("apkaudio-google-cast-{}", std::process::id());
    let mut opts = MqttOptions::new(client_id, config.mqtt_host.clone(), config.mqtt_port);
    opts.set_keep_alive(Duration::from_secs(30));
    if let Some((username, password)) = apkaudio_contracts::broker_auth::credentials() {
        opts.set_credentials(username, password);
    }
    // Dead-man switch: the broker publishes this the moment our connection
    // drops, however it drops. Without it, killing the agent leaves every
    // per-device `online: true` standing on the bus with nothing behind it.
    // The word is the contract's `unavailable`, on the same leaf the runner
    // wills for a plugin, so every reader of agent state already renders it.
    match baremetal_io::module_incoming(AGENT_TOKEN, "state") {
        Ok((will_topic, _)) => opts.set_last_will(LastWill::new(
            will_topic,
            AgentState::Unavailable.as_str(),
            QoS::AtLeastOnce,
            true,
        )),
        Err(e) => {
            eprintln!("🛑 [CAST] {AGENT_TOKEN} is not a bus token: {e}");
            std::process::exit(2);
        }
    };
    let (client, mut connection) = Client::new(opts, 64);
    let state_publications = AgentReport::listening(
        AGENT_TOKEN,
        &format!("Cast V2 control, discovery by {}", if config.source == Source::Mdns { "mdns" } else { "mqtt" }),
    )
    .and_then(|r| r.publications())
    .unwrap_or_default();

    let command_topic = format!("{TOPIC_ROOT}/+/cmd/+");

    println!(
        "🚀 [CAST] agent up — broker {}:{}, poll {:?}, rediscover {:?}, source {}",
        config.mqtt_host,
        config.mqtt_port,
        config.interval,
        config.rediscover,
        if config.source == Source::Mdns { "mdns" } else { "mqtt" }
    );
    println!("   state   {TOPIC_ROOT}/<device>/<field>");
    println!("   command {TOPIC_ROOT}/<device>/cmd/<verb>");
    match config.chime_url.as_deref() {
        // SAID EVERY TIME, BECAUSE THE GUARD CANNOT CHECK THE THING THAT FAILS.
        // See `refuse_chime_url`: a URL that passes has been proved to be not
        // obviously this machine, and nothing more.
        Some(url) => println!(
            "   chime   {url}\n           NOT VERIFIED — only the device can prove it can fetch \
             this. If a chime is silent with no error, check the SERVING host's firewall \
             before the URL: an inbound DROP policy answers nothing and logs nothing here."
        ),
        None => println!("   chime   not configured — cmd/chime will be refused"),
    }

    // Every device this agent knows how to reach, by topic segment. Shared with
    // the command handler so an arriving command can be routed without waiting
    // for the next poll.
    let known: Arc<Mutex<Vec<CastEndpoint>>> = Arc::new(Mutex::new(Vec::new()));
    // Which segments already have a poller thread. Guards against a rediscovery
    // cycle spawning a second thread for a device it can already see.
    let polling: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));

    spawn_discovery_loop(&config, client.clone(), Arc::clone(&known), Arc::clone(&polling));

    // The broker event loop owns this thread for the life of the process.
    // rumqttc reconnects internally; `broker_backoff::drain` paces those
    // reconnects (a refusal backs off and is said once, not every millisecond)
    // and hands every successful event to the closure below.
    broker_backoff::drain(
        "cast-agent",
        connection.iter(),
        |e| matches!(e, rumqttc::ConnectionError::ConnectionRefused(_)),
        |notification| match notification {
            // Subscribe on every CONNACK, not once at startup. rumqttc
            // reconnects on its own, and a clean session starts with no
            // subscriptions — so a subscription made only at startup is lost
            // the first time the broker restarts or drops the link, and the
            // agent goes on publishing state while silently ignoring every
            // command. That failure is invisible: nothing errors, commands
            // just stop working.
            Event::Incoming(Packet::ConnAck(_)) => {
                match client.subscribe(command_topic.clone(), QoS::AtLeastOnce) {
                    Ok(()) => println!("   🔗 [CAST] subscribed {command_topic}"),
                    Err(e) => eprintln!("   ❌ [CAST] could not subscribe: {e}"),
                }
                // Overwrite the will we may have left behind on a previous run.
                for (topic, payload, retain) in &state_publications {
                    let _ = client.publish(topic.clone(), QoS::AtLeastOnce, *retain, payload.clone());
                }
            }
            Event::Incoming(Packet::Publish(publish)) => {
                let Some((segment, verb)) = parse_command_topic(&publish.topic) else {
                    return;
                };
                let payload = String::from_utf8_lossy(&publish.payload).to_string();
                let command = match parse_command(verb, &payload) {
                    Ok(c) => c,
                    Err(msg) => {
                        eprintln!("   ⚠️  [CAST] {}: {msg}", publish.topic);
                        return;
                    }
                };
                let Some(endpoint) = known
                    .lock()
                    .ok()
                    .and_then(|devices| {
                        devices
                            .iter()
                            .find(|e| device_segment(e) == segment)
                            .cloned()
                    })
                else {
                    eprintln!("   ⚠️  [CAST] command for unknown device {segment:?}");
                    return;
                };
                // Off this thread: a Cast round trip must not stall the broker
                // loop, and a wedged device must not stall every other command.
                let client = client.clone();
                let segment = segment.to_string();
                let chime_url = config.chime_url.clone();
                std::thread::spawn(move || {
                    run_command(&client, &segment, &endpoint, command, chime_url.as_deref());
                });
            }
            _ => {}
        },
    );
}

/// Re-browse on a cycle and start a poller for anything new.
fn spawn_discovery_loop(
    config: &Config,
    client: Client,
    known: Arc<Mutex<Vec<CastEndpoint>>>,
    polling: Arc<Mutex<HashSet<String>>>,
) {
    let (source, mqtt_host, mqtt_port, interval, rediscover) = (
        config.source,
        config.mqtt_host.clone(),
        config.mqtt_port,
        config.interval,
        config.rediscover,
    );

    std::thread::spawn(move || {
        loop {
            let window = Duration::from_secs(3);
            let found = match source {
                Source::Mdns => discovery::browse_mdns(window),
                Source::Mqtt => discovery::from_mqtt(&mqtt_host, mqtt_port, window),
            };

            match found {
                Ok(devices) => {
                    if let Ok(mut slot) = known.lock() {
                        *slot = devices.clone();
                    }
                    for endpoint in devices {
                        let segment = device_segment(&endpoint);
                        let fresh = match polling.lock() {
                            Ok(mut set) => set.insert(segment.clone()),
                            Err(_) => false,
                        };
                        if !fresh {
                            continue;
                        }
                        println!(
                            "   ✅ [CAST] polling {} ({}) @ {}:{}",
                            endpoint.label(),
                            if endpoint.model.is_empty() { "unknown model" } else { &endpoint.model },
                            endpoint.host,
                            endpoint.port
                        );
                        let client = client.clone();
                        let polling = Arc::clone(&polling);
                        std::thread::spawn(move || {
                            poll_device(&client, &segment, &endpoint, interval);
                            // The poller gave up; let a later rediscovery
                            // cycle start a fresh one if the device returns.
                            if let Ok(mut set) = polling.lock() {
                                set.remove(&segment);
                            }
                        });
                    }
                }
                Err(e) => eprintln!("   ⚠️  [CAST] discovery: {e}"),
            }

            std::thread::sleep(rediscover);
        }
    });
}

/// Poll one device forever, or until it has been unreachable long enough to
/// call it gone.
///
/// # Three outcomes, not two
///
/// The poll reads through a [`BoundedStatus`] rather than calling
/// `Session::status` directly, because a device that takes the handshake and
/// then answers nothing blocks on a socket `rust_cast` owns and nobody can
/// close. Unbounded, that parked this thread for the OS's connect timeout —
/// minutes — and published **nothing** for the whole of it, so a wedged speaker
/// looked on the bus exactly like a healthy one whose state had not changed.
///
/// So a stall is its own outcome, published as one, and it does **not** count
/// toward [`FAILURES_BEFORE_OFFLINE`]: the box is answering its port, and
/// retiring the poller would delete the very report that says so. It ends on its
/// own — when the abandoned read finally errors, the next poll opens a fresh
/// session, and a device that is genuinely gone fails `Unreachable` from there
/// and takes the ordinary road to offline.
fn poll_device(client: &Client, segment: &str, endpoint: &CastEndpoint, interval: Duration) {
    let mut failures = 0u32;
    // One poller for the life of the loop, not one per tick: it carries the flag
    // that remembers an abandoned read, and a fresh one every tick would forget
    // and spawn a second thread onto the same wedged device.
    let poller = BoundedStatus::new(
        endpoint.clone(),
        DEFAULT_CONNECT_TIMEOUT,
        DEFAULT_STATUS_CEILING,
    );
    let mut stalled_since: Option<Instant> = None;

    loop {
        match poller.read_status() {
            Ok(status) => {
                failures = 0;
                stalled_since = None;
                publish(client, segment, &status);
            }
            Err(CastError::Stalled { .. }) => {
                let since = *stalled_since.get_or_insert_with(Instant::now);
                if since.elapsed() < interval {
                    eprintln!(
                        "   🧊 [CAST] {} took the handshake and answered nothing in {:.0}s",
                        endpoint.label(),
                        poller.ceiling().as_secs_f32()
                    );
                }
                mqtt::publish_stalled(client, segment, since.elapsed());
            }
            Err(e) => {
                failures += 1;
                stalled_since = None;
                if failures >= FAILURES_BEFORE_OFFLINE {
                    eprintln!("   👋 [CAST] {} offline: {e}", endpoint.label());
                    mqtt::publish_offline(client, segment);
                    // Stop burning a thread on a device that is not there. The
                    // discovery loop will re-add it the moment it reappears —
                    // and if it never does, the retained tree already says so.
                    return;
                }
            }
        }
        std::thread::sleep(interval);
    }
}

fn publish(client: &Client, segment: &str, status: &DeviceStatus) {
    mqtt::publish_status(client, segment, status);
}

/// Execute one command against a device and publish the result immediately,
/// so a subscriber sees the effect of its own command without waiting for the
/// next poll cycle.
fn run_command(
    client: &Client,
    segment: &str,
    endpoint: &CastEndpoint,
    command: Command,
    chime_url: Option<&str>,
) {
    // Chime is handled before the shared session is opened, and it is the only
    // command that is: `session::chime` opens its own short sessions on purpose
    // — a session held across the length of a sound is dropped by the device,
    // and the volume restore written onto it is lost. See its module docs.
    if let Command::Chime(level) = command {
        let Some(url) = chime_url else {
            eprintln!(
                "   ❌ [CAST] {} chime: no --chime-url / APKAUDIO_CHIME_URL configured",
                endpoint.label()
            );
            return;
        };
        match session::chime(endpoint, url, level, DEFAULT_CHIME_SETTLE, DEFAULT_CONNECT_TIMEOUT) {
            Ok(rung) => {
                // The VERB is the verdict, not "rang". An accepted LOAD is not
                // a sound, and a line reading `🔔 rang at 0.35` for a chime the
                // device errored on is the exact failure this whole command
                // exists to avoid — see the LOAD note in `session`'s module
                // docs, and `Chime::verdict` for where the answer comes from.
                let verdict = rung.verdict();
                let (icon, said) = match verdict {
                    ChimeVerdict::Rang => ("🔔", "rang"),
                    ChimeVerdict::Failed => ("🔇", "MADE NO SOUND — the device errored"),
                    ChimeVerdict::Interrupted => ("🔕", "was cut short by another sender"),
                    ChimeVerdict::Sounding => ("🔊", "was still sounding at the restore"),
                    ChimeVerdict::Unknown => ("❔", "was accepted; no outcome came back"),
                };
                println!(
                    "   {icon} [CAST] {} {said} at {:.2}; found {}, restored: {}{}",
                    endpoint.label(),
                    rung.rang_at,
                    rung.found_level
                        .map(|l| format!("{l:.2}"))
                        .unwrap_or_else(|| "no level".to_string()),
                    match rung.restored {
                        RestoreOutcome::Confirmed => "yes",
                        RestoreOutcome::NotConfirmed => "NO — read back wrong",
                        RestoreOutcome::NotAsked => "UNKNOWN — nothing read back",
                        RestoreOutcome::Stalled => "UNKNOWN — the restore stalled",
                    },
                    rung.idle_reason
                        .as_deref()
                        .map(|r| format!("; idle_reason {r}"))
                        .unwrap_or_default(),
                );
                // A chime that made no sound is a failure and goes to stderr as
                // one, on the same stream the restore failure already used — so
                // a log scraped for ❌/⚠️ sees it instead of reading an `Ok`.
                match verdict {
                    ChimeVerdict::Failed => eprintln!(
                        "   ❌ [CAST] {} chime: the receiver took the LOAD and reported ERROR — nothing was heard",
                        endpoint.label()
                    ),
                    ChimeVerdict::Unknown => eprintln!(
                        "   ⚠️  [CAST] {} chime: no outcome came back — the device gave no idle reason and was not sounding (player_state {:?})",
                        endpoint.label(),
                        rung.player_state
                    ),
                    ChimeVerdict::Rang | ChimeVerdict::Interrupted | ChimeVerdict::Sounding => {}
                }
                // The restore is the half that can fail quietly, so it is said
                // out loud when it does rather than folded into the success —
                // and since PLAN-897.02 it says WHICH kind of not-put-back,
                // because a device that answered with the wrong level and one
                // whose restore was abandoned mid-flight are different faults.
                match rung.restored {
                    RestoreOutcome::Confirmed => {}
                    RestoreOutcome::NotConfirmed => eprintln!(
                        "   ⚠️  [CAST] {} was NOT put back to the level it was found at",
                        endpoint.label()
                    ),
                    RestoreOutcome::NotAsked => eprintln!(
                        "   ⚠️  [CAST] {} restore read nothing back — it may still be at the chime's level",
                        endpoint.label()
                    ),
                    RestoreOutcome::Stalled => eprintln!(
                        "   ⚠️  [CAST] {} restore stalled at {:.0}s and was abandoned — it may still be at the chime's level",
                        endpoint.label(),
                        session::DEFAULT_RESTORE_CEILING.as_secs_f32()
                    ),
                }
                if let Ok(status) = session::read_status(endpoint, DEFAULT_CONNECT_TIMEOUT) {
                    publish(client, segment, &status);
                }
            }
            Err(e) => eprintln!("   ❌ [CAST] {} chime: {e}", endpoint.label()),
        }
        return;
    }

    let session = match Session::open(endpoint, DEFAULT_CONNECT_TIMEOUT) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("   ❌ [CAST] {} {command:?}: {e}", endpoint.label());
            return;
        }
    };

    let outcome = match command {
        Command::Volume(level) => session.set_volume(level).map(|_| ()),
        Command::VolumeDelta(delta) => {
            // Relative changes are resolved here rather than at parse time,
            // because "5% louder" is only meaningful against the level the
            // device actually has right now — which may not be the level this
            // agent last published.
            match session.status() {
                Ok(s) => {
                    let current = s.volume_level.unwrap_or(0.0);
                    session.set_volume(current + delta).map(|_| ())
                }
                Err(e) => Err(e),
            }
        }
        Command::Mute(muted) => session.set_muted(muted).map(|_| ()),
        Command::MuteToggle => match session.status() {
            Ok(s) => session.set_muted(!s.muted.unwrap_or(false)).map(|_| ()),
            Err(e) => Err(e),
        },
        Command::Play => session.play().map(|_| ()),
        Command::Pause => session.pause().map(|_| ()),
        Command::Stop => session.stop().map(|_| ()),
        // Handled above, before this session was opened.
        Command::Chime(_) => unreachable!("chime returns before the shared session is opened"),
    };

    match outcome {
        Ok(()) => {
            println!("   ▶️  [CAST] {} {command:?}", endpoint.label());
            // Read back rather than assume: a device quantises volume and may
            // refuse a transport command outright.
            if let Ok(status) = session.status() {
                publish(client, segment, &status);
            }
        }
        Err(e) => eprintln!("   ❌ [CAST] {} {command:?}: {e}", endpoint.label()),
    }
}

fn parse_args() -> Result<Config, String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // The broker comes from the environment every plugin container is given
    // (MQTT_HOST / MQTT_PORT); a flag below overrides it. No literal host.
    let mut config = Config {
        mqtt_host: std::env::var("MQTT_HOST").unwrap_or_default().trim().to_string(),
        mqtt_port: match std::env::var("MQTT_PORT") {
            Ok(p) if !p.trim().is_empty() => p
                .trim()
                .parse()
                .map_err(|_| format!("MQTT_PORT = {p:?} is not a port number"))?,
            _ => MQTT_DEFAULT_PORT,
        },
        interval: Duration::from_secs(5),
        rediscover: Duration::from_secs(60),
        source: Source::Mdns,
        // The environment is the default so a systemd unit or a compose file
        // can set it once; the flag overrides it for a one-off run.
        chime_url: std::env::var("APKAUDIO_CHIME_URL")
            .ok()
            .filter(|u| !u.trim().is_empty()),
    };

    // Every flag here takes exactly one value, so the pair is read up front and
    // a missing value is one error message rather than five copies of it.
    let mut i = 0;
    while i < args.len() {
        let flag = args[i].as_str();
        let value = args
            .get(i + 1)
            .ok_or_else(|| format!("{flag} needs a value"))?
            .as_str();
        match flag {
            "--mqtt-host" => config.mqtt_host = value.to_string(),
            "--mqtt-port" => {
                config.mqtt_port = value
                    .parse()
                    .map_err(|_| "--mqtt-port must be a port number".to_string())?
            }
            "--interval" => {
                let secs: f32 = value
                    .parse()
                    .map_err(|_| "--interval must be seconds".to_string())?;
                // Below a second the agent spends its life in TLS handshakes
                // and the devices notice.
                config.interval = Duration::from_secs_f32(secs.max(1.0));
            }
            "--rediscover" => {
                let secs: f32 = value
                    .parse()
                    .map_err(|_| "--rediscover must be seconds".to_string())?;
                config.rediscover = Duration::from_secs_f32(secs.max(5.0));
            }
            "--chime-url" => {
                if let Some(refusal) = refuse_chime_url(value) {
                    return Err(refusal);
                }
                config.chime_url = Some(value.to_string())
            }
            "--source" => {
                config.source = match value {
                    "mdns" => Source::Mdns,
                    "mqtt" => Source::Mqtt,
                    other => return Err(format!("--source must be mdns or mqtt, got {other:?}")),
                }
            }
            other => return Err(format!("unknown argument {other:?}")),
        }
        i += 2;
    }
    if config.mqtt_host.is_empty() {
        return Err("no broker: set MQTT_HOST or pass --mqtt-host".to_string());
    }
    Ok(config)
}

/// Why a `--chime-url` is refused before the device ever sees it — or `None`.
///
/// **WHAT THIS CAN PROVE AND WHAT IT CANNOT, because the difference cost a bench
/// session.** A Cast device fetches this URL itself, from its own place on the
/// network. This process can only look at the string: it refuses the spellings
/// that name THIS machine to itself, because the device would resolve them to
/// its own loopback and the failure is a silent "nothing happened".
///
/// IT CANNOT PROVE THE URL IS REACHABLE, and it must not read as though it had.
/// `PLAN-895.01` measured the case that gets through: a range-capable server on
/// this host's own LAN address answered `200` and `206` to a curl from the host,
/// passed a guard that only knew the word `localhost`, and the speaker's four
/// attempts landed in `/var/log/ufw.log` as `DPT=8767` drops. Every layer said
/// yes except the one nobody asked. The honest check would be a fetch from an
/// OFF-HOST source address, which a process on the host cannot perform on its
/// own behalf — so the startup banner says NOT VERIFIED rather than this
/// function pretending, and names the firewall as the first place to look.
///
/// The loopback set is the whole `127.0.0.0/8`, not one address: `127.0.0.1`
/// was the only spelling refused, and `127.0.1.1` is what a Debian host puts in
/// its own `/etc/hosts`.
fn refuse_chime_url(value: &str) -> Option<String> {
    let names_this_machine = value.starts_with("file:")
        || value.contains("//127.")
        || value.contains("//localhost")
        || value.contains("//[::1]")
        || value.contains("//0.0.0.0");
    names_this_machine.then(|| {
        format!(
            "--chime-url {value:?} names this machine; a Cast device fetches the URL itself \
             and must be able to reach the host"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The spellings that resolve to the DEVICE's own loopback rather than to
    /// this host, which is the one failure a string can be checked for.
    #[test]
    fn a_url_naming_this_machine_is_refused() {
        for url in [
            "file:///tmp/chime.wav",
            "http://127.0.0.1:8767/chime.wav",
            // The address a Debian host writes into its own /etc/hosts, and the
            // one the previous guard let through.
            "http://127.0.1.1:8767/chime.wav",
            "http://localhost:8767/chime.wav",
            "http://[::1]:8767/chime.wav",
            "http://0.0.0.0:8767/chime.wav",
        ] {
            assert!(refuse_chime_url(url).is_some(), "{url} should be refused");
        }
    }

    /// AND THE ONE THAT PASSES IS NOT THEREBY PROVED TO WORK. This is the exact
    /// URL PLAN-895.01 measured being dropped by the host firewall: it passes
    /// here, correctly, because nothing in this process can tell. The banner is
    /// what carries that caveat, not this function.
    #[test]
    fn a_lan_url_passes_and_that_is_not_a_guarantee() {
        assert!(refuse_chime_url("http://44.44.44.156:8767/chime.wav").is_none());
        assert!(refuse_chime_url("https://apk.audio/chime.wav").is_none());
    }

    /// A refusal names the URL it refused. A guard that says only "bad url"
    /// sends an operator to read the agent instead of their own command line.
    #[test]
    fn a_refusal_quotes_the_url_it_refused() {
        let refusal = refuse_chime_url("http://localhost/x.wav").expect("refused");
        assert!(refusal.contains("http://localhost/x.wav"), "{refusal}");
        assert!(refusal.contains("fetches the URL itself"), "{refusal}");
    }
}
