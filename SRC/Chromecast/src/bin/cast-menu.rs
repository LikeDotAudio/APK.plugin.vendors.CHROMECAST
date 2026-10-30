// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! `cast-menu` — interactive terminal menu for the Cast devices on this network.
//!
//! Discover, pick a device, see what it is doing, change it. No IP addresses to
//! type, no config file, no broker required — though `--from-mqtt` will take the
//! device list from the discovery agent's tree instead of browsing, which sees
//! devices that are asleep right now. That tree is restated, not retained, so
//! `--from-mqtt` listens for one whole restate period (about 35 s) whatever
//! `--window` says.
//!
//! Usage:
//!   cast-menu [--from-mqtt [host[:port]]] [--host <ip>] [--window <secs>]

use std::io::{self, Write};
use std::time::Duration;

use apkaudio_google_cast::discovery::{self, CAST_PORT, CastEndpoint};
use apkaudio_google_cast::session::{CastError, DEFAULT_CONNECT_TIMEOUT, Session};
use apkaudio_google_cast::status::{DeviceStatus, format_secs};

/// Where the device list comes from.
enum Source {
    Mdns { window: Duration },
    Mqtt { host: String, port: u16, window: Duration },
    Fixed(Vec<CastEndpoint>),
}

fn main() {
    let source = match parse_args() {
        Ok(s) => s,
        Err(msg) => {
            eprintln!("{msg}");
            eprintln!(
                "usage: cast-menu [--from-mqtt [host[:port]]] [--host <ip>] [--window <secs>]"
            );
            std::process::exit(2);
        }
    };

    let mut devices = match discover(&source) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("❌ discovery failed: {e}");
            std::process::exit(1);
        }
    };

    loop {
        if devices.is_empty() {
            println!("\nNo Cast devices found.");
        } else {
            print_device_table(&devices);
        }
        print!("\n[1-{}] open · [r] rediscover · [q] quit > ", devices.len());
        let Some(line) = prompt() else { return };

        match line.trim() {
            "q" | "quit" => return,
            "" => continue,
            "r" | "rediscover" => match discover(&source) {
                Ok(d) => devices = d,
                Err(e) => eprintln!("❌ discovery failed: {e}"),
            },
            other => match other.parse::<usize>() {
                Ok(n) if n >= 1 && n <= devices.len() => {
                    if device_menu(&devices[n - 1]) == Exit::Quit {
                        return;
                    }
                }
                _ => eprintln!("? {other:?} — enter a device number, r, or q"),
            },
        }
    }
}

#[derive(PartialEq)]
enum Exit {
    Back,
    Quit,
}

/// The per-device screen: show status, act, show it again.
fn device_menu(endpoint: &CastEndpoint) -> Exit {
    loop {
        // A fresh session per screen. Opening is cheap and it means a device
        // that rebooted while this menu was open simply reconnects, rather than
        // the menu holding a dead socket and reporting stale state.
        let session = match Session::open(endpoint, DEFAULT_CONNECT_TIMEOUT) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("\n❌ {}: {e}", endpoint.label());
                return Exit::Back;
            }
        };

        match session.status() {
            Ok(status) => print_detail(endpoint, &status),
            Err(e) => eprintln!("\n❌ {}: {e}", endpoint.label()),
        }

        print!(
            "\n[v N] volume · [m] mute · [p] play · [s] pause · [x] stop · [enter] refresh · [b] back · [q] quit > "
        );
        let Some(line) = prompt() else { return Exit::Quit };
        let input = line.trim().to_string();
        let (verb, arg) = match input.split_once(char::is_whitespace) {
            Some((v, a)) => (v, a.trim()),
            None => (input.as_str(), ""),
        };

        let outcome: Result<String, CastError> = match verb {
            "" => continue,
            "b" | "back" => return Exit::Back,
            "q" | "quit" => return Exit::Quit,
            "m" | "mute" => match session.status() {
                // Toggle needs to know the current state, and "unknown" is a
                // real answer from a device that reports no mute flag — assume
                // unmuted rather than refuse, since muting is the safe action.
                Ok(s) => {
                    let next = !s.muted.unwrap_or(false);
                    session
                        .set_muted(next)
                        .map(|v| format!("muted: {:?}", v.muted.unwrap_or(next)))
                }
                Err(e) => Err(e),
            },
            "v" | "volume" => match parse_volume(arg) {
                Ok(level) => session.set_volume(level).map(|v| {
                    format!(
                        "volume: {}%",
                        v.level
                            .map(|l| (l * 100.0).round() as i32)
                            .unwrap_or(-1)
                    )
                }),
                Err(msg) => {
                    eprintln!("? {msg}");
                    continue;
                }
            },
            "p" | "play" => session.play().map(|s| format!("player: {s}")),
            "s" | "pause" => session.pause().map(|s| format!("player: {s}")),
            "x" | "stop" => session.stop().map(|s| format!("player: {s}")),
            other => {
                eprintln!("? {other:?} — v, m, p, s, x, b or q");
                continue;
            }
        };

        match outcome {
            Ok(msg) => println!("   ✅ {msg}"),
            Err(e) => eprintln!("   ❌ {e}"),
        }
    }
}

/// Accept `40`, `0.4` or `40%` from the menu, same rule as the MQTT command
/// plane: above 1 is percent.
fn parse_volume(arg: &str) -> Result<f32, String> {
    let raw = arg.trim();
    if raw.is_empty() {
        return Err("volume needs a value, e.g. 'v 40'".to_string());
    }
    let value: f32 = raw
        .trim_end_matches('%')
        .parse()
        .map_err(|_| format!("{raw:?} is not a number"))?;
    if !value.is_finite() || value < 0.0 {
        return Err(format!("{raw:?} is not a volume"));
    }
    Ok(if raw.ends_with('%') || value > 1.0 {
        value / 100.0
    } else {
        value
    })
}

/// Poll every device at once and print the table.
///
/// In parallel because serial polling makes the list time scale with the number
/// of devices, and a single sleeping speaker costs the full connect timeout.
fn print_device_table(devices: &[CastEndpoint]) {
    println!("\n🔊 Google Cast — {} device(s)\n", devices.len());

    let rows: Vec<String> = std::thread::scope(|scope| {
        let handles: Vec<_> = devices
            .iter()
            .map(|ep| {
                scope.spawn(move || match Session::open(ep, DEFAULT_CONNECT_TIMEOUT) {
                    Ok(s) => match s.status() {
                        Ok(status) => status.summary(),
                        Err(e) => format!("error: {e}"),
                    },
                    Err(_) => "offline".to_string(),
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or_else(|_| "error".to_string()))
            .collect()
    });

    println!(
        "  {:>2}  {:<24} {:<20} {:<17} NOW",
        "#", "DEVICE", "MODEL", "ADDRESS"
    );
    for (i, (ep, row)) in devices.iter().zip(rows).enumerate() {
        println!(
            "  {:>2}  {:<24} {:<20} {:<17} {}",
            i + 1,
            truncate(ep.label(), 24),
            truncate(if ep.model.is_empty() { "-" } else { &ep.model }, 20),
            format!("{}:{}", ep.host, ep.port),
            row
        );
    }
}

fn print_detail(endpoint: &CastEndpoint, status: &DeviceStatus) {
    println!(
        "\n{} — {} @ {}:{}",
        status.friendly_name,
        if endpoint.model.is_empty() { "unknown model" } else { &endpoint.model },
        status.host,
        status.port
    );

    let volume = match (status.volume_percent(), status.muted) {
        (Some(p), Some(true)) => format!("{p}%  (MUTED)"),
        (Some(p), _) => format!("{p}%"),
        (None, _) => "unreported".to_string(),
    };
    println!("  {:<12}{}", "volume", volume);
    println!(
        "  {:<12}{}",
        "power",
        if status.standby { "standby" } else { "on" }
    );

    if status.app_display_name.is_empty() {
        println!("  {:<12}none loaded", "app");
    } else {
        println!("  {:<12}{}", "app", status.app_display_name);
        if !status.app_status_text.is_empty() {
            println!("  {:<12}{}", "", status.app_status_text);
        }
    }

    match &status.now_playing {
        None => println!("  {:<12}nothing", "playing"),
        Some(np) => {
            println!("  {:<12}{}", "state", np.player_state);
            let title = np.title.clone().unwrap_or_else(|| np.content_id.clone());
            println!("  {:<12}{}", "title", truncate(&title, 60));
            if let Some(artist) = &np.artist {
                println!("  {:<12}{artist}", "artist");
            }
            if let Some(album) = &np.album {
                println!("  {:<12}{album}", "album");
            }
            if let Some(sub) = &np.subtitle {
                println!("  {:<12}{sub}", "subtitle");
            }
            // A live stream has no duration; show the playhead alone rather
            // than a bogus "/ 0:00".
            match (np.position_secs, np.duration_secs) {
                (Some(pos), Some(dur)) => println!(
                    "  {:<12}{} / {}",
                    "position",
                    format_secs(pos),
                    format_secs(dur)
                ),
                (Some(pos), None) => {
                    println!("  {:<12}{}  (live)", "position", format_secs(pos))
                }
                _ => {}
            }
            if let Some(reason) = &np.idle_reason {
                println!("  {:<12}{reason}", "idle reason");
            }
        }
    }
}

fn discover(source: &Source) -> Result<Vec<CastEndpoint>, String> {
    match source {
        Source::Fixed(devices) => Ok(devices.clone()),
        Source::Mdns { window } => {
            println!("🔍 browsing {} for {:?}…", discovery::CAST_SERVICE, window);
            discovery::browse_mdns(*window)
        }
        Source::Mqtt { host, port, window } => {
            println!(
                "🔍 reading discovered devices from {host}:{port} for {:?} (one restate period)…",
                discovery::mqtt_listen_window(*window)
            );
            discovery::from_mqtt(host, *port, *window)
        }
    }
}

fn parse_args() -> Result<Source, String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut window = Duration::from_secs(3);
    let mut from_mqtt: Option<(String, u16)> = None;
    let mut fixed: Vec<CastEndpoint> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--window" => {
                let v = args.get(i + 1).ok_or("--window needs a value in seconds")?;
                let secs: f32 = v.parse().map_err(|_| format!("bad --window {v:?}"))?;
                window = Duration::from_secs_f32(secs.max(0.5));
                i += 2;
            }
            "--from-mqtt" => {
                // The host is optional: bare --from-mqtt means the local broker.
                let next = args.get(i + 1).filter(|a| !a.starts_with("--"));
                let (host, port) = match next {
                    Some(spec) => split_host_port(spec, 1883)?,
                    None => ("127.0.0.1".to_string(), 1883),
                };
                from_mqtt = Some((host, port));
                i += if next.is_some() { 2 } else { 1 };
            }
            "--host" => {
                let spec = args.get(i + 1).ok_or("--host needs an address")?;
                let (host, port) = split_host_port(spec, CAST_PORT)?;
                fixed.push(CastEndpoint {
                    friendly_name: host.clone(),
                    model: String::new(),
                    host,
                    port,
                    cast_id: String::new(),
                    capabilities: 0,
                });
                i += 2;
            }
            other => return Err(format!("unknown argument {other:?}")),
        }
    }

    // An explicit --host is a deliberate override, so it wins over discovery.
    if !fixed.is_empty() {
        return Ok(Source::Fixed(fixed));
    }
    Ok(match from_mqtt {
        Some((host, port)) => Source::Mqtt { host, port, window },
        None => Source::Mdns { window },
    })
}

fn split_host_port(spec: &str, default_port: u16) -> Result<(String, u16), String> {
    match spec.rsplit_once(':') {
        // Not a port separator but an IPv6 literal; leave it whole.
        Some((_, port)) if port.parse::<u16>().is_err() => Ok((spec.to_string(), default_port)),
        Some((host, port)) => Ok((
            host.to_string(),
            port.parse().map_err(|_| format!("bad port in {spec:?}"))?,
        )),
        None => Ok((spec.to_string(), default_port)),
    }
}

/// Read one line, or `None` at end of input (piped stdin, or Ctrl-D).
fn prompt() -> Option<String> {
    let _ = io::stdout().flush();
    let mut line = String::new();
    match io::stdin().read_line(&mut line) {
        Ok(0) | Err(_) => None,
        Ok(_) => Some(line),
    }
}

fn truncate(s: &str, max: usize) -> String {
    // Count characters, not bytes: a byte slice would panic mid-codepoint on
    // any device named with an accent or an emoji, which people do.
    if s.chars().count() <= max {
        return s.to_string();
    }
    let kept: String = s.chars().take(max.saturating_sub(1)).collect();
    format!("{kept}…")
}
