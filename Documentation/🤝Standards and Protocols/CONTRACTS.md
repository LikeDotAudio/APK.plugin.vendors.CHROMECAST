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

*Part of APK.audio. MIT Licence.*
