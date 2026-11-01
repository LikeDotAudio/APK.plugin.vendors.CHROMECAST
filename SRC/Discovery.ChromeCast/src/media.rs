// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! Files dropped on the Cast manager, handed to a Cast device.
//!
//! # Why this plugin serves HTTP at all
//!
//! A Cast device plays a URL by FETCHING it. A file dropped in a browser is on
//! that browser's machine; nothing on the bench serves the LAN (Storage-Portal
//! listens on 127.0.0.1, OsApi has no host port), so a television has nowhere
//! to fetch it from. This agent is that somewhere — a deliberate exception to
//! the plugins' no-port rule, like PLUGIN.AES67's :8130, chosen by the owner
//! (2026-10-31).
//!
//! # The two halves, and why the write half is not HTTP
//!
//! * **In, over the bus.** The browser publishes the file's bytes to
//!   `…/chromecast/Media/Upload/<id>.<ext>` (QoS 1, never retained) and this
//!   agent answers `…/Media/Stored/<id>.<ext>` or `…/Media/Refused/<id>.<ext>`.
//!   The bus is already how every Cast command arrives, so dropping a file
//!   needs no write path on the LAN that a command does not already have.
//!   `Media/#` is not one of the broker's bridged-to-public topics.
//! * **Out, over HTTP, read only.** `GET`/`HEAD /media/<id>.<ext>` on
//!   `media_port`, with byte ranges (a television seeking in a video asks for
//!   them). No listing, no other path, no write method.
//!
//! A `Cast` whose value is `apkmedia:<id>.<ext>` is resolved by the control
//! agent into `http://<this host's address toward that device>:<port>/media/…`
//! ([`url_for`]), so the URL works from the device's network whatever address
//! the browser used.
//!
//! The store is bounded: `media_max_mb` per file, the newest `media_keep` files
//! kept, the oldest deleted first.

use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// `[chromecast]` media settings from config.ini.
#[derive(Clone, Debug)]
pub struct MediaConfig {
    pub port: u16,
    pub bind: String,
    pub dir: PathBuf,
    pub max_bytes: usize,
    pub keep: usize,
}

impl MediaConfig {
    pub fn from_ini(text: &str) -> Self {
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
            port: get("media_port").and_then(|v| v.parse().ok()).unwrap_or(0),
            bind: get("media_bind").unwrap_or_else(|| "0.0.0.0".to_string()),
            dir: PathBuf::from(get("media_dir").unwrap_or_default()),
            max_bytes: get("media_max_mb").and_then(|v| v.parse::<usize>().ok()).unwrap_or(50) * 1024 * 1024,
            keep: get("media_keep").and_then(|v| v.parse().ok()).unwrap_or(40),
        }
    }
}

pub fn media_config() -> &'static MediaConfig {
    static CONFIG: std::sync::OnceLock<MediaConfig> = std::sync::OnceLock::new();
    CONFIG.get_or_init(|| MediaConfig::from_ini(include_str!("../config.ini")))
}

/// The local scheme a console uses for a stored file.
pub const SCHEME: &str = "apkmedia:";

/// A stored file's name: an id the browser chose, and a media extension.
/// Nothing else is ever opened, so no path can be smuggled in.
pub fn valid_name(name: &str) -> bool {
    let Some((id, ext)) = name.rsplit_once('.') else { return false };
    (6..=64).contains(&id.len())
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && media_type(ext).is_some()
}

/// The MIME type a stored file is served as — the extensions a Cast receiver
/// plays or shows. Wire facts, like `cast_v2::guess_content_type`.
pub fn media_type(ext: &str) -> Option<&'static str> {
    Some(match ext.to_ascii_lowercase().as_str() {
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" | "opus" => "audio/ogg",
        "flac" => "audio/flac",
        "m4a" | "aac" => "audio/mp4",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => return None,
    })
}

/// `apkmedia:<name>` → the URL `device_address` can fetch it at.
///
/// The address is this host's own on the route to the device — the kernel's
/// answer to "which interface would reach it", asked with a UDP `connect`
/// that sends nothing. That is the one address the device can certainly reach
/// us at, whichever address the browser happened to use.
pub fn url_for(value: &str, device_address: &str) -> Option<String> {
    let name = value.trim().strip_prefix(SCHEME)?;
    if !valid_name(name) {
        return None;
    }
    let config = media_config();
    let ip: IpAddr = device_address.parse().ok()?;
    let probe = UdpSocket::bind(if ip.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" }).ok()?;
    probe.connect(SocketAddr::new(ip, 9)).ok()?;
    let local = probe.local_addr().ok()?.ip();
    let host = match local {
        IpAddr::V6(v6) => format!("[{v6}]"),
        IpAddr::V4(v4) => v4.to_string(),
    };
    Some(format!("http://{host}:{}/media/{name}", config.port))
}

/// Blocking: the bus half and the HTTP half. Run on its own thread.
///
/// Neither half returning is a reason to restart the whole plugin — browse and
/// control are fine without it — so a failure here is said and then parked.
pub fn run_media_agent(mqtt_host: &str, mqtt_port: u16) {
    let config = media_config().clone();
    if config.port == 0 || config.dir.as_os_str().is_empty() {
        println!("ℹ️  [CAST-MEDIA] no media_port/media_dir in config.ini — file drop is off");
        park();
    }
    if let Err(e) = std::fs::create_dir_all(&config.dir) {
        println!("⚠️  [CAST-MEDIA] cannot use {}: {e} — file drop is off", config.dir.display());
        park();
    }
    {
        let config = config.clone();
        std::thread::spawn(move || serve(&config));
    }

    let root = apkaudio_contracts::topics::protocols(crate::PROTO, &["Media"])
        .expect("`chromecast` and `Media` are plain segments");
    let upload_prefix = format!("{root}/Upload/");
    let (client, mut connection) = apk_plugin_runner::session::Session::new("chromecast", "media")
        .to(mqtt_host, mqtt_port)
        .capacity(8)
        .max_packet(config.max_bytes + 64 * 1024)
        .connect();
    if let Err(e) = client.subscribe(format!("{upload_prefix}+"), rumqttc::QoS::AtLeastOnce) {
        println!("⚠️  [CAST-MEDIA] could not subscribe: {e}");
        park();
    }
    println!(
        "🚀 [CAST-MEDIA] uploads on {upload_prefix}+ → {} · served read-only on {}:{}",
        config.dir.display(),
        config.bind,
        config.port
    );

    let mut backoff = apkaudio_contracts::broker_backoff::Backoff::new();
    for event in connection.iter() {
        apk_plugin_runner::tick();
        let Some(event) = apkaudio_contracts::broker_backoff::step(
            "chromecast:media", &mut backoff, event, apk_plugin_runner::session::is_refusal) else {
            continue;
        };
        let rumqttc::Event::Incoming(rumqttc::Packet::Publish(publish)) = event else { continue };
        let Some(name) = publish.topic.strip_prefix(&upload_prefix) else { continue };
        if publish.retain || publish.payload.is_empty() {
            continue;
        }
        let name = name.to_string();
        let answer = match store(&config, &name, &publish.payload) {
            Ok(bytes) => {
                println!("📥 [CAST-MEDIA] stored {name} ({bytes} bytes)");
                ("Stored", format!(r#"{{"bytes":{bytes}}}"#))
            }
            Err(why) => {
                println!("⚠️  [CAST-MEDIA] refused {name}: {why}");
                ("Refused", format!(r#"{{"reason":"{}"}}"#, why.replace('"', "'")))
            }
        };
        apk_plugin_runner::loopback::published(client.try_publish(
            format!("{root}/{}/{name}", answer.0),
            rumqttc::QoS::AtLeastOnce,
            false,
            answer.1.into_bytes(),
        ).is_ok());
    }
}

fn park() -> ! {
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}

/// Write one upload, then prune to `keep`. Written to a temporary name and
/// renamed, so the HTTP half never serves half a file.
fn store(config: &MediaConfig, name: &str, bytes: &[u8]) -> Result<usize, String> {
    if !valid_name(name) {
        return Err("not an <id>.<media extension> name".to_string());
    }
    if bytes.len() > config.max_bytes {
        return Err(format!("{} bytes is over media_max_mb", bytes.len()));
    }
    let target = config.dir.join(name);
    let partial = config.dir.join(format!(".{name}.part"));
    std::fs::write(&partial, bytes).map_err(|e| e.to_string())?;
    std::fs::rename(&partial, &target).map_err(|e| e.to_string())?;
    prune(&config.dir, config.keep);
    Ok(bytes.len())
}

/// Keep the newest `keep` stored files; delete the rest, oldest first.
fn prune(dir: &Path, keep: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_str().is_some_and(valid_name))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, old) in files.into_iter().skip(keep) {
        let _ = std::fs::remove_file(old);
    }
}

// ── the read-only HTTP half ─────────────────────────────────────────────────

fn serve(config: &MediaConfig) {
    let listener = match TcpListener::bind((config.bind.as_str(), config.port)) {
        Ok(l) => l,
        Err(e) => {
            println!("⚠️  [CAST-MEDIA] cannot listen on {}:{}: {e} — stored files cannot be fetched", config.bind, config.port);
            return;
        }
    };
    for stream in listener.incoming().flatten() {
        let dir = config.dir.clone();
        std::thread::spawn(move || {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(60)));
            let _ = answer(stream, &dir);
        });
    }
}

/// What a request asked for.
#[derive(Debug, PartialEq)]
struct Request {
    head: bool,
    name: Option<String>,
    range: Option<(u64, Option<u64>)>,
}

fn parse_request(lines: &[String]) -> Option<Request> {
    let mut first = lines.first()?.split_whitespace();
    let method = first.next()?;
    let path = first.next()?;
    let head = match method {
        "GET" => false,
        "HEAD" => true,
        _ => return Some(Request { head: false, name: None, range: None }),
    };
    let path = path.split('?').next().unwrap_or("");
    let name = path.strip_prefix("/media/").filter(|n| valid_name(n)).map(str::to_string);
    let range = lines.iter().skip(1).find_map(|l| {
        let (k, v) = l.split_once(':')?;
        if !k.trim().eq_ignore_ascii_case("range") {
            return None;
        }
        let spec = v.trim().strip_prefix("bytes=")?;
        let (start, end) = spec.split_once('-')?;
        Some((start.trim().parse().ok()?, end.trim().parse().ok()))
    });
    Some(Request { head, name, range })
}

fn answer(stream: TcpStream, dir: &Path) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut lines = Vec::new();
    let mut total = 0;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        total += line.len();
        let line = line.trim_end().to_string();
        if line.is_empty() || total > 16 * 1024 {
            break;
        }
        lines.push(line);
    }
    let mut out = stream;
    let Some(req) = parse_request(&lines) else { return Ok(()) };
    let Some(name) = req.name else {
        return status_only(&mut out, "404 Not Found");
    };
    let path = dir.join(&name);
    let Ok(mut file) = std::fs::File::open(&path) else {
        return status_only(&mut out, "404 Not Found");
    };
    let size = file.metadata()?.len();
    let kind = name.rsplit_once('.').and_then(|(_, e)| media_type(e)).unwrap_or("application/octet-stream");

    let (status, start, end) = match req.range {
        Some((start, end)) if start < size => {
            let end = end.unwrap_or(size - 1).min(size - 1);
            if end < start {
                return status_only(&mut out, "416 Range Not Satisfiable");
            }
            ("206 Partial Content", start, end)
        }
        Some(_) => return status_only(&mut out, "416 Range Not Satisfiable"),
        None => ("200 OK", 0, size.saturating_sub(1)),
    };
    let length = if size == 0 { 0 } else { end - start + 1 };
    let mut head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {length}\r\nAccept-Ranges: bytes\r\n\
         Access-Control-Allow-Origin: *\r\nCache-Control: no-store\r\nConnection: close\r\n"
    );
    if status.starts_with("206") {
        head.push_str(&format!("Content-Range: bytes {start}-{end}/{size}\r\n"));
    }
    head.push_str("\r\n");
    out.write_all(head.as_bytes())?;
    if !req.head && length > 0 {
        file.seek(SeekFrom::Start(start))?;
        std::io::copy(&mut file.take(length), &mut out)?;
    }
    out.flush()
}

fn status_only(out: &mut TcpStream, status: &str) -> std::io::Result<()> {
    out.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_id_and_a_media_extension_is_a_name() {
        assert!(valid_name("a1b2c3d4.jpg"));
        assert!(valid_name("drop-2026_10-31.MP4"));
        for bad in ["../etc/passwd", "a1b2c3.exe", "short.jpg", "a1b2c3d4", "a1b2/c3d4.jpg", ".a1b2c3d4.jpg.part", "a1b2 c3d4.png"] {
            assert!(!valid_name(bad), "{bad}");
        }
    }

    #[test]
    fn a_request_names_one_stored_file_and_its_range() {
        let req = parse_request(&["GET /media/a1b2c3d4.mp4 HTTP/1.1".into(), "Range: bytes=100-".into()]).unwrap();
        assert_eq!(req, Request { head: false, name: Some("a1b2c3d4.mp4".into()), range: Some((100, None)) });
        let req = parse_request(&["HEAD /media/a1b2c3d4.png?x=1 HTTP/1.1".into()]).unwrap();
        assert!(req.head && req.name.is_some());
        assert_eq!(parse_request(&["GET /media/../../x.jpg HTTP/1.1".into()]).unwrap().name, None);
        assert_eq!(parse_request(&["PUT /media/a1b2c3d4.jpg HTTP/1.1".into()]).unwrap().name, None);
    }

    #[test]
    fn the_store_keeps_the_newest_and_refuses_the_oversized() {
        let dir = std::env::temp_dir().join(format!("apk-cast-media-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let config = MediaConfig { port: 0, bind: "127.0.0.1".into(), dir: dir.clone(), max_bytes: 8, keep: 2 };
        for (i, name) in ["aaaaaa01.jpg", "aaaaaa02.jpg", "aaaaaa03.jpg"].iter().enumerate() {
            store(&config, name, &[i as u8; 4]).unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }
        let mut left: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left, ["aaaaaa02.jpg", "aaaaaa03.jpg"]);
        assert!(store(&config, "aaaaaa04.jpg", &[0; 9]).is_err());
        assert!(store(&config, "../x.jpg", &[0; 1]).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_stored_file_resolves_to_this_hosts_address_toward_the_device() {
        let url = url_for("apkmedia:a1b2c3d4.jpg", "127.0.0.1").unwrap();
        assert!(url.starts_with("http://127.0.0.1:") && url.ends_with("/media/a1b2c3d4.jpg"), "{url}");
        assert_eq!(url_for("https://host/a.jpg", "127.0.0.1"), None);
        assert_eq!(url_for("apkmedia:../x.jpg", "127.0.0.1"), None);
    }

    #[test]
    fn the_shipped_config_turns_file_drop_on() {
        let c = media_config();
        assert!(c.port > 0 && !c.dir.as_os_str().is_empty() && c.max_bytes > 0 && c.keep > 0);
    }
}
