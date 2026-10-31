# 🔍 Architecture audit — PLUGIN.CHROMECAST (2026-10-30)

Audited against the APK.audio multi-repo architecture standard: coupling, boundaries, duplication, contracts.
← [Audits](INDEX.md) · Improvements: [🛣Roadmap/IMPROVEMENTS.md](../%F0%9F%9B%A3Roadmap/IMPROVEMENTS.md)

## Bounded context
Google Cast devices on the LAN: mDNS browse of `_googlecast._tcp`, Cast V2 control (volume, mute) and a retained per-device panel. Rust, two crates, ~6,450 lines: `SRC/Discovery:ChromeCast` (`apkaudio-chromecast`, the shipped `Plugin-CHROMECAST` container, built by the DISCOVERY.Engine plugin workspace) and `SRC/Chromecast` (`apkaudio-google-cast`, a standalone `rust_cast`-based status/control agent and terminal menu, not in any image).

Sampled: both `Cargo.toml`s, `Docker/docker-compose.yml`, `.github/workflows/ci.yml` and the SDK's `plugin-ci.yml` it calls, `src/bin/apk-chromecast.rs`, `Discovery:ChromeCast/src/lib.rs` (topics, contracts use), `self_test.rs`, `config.ini`, `Chromecast/src/lib.rs`, `Chromecast/src/mqtt.rs`, `Chromecast/src/discovery.rs`; test counts across all `.rs` files.

## Context map
| Talks to | How (topic / endpoint / file / import) | Relationship |
|---|---|---|
| APK.plugin.SDK (`apk-plugin-runner`, `apkaudio-contracts`) | git dependency, `tag = "sdk-v0.5"` | Conformist (Shared Kernel via versioned SDK) |
| APK.plugin.protocol.MAC_LOOKUP | git dependency pinned by `rev` | Customer–Supplier |
| DISCOVERY.Engine | compose `extends: ../../../DISCOVERY.Engine/Docker/plugin-base.yml`; engine workspace member via symlink `DISCOVERY.Engine/SRC/members/PLUGIN.CHROMECAST → …/SRC/Discovery:ChromeCast` | Customer–Supplier (engine builds and hosts the image) |
| MQTT bus — discovery | retained `APK.audio/System/Protocols/chromecast/Device/…` (derived from `apkaudio_contracts::topics`) | Published Language |
| MQTT bus — panels / self-test | `APK.audio/System/Gui/Panels/<key>` via runner `panels = [chromecast]`; self-test via `apkaudio_contracts::baremetal_io::module_incoming` | Published Language |
| Cast hardware | Cast V2 TLS :8009 — hand-rolled in `cast_v2.rs` (prost + rustls); the `rust_cast` research crate is retired | Anti-Corruption Layer |
| `apk-audio-logs` volume | bind to `${APKAUDIO_REPO}/Documentation/LOGS` | Customer–Supplier (Log STORAGE) |

## Scorecard
| Category | Score (0–3) | Finding |
|---|---|---|
| Coupling & Cohesion | 3 | Dependencies versioned (SDK tag, MAC_LOOKUP rev); the compose `extends` and engine `members/` symlink are the recorded house pattern. |
| Boundary Integrity | 3 | Cast V2 sits behind `cast_v2.rs`/`control.rs`; contracts and the bus session come from the SDK/runner; no `rust_cast` types anywhere. |
| Duplication Control | 3 | One Cast V2 implementation, one `_googlecast._tcp` browser, one topic tree; session and unkept verbs are the runner's. |
| Testing & Contracts | 3 | 27 tests incl. the self test, the unkept policy and the panel held against the published leaves and obeyed verbs; CI via the SDK's `plugin-ci.yml`. |
| Change management | 3 | SDK pinned by tag in code and CI (`@sdk-v0.5`); the retired crate is one checkout away (`ce90ef8`). |
Score key: 3 meets the standard · 2 minor gaps · 1 significant gaps · 0 absent / violated.

## Findings
1. **Good — shipped plugin is thin over the SDK.** [SRC/Discovery:ChromeCast/src/bin/apk-chromecast.rs](../../SRC/Discovery:ChromeCast/src/bin/apk-chromecast.rs) is a 16-line `apk_plugin_runner::main!` with two run halves and one panel; topics are derived from `apkaudio_contracts::topics`, the sessions are the runner's `Session`.
2. **Good — tunables in config.ini.** [SRC/Discovery:ChromeCast/config.ini](../../SRC/Discovery:ChromeCast/config.ini) carries service type, domain and presence timers; `self_test.rs` compiles it in and checks the section name matches the bus module.
3. **Good — self-description.** Container labels (`audio.apk.purpose*`, `audio.apk.endpoint.1`) describe the plugin to DockTor without a list; the bus self-description at `incoming/api` is provided by the runner.

Findings 3–6 of the 2026-10-30 audit (two Cast V2 stacks, two browsers/roots, compose coupling, CI pin) are delivered or recorded as kept by design — see [🌍Publishing/DELIVERY.md](../%F0%9F%8C%8DPublishing/DELIVERY.md).

**Needs owner:** repin `apkaudio-maclookup` from `rev = "7ba39dd…"` to `tag = "maclookup-v0.2.0"` once the owner pushes LIB.MAC_LOOKUP and publishes that tag (W03 handoff). Workspace builds already get the new cache and `Mac` through the engine `[patch]`; only a standalone build waits on the tag.
