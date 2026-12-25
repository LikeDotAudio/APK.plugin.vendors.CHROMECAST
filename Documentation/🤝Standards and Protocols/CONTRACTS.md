# PLUGIN.CHROMECAST contracts

← [Standards and Protocols](INDEX.md) · [Wiki home](../README.md) · [Repo README](../../README.md)

Every contract that this code keeps. Paths without a prefix are under `SRC/Discovery.ChromeCast/`.

## MQTT topics

Root: `APK.audio/System/Protocols/chromecast`, built by `topics::protocols` (`src/lib.rs:144`, `:153`).

| Topic under the root | Direction | Retained | Payload | Kept by |
|---|---|---|---|---|
| `Device/{category}/{name}/{field}` | publish | no, restated every 30 s | one text value; `field` is one of the 15 `DEVICE_KEYS` | `src/lib.rs:161`, `:174` |
| `Device/{category}/{name}/{status}` | publish | no, restated every 5 s | `cast_app`, `cast_app_id`, `volume_level`, `muted`, `player_state`, `position`, `duration`, `now_playing`, `media_session` | `src/control.rs:187`, `:797` |
| `Device/{category}/{name}/Control/{Verb}` | subscribe | a retained press is ignored | number, `true`/`on`, text, or `{"value": …}` | `src/control.rs:104`, `:412` |
| `Group/All/Control/{Volume,Mute}` | subscribe | live only | 0 to 100, or on/off; skips `Speaker_Group` | `src/control.rs:221`, `:276` |
| `Media/Upload/<id>.<ext>` | subscribe, QoS 1 | never | file bytes | `src/media.rs:152` |
| `Media/Stored/<id>.<ext>`, `Media/Refused/<id>.<ext>` | publish | no | `{"bytes": n}` or `{"reason": …}` | `src/media.rs` |

`{category}` is one of `Speaker`, `Video_Cast`, `Smart_Display`, `Speaker_Group`, `Cast_Device` (`src/lib.rs:268`).

### Control verbs

The list is `CONTROL_VERBS`, 18 entries, at `src/control.rs:103`: `Volume`, `Mute`, `Play`, `Pause`, `Stop`, `Next`, `Previous`, `Seek`, `Load`, `Launch`, `Quit` and the text and action verbs `Cast`, `ContentType`, `Status`, `Announce`, `AppId`, `MediaUrl`, `Chime`. `Volume` and `Mute` are levels. Each other verb is a press: it acts only when it is live and truthy (`src/control.rs:553`). A write to `…/Write` is refused (`src/control.rs:360`).

## HTTP

| Route | Method | Port | Notes | Kept by |
|---|---|---|---|---|
| `/media/<id>.<ext>` | `GET`, `HEAD` | `media_port` 8140 on `media_bind` 0.0.0.0 | byte ranges; no listing, no write method | `src/media.rs` |

`apkmedia:<id>.<ext>` is the local scheme for a stored file (`src/media.rs:79`). A name is valid only as 6 to 64 characters of `[A-Za-z0-9_-]` plus a known media extension (`src/media.rs:83`).

## Configuration keys (`config.ini`, `[chromecast]`)

`raise` = `on-sighting`, `enabled`, `service_type`, `domain`, `presence_protocols`, `presence_inactive_after_s`, `panels_expire_after_s`, `tts_url`, `tts_lang`, `tts_max_chars`, `announce_level`, `announce_max_s`, `media_port`, `media_bind`, `media_dir`, `media_max_mb`, `media_keep`. `agent.toml` `[config] reads` lists all of them.

## Cast V2 (the external protocol)

| Item | Value | Kept by |
|---|---|---|
| Transport | TLS to the advertised port (default 8009), length-prefixed protobuf `CastMessage`, frame limit 1 MiB | `src/cast_v2.rs:94` |
| Namespaces | `urn:x-cast:com.google.cast.tp.connection`, `.tp.heartbeat`, `.receiver`, `.media` | `src/cast_v2.rs:74` |
| Heartbeat | every 5 s | `src/cast_v2.rs:81` |
| Default app | `CC1AD845` | `src/cast_v2.rs:102` |
| Discovery | mDNS `_googlecast._tcp.local.`; TXT `fn`, `md`, `id`, `ve`, `ca`, `rs` | `src/lib.rs:96` |
| YouTube | receiver `233637DE`, `urn:x-cast:com.google.youtube.mdx`, the YouTube lounge over HTTPS | `src/youtube.rs` |

## Shared runner contracts

The binary is built on `apk-plugin-runner` (the `APK.plugin.SDK` repository). The runner keeps these contracts for this module. File paths are those of the monorepo engine tree.

| Contract | Value | Kept by |
|---|---|---|
| Broker | `MQTT_HOST`, `MQTT_PORT`, `APK_MQTT_USERNAME`, `APK_MQTT_PASSWORD` | `DISCOVERY.Engine/SRC/RUNNER/src/lib.rs:363` (usage text), `Docker/plugin-base.yml` |
| Config, retained | `APK.audio/System/Protocols/chromecast/config` (the compiled-in `config.ini` as JSON), `/status` = `online`, `/host` on a broker the bench owns | `DISCOVERY.Engine/SRC/RUNNER/src/wire.rs:181` |
| Last will, retained | `APK.audio/System/Protocols/chromecast/incoming/state` = `unavailable` | `DISCOVERY.Engine/SRC/RUNNER/src/wire.rs:36` |
| Tick | `APK.audio/System/Protocols/chromecast/incoming/telemetry`: `uptime_s`, `pid`, `last_tick_age_s`, `image_rev`, `counters` | `DISCOVERY.Engine/SRC/RUNNER/src/lib.rs:409` |
| API description | `APK.audio/System/Protocols/chromecast/incoming/api` (retained); asked again on `APK.audio/System/Protocols/chromecast/outgoing/api_get` | `DISCOVERY.Engine/SRC/RUNNER/src/api.rs:262`, `wire.rs:152` |
| Self test | `APK.audio/System/Protocols/chromecast/outgoing/selftest` and `/outgoing/selftest_run`; the result comes back in the `incoming/` family | `DISCOVERY.Engine/SRC/RUNNER/src/wire.rs:159`, `wire.rs:337` |
| Override | `APK_PLUGIN_CONFIG` = a `config.ini` file that replaces the compiled-in one | `DISCOVERY.Engine/SRC/RUNNER/src/group.rs:34` |
| Watchdog | `APK_PLUGIN_STALL_SECS` (default 120), `APK_PLUGIN_DRAIN_SECS` (default 8), `APK_POD` | `DISCOVERY.Engine/SRC/RUNNER/src/lib.rs:369` |
| Command line | no arguments runs; `--help`, `--version` print and exit; anything else exits 2 | `DISCOVERY.Engine/SRC/RUNNER/src/lib.rs:355` |
| Disable | `enabled = false` in the module section: the process idles and reports `stub`, "disabled in config" | `DISCOVERY.Engine/SRC/RUNNER/src/lib.rs:446` |
| Health check | `apk-plugin-health` reads the file the tick writes | `DISCOVERY.Engine/Docker/plugin-base.yml` |
| Loopback telemetry | `GET /status` and `GET /telemetry` on `127.0.0.1:8196`; `APK_TELEMETRY_PORT` moves it, `0` turns it off | `SRC` `agent.toml` `[telemetry]`, `DISCOVERY.Engine/SRC/RUNNER/src/loopback.rs:53` |
| Presence, retained | `APK.audio/Discovery/chromecast/{deviceId}`, plus a `presence_topic` leaf beside each device | `DISCOVERY.Engine/SRC/RUNNER/src/presence/mod.rs:4` |
| Device panels, retained | `APK.audio/System/Gui/Panels/<key>`, built from `gui/manifest.json` and its template | `DISCOVERY.Engine/SRC/RUNNER/src/panels.rs:92` |

## Additions from the line-by-line audit

Paths follow the convention at the top of this page.

### Bus behaviour

| Contract | Detail | Kept at |
|---|---|---|
| Subscriptions | `{Device}/#` and `{Group}/#`, QoS 1 | `src/control.rs:206-221` |
| Reads of own tree | retained `Device/{category}/{name}/addresses` and `/port`; port 0 means 8009 | `src/control.rs:311`, `:318`, `:582` |
| Press rules | `Volume`, `Mute`: act also when retained. `Seek`: number, not retained. `Cast`, `Announce`: not retained, not empty. Other verbs: not retained, truthy (`true`, `on`, not zero). Group: live `Volume`, `Mute` only, group `All` only | `src/control.rs:411-427`, `:434-501`, `:544-553` |
| Stored per device | `AppId`, `MediaUrl`, `ContentType` | `src/control.rs:520-533` |
| Status leaves | QoS 0, not retained; empty text when the session drops; `volume_level` 0 to 100; `position`, `duration` with one decimal | `src/control.rs:785-806` |
| TTS URL | template with `{lang}` and `{text}`; limit `tts_max_chars` | `src/control.rs:152-160` |
| Presence sighting | kind `chromecast`, serial = cast id, firmware = TXT `ve` | `src/lib.rs:541-562` |

### Media upload and HTTP

| Contract | Detail | Kept at |
|---|---|---|
| Upload subscription | `Media/Upload/+`, QoS 1; maximum packet `media_max_mb` + 64 KB; retained or empty is ignored | `src/media.rs:158-160`, `:180` |
| Replies | `Stored` `{"bytes": n}`, `Refused` `{"reason": …}`, QoS 1 | `src/media.rs:184-199` |
| Files | name `[A-Za-z0-9_-]{6..64}.<ext>`; written as `.{name}.part` then renamed; the newest `media_keep` files stay | `src/media.rs:83-106`, `:218-236` |
| HTTP | `GET`, `HEAD`; Range gives 206 or 416; 404; headers `Access-Control-Allow-Origin: *`, `Cache-Control: no-store`, `Connection: close`; header limit 16 KB; timeouts 10 s and 60 s | `src/media.rs:242-348` |
| `apkmedia:` URL | becomes `http://{local ip}:{port}/media/{name}` | `src/media.rs:116-130` |
| Volume | `apk-audio-chromecast-media` at `/var/lib/apkaudio/chromecast` | `Docker/docker-compose.yml:45-52` |

### Cast and YouTube wire

| Contract | Detail | Kept at |
|---|---|---|
| Framing | 4-byte big-endian length; TLS certificate not verified; sender `sender-apkaudio`, receiver `receiver-0` | `src/cast_v2.rs:68-72`, `:216`, `:556` |
| Messages | `CONNECT`, `PING`, `PONG`, `GET_STATUS`, `SET_VOLUME`, `LAUNCH`, `STOP`; media `LOAD`, `SEEK`, `QUEUE_NEXT`, `QUEUE_PREV`; `getMdxSessionStatus` | `src/cast_v2/receiver.rs:12-69`, `src/cast_v2/media.rs`, `src/cast_v2/lounge.rs:32` |
| YouTube lounge | `get_lounge_token_batch`, `bc/bind`, header `X-YouTube-LoungeId-Token`, `setPlaylist` | `src/youtube.rs:39-41`, `:135-141`, `:165` |
| Link forms | `parse_link` | `src/youtube.rs:59-102` |
| Library exports | `run_browse_agent`, `run_control_agent`, `run_media_agent`; modules `cast_v2`, `control`, `youtube`, `media` | `src/lib.rs` |

## Audit coverage

**Read line by line** (17 files): `.gitignore`, `Docker/docker-compose.yml`, `SRC/Discovery.ChromeCast/Cargo.toml`, `SRC/Discovery.ChromeCast/agent.toml`, `SRC/Discovery.ChromeCast/config.ini`, `SRC/Discovery.ChromeCast/gui/manifest.json`, `SRC/Discovery.ChromeCast/src/bin/apk-chromecast.rs`, `SRC/Discovery.ChromeCast/src/cast_v2.rs`, `SRC/Discovery.ChromeCast/src/cast_v2/announce.rs`, `SRC/Discovery.ChromeCast/src/cast_v2/lounge.rs`, `SRC/Discovery.ChromeCast/src/cast_v2/media.rs`, `SRC/Discovery.ChromeCast/src/cast_v2/receiver.rs`, `SRC/Discovery.ChromeCast/src/control.rs`, `SRC/Discovery.ChromeCast/src/lib.rs`, `SRC/Discovery.ChromeCast/src/media.rs`, `SRC/Discovery.ChromeCast/src/self_test.rs`, `SRC/Discovery.ChromeCast/src/youtube.rs`.

Limit of that reading: blank lines, comment-only `//` lines, lines that hold only a closing bracket, and inline `#[cfg(test)]` modules were left out. A line was cut at 300 characters.

**Scanned by script only** for widget types and topics: `SRC/Discovery.ChromeCast/gui/chromecast/chromecast.json`.

**Not read:** `.github/workflows/ci.yml`, `SRC/Discovery.ChromeCast/src/cast_v2/tests.rs`.

*Part of APK.audio. MIT Licence.*
