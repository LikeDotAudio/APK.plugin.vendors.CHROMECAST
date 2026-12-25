# Architecture — PLUGIN.CHROMECAST

How to use it and how it works inside. The repo [README](../../README.md) has the topic, verb and config tables; this page is the map of the code. Paths are under `SRC/Discovery.ChromeCast/`.

← [Manual and Artifacts](INDEX.md) · [Wiki home](../README.md)

## Using it

1. Start it on a node with the `vendors` role (DockTor `K8.runner.py up`), or alone: `COMPOSE_PROFILES=vendors docker compose -f 'PODS/POD.THICK/PLUGINS/PLUGIN.CHROMECAST/Docker/docker-compose.yml' up -d`.
2. Devices appear under `APK.audio/System/Protocols/chromecast/Device/<category>/<name>/…` as they resolve, restated every 30 s; each also presents a panel at `APK.audio/System/Gui/Panels/<key>` (from `gui/chromecast/chromecast.json`).
3. Drive one by publishing to `…/Device/<category>/<name>/Control/<Verb>`: `Volume` 0–100, `Mute`, `Play`, `Pause`, `Stop`, `Next`, `Previous`, `AppId` + `Launch`, `Quit`, `MediaUrl` (+ optional `ContentType`) + `Load` or `Chime`, `Seek`, `Status`, and `Cast` — one link, YouTube / YouTube Music through YouTube's lounge (`src/youtube.rs`) or any other URL as a `LOAD`. Live status (`cast_app`, `volume_level`, `muted`, `player_state`, `position`, `duration`, `now_playing`, …) is published unkept beside the discovery fields while a session is open. Gang every device with `…/chromecast/Group/All/Control/{Volume,Mute}` (live only; Cast speaker groups skipped).

## Entry point

`src/bin/apk-chromecast.rs` — `apk_plugin_runner::main!(token = "chromecast", lib = apkaudio_chromecast, run = [run_browse_agent, run_control_agent, run_media_agent], panels = [chromecast])`.

## Inside

| File | Role |
|---|---|
| `src/lib.rs` | `run_browse_agent`: browses `_googlecast._tcp`, turns TXT keys (`fn`, `md`, `id`, `ve`, `ca`, `rs`) into 15 named fields (`DEVICE_KEYS`), categorises, publishes through `apk_plugin_runner::unkept::say` on the runner `Session`, restates every `RESTATE`, reports presence, and hands endpoints to control (`remember_endpoint`). |
| `src/control.rs` | `run_control_agent`: subscribes `…/Device/#` and `…/Group/#` (ganged `All` Volume/Mute fanned out by `group_members`), keeps the fallback address book plus remembered `AppId`/`MediaUrl`, opens one `CastSession` per device on its first command, pumps every session on a heartbeat thread, maps verbs to Cast messages (`handle_control`). |
| `src/cast_v2.rs` | Hand-rolled Cast V2: length-prefixed protobuf `CastMessage` over TLS (rustls/ring), connection/heartbeat/receiver/media namespaces, `connect`, `load`, `seek`, `chime`, `youtube_screen`, `guess_content_type`; tracks the running app and its `MEDIA_STATUS` (`status()`). |
| `src/youtube.rs` | YouTube / YouTube Music links: `parse_link`, then the lounge handshake (`get_lounge_token_batch` → `bc/bind` → `setPlaylist`) over `ureq`. Not a published Google API — when it breaks, the log names the step. |
| `src/self_test.rs` | Own-depth checks, no socket. |
| `config.ini`, `gui/` | Module config (compiled in), panel manifest and template. |

## Data flow

```
 mDNS _googlecast._tcp ─▶ TXT → fields, categorise ─▶ say() …/Device/<cat>/<name>/<field>  (QoS 0, restated 30 s)
                                                  ├─▶ presence (retained, by Cast id)   └─▶ panel Gui/Panels/<key>
                                                  └─▶ remember_endpoint(<cat>/<name>) ─┐
 console ─▶ …/Control/<Verb> ─▶ handle_control ─▶ endpoint_of ◀──────────────────────────┘ (else bus-learned book)
                             ─▶ CastSession (TLS :8009) ─▶ receiver / media namespace;  heartbeat thread pumps every 5 s
```

## Tests

`cd PODS/POD.THICK/DISCOVERY.Engine/SRC && cargo test -p apkaudio-chromecast` — 27 tests. Checked 2026-10-30: 27 passed (incl. `the_panel_binds_only_what_is_published_and_obeyed`). The `rust_cast` research crate `SRC/Chromecast` was retired 2026-10-30; restore with `git checkout ce90ef8 -- SRC/Chromecast`.

## Split modules and the media agent

`cast_v2.rs` holds the connection; `cast_v2/receiver.rs`, `cast_v2/media.rs`, `cast_v2/announce.rs` and `cast_v2/lounge.rs` hold one channel or feature each (ROAD-3758). `src/media.rs` is the third agent, `run_media_agent`: uploads in over the bus, read-only HTTP out on `media_port` (8140).
