# Architecture — PLUGIN.CHROMECAST

How to use it and how it works inside. The repo [README](../../README.md) has the topic, verb and config tables; this page is the map of the code. Paths are under `SRC/Discovery:ChromeCast/`.

← [Manual and Artifacts](INDEX.md) · [Wiki home](../README.md)

## Using it

1. Start it on a node with the `vendors` role (DockTor `K8:runner.py up`), or alone: `COMPOSE_PROFILES=vendors docker compose -f 'PODS/POD.THICK/PLUGINS/PLUGIN.CHROMECAST/Docker/docker-compose.yml' up -d`.
2. Devices appear under `APK.audio/System/Protocols/chromecast/Device/<category>/<name>/…` as they resolve, restated every 30 s; each also presents a panel at `APK.audio/System/Gui/Panels/<key>` (from `gui/chromecast/chromecast.json`).
3. Drive one by publishing to `…/Device/<category>/<name>/Control/<Verb>`: `Volume` 0–100, `Mute`, `Play`, `Pause`, `Stop`, `Next`, `Previous`, `AppId` + `Launch`, `Quit`, `MediaUrl` + `Load` or `Chime`. Gang every device with `…/chromecast/Group/All/Control/{Volume,Mute}` (live only; Cast speaker groups skipped).

## Entry point

`src/bin/apk-chromecast.rs` — `apk_plugin_runner::main!(token = "chromecast", lib = apkaudio_chromecast, run = [run_browse_agent, run_control_agent], panels = [chromecast])`.

## Inside

| File | Role |
|---|---|
| `src/lib.rs` | `run_browse_agent`: browses `_googlecast._tcp`, turns TXT keys (`fn`, `md`, `id`, `ve`, `ca`, `rs`) into 15 named fields (`DEVICE_KEYS`), categorises, publishes through `say`, restates every `RESTATE`, reports presence, and hands endpoints to control (`remember_endpoint`). |
| `src/control.rs` | `run_control_agent`: subscribes `…/Device/#` and `…/Group/#` (ganged `All` Volume/Mute fanned out by `group_members`), keeps the fallback address book plus remembered `AppId`/`MediaUrl`, opens one `CastSession` per device on its first command, pumps every session on a heartbeat thread, maps verbs to Cast messages (`handle_control`). |
| `src/cast_v2.rs` | Hand-rolled Cast V2: length-prefixed protobuf `CastMessage` over TLS (rustls/ring), connection/heartbeat/receiver/media namespaces, `connect`, `load`, `chime`, `guess_content_type`. |
| `src/self_test.rs` | Own-depth checks, no socket. |
| `config.ini`, `gui/` | Module config (compiled in), panel manifest and template. |
| `../Chromecast/` | The research crate `apkaudio-google-cast` (`cast-menu`, `cast-agent`), its own workspace; built and run by nothing. |

## Data flow

```
 mDNS _googlecast._tcp ─▶ TXT → fields, categorise ─▶ say() …/Device/<cat>/<name>/<field>  (QoS 0, restated 30 s)
                                                  ├─▶ presence (retained, by Cast id)   └─▶ panel Gui/Panels/<key>
                                                  └─▶ remember_endpoint(<cat>/<name>) ─┐
 console ─▶ …/Control/<Verb> ─▶ handle_control ─▶ endpoint_of ◀──────────────────────────┘ (else bus-learned book)
                             ─▶ CastSession (TLS :8009) ─▶ receiver / media namespace;  heartbeat thread pumps every 5 s
```

## Tests

`cd PODS/POD.THICK/DISCOVERY.Engine/SRC && cargo test -p apkaudio-chromecast` — 23 tests. Checked 2026-10-30: 23 passed. The research crate tests in its own workspace: `cargo test --manifest-path SRC/Chromecast/Cargo.toml`.
