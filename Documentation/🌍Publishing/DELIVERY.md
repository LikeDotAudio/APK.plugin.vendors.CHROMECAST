# Delivery — PLUGIN.CHROMECAST

How it is built, tested and shipped, and where it lands.

← [Publishing](INDEX.md) · [Wiki home](../README.md)

## Build

- **No Dockerfile of its own.** `apk-chromecast` is built into the shared plugin image `apk-plugins:local` by `PODS/POD.THICK/DISCOVERY.Engine/Docker/Dockerfile` (`cargo build --release --locked --bins --keep-going` over the `DISCOVERY.Engine/SRC` workspace, which lists `../../PLUGINS/PLUGIN.CHROMECAST/SRC/Discovery.ChromeCast`). A crate that fails to compile becomes a sleeping stub listed in `/usr/local/bin/FAILED`. The panel files under `gui/` are compiled into the binary.
- The `rust_cast` research crate `SRC/Chromecast` (`apkaudio-google-cast`) was in no image and is retired (2026-10-30, restorable from `ce90ef8`).

## Test

By hand, before a push, and by `.github/workflows/ci.yml` (`plugin-ci.yml@sdk-v0.9`):

```sh
cd PODS/POD.THICK/DISCOVERY.Engine/SRC
cargo test -p apkaudio-chromecast
```

`python3 .apk.scripts/smoke.py PODS/POD.THICK/PLUGINS/PLUGIN.CHROMECAST` writes [SMOKE.md](../%F0%9F%A7%A9Manual%20and%20Artifacts/SMOKE.md): is HEAD pushed, is `Plugin-CHROMECAST` up and healthy.

## Ship

- **Where it lands:** container `Plugin-CHROMECAST` in the compose project `apk-audio`, host networking, started by DockTor when a node declares the `vendors` role; `DISCOVERY.Engine/Docker/docker-compose.yml` `include:`s `Docker/docker-compose.yml`.
- **No port, no volume** beyond the shared log and OUI-cache volumes from `plugin-base.yml`. It dials devices on their advertised Cast port (8009).
- **Live URL:** none; it is reached through the bus and its device panels.
- **Source:** pushed with the monorepo's `.apk.scripts/deploy_all.py`.

## Not automated

- The monorepo root CI builds and tests nothing here (deliberately); this repo's own `ci.yml` calls the SDK's `plugin-ci.yml@sdk-v0.9` (the tag that carries the runner `Session` and `plugin-volumes.yml`).
- No registry: the image is built on each bench.
- Control against real devices (and `Chime` audibly ringing) is checked by hand.

## Delivered 2026-10-31: portable file names (no `:` `|` or case twins)

- The monorepo now checks out on Windows and macOS: no tracked name holds `<>:"|?*`, a trailing dot or space, a device name or a case-only twin. Colon folders became dot folders (the POD.x convention).
- Renamed: `SRC/Discovery:ChromeCast` → `SRC/Discovery.ChromeCast`; `.gitignore` and docs follow, and DISCOVERY.Engine's `SRC/members/PLUGIN.CHROMECAST` link points at the new folder.
- Verified: `cargo check -p apkaudio-chromecast` in the DISCOVERY.Engine workspace.
- Reaching a running node needs `up-stack.sh DISCOVERY.Engine` (the image still carries the old names until rebuilt).

## Delivered from the 2026-10-30 audit

Part of the shared plugin image (`apk-plugins:local`, container `Plugin-CHROMECAST`).

- **One Cast V2 implementation** — the shipped hand-written `src/cast_v2.rs` stays; the `rust_cast` research crate `SRC/Chromecast` (`apkaudio-google-cast`: its own `_googlecast` browser, own rumqttc sessions, hand-typed `…/Protocols/chromecast/Device` and `…/Vendors/Google/Chromecast` roots, shipped in no image, launched by nothing) is retired from the tree, reversibly — whole at `ce90ef8`, `git checkout ce90ef8 -- SRC/Chromecast` restores it. Headers of `lib.rs`/`control.rs`/`cast_v2.rs`, README, ARCHITECTURE, PRINCIPLES updated. (pipeline.json `_unfiled` entry and the NODE.BareMetal Vendors manual: handoffs filed.)
- **Research crate's topic roots and own MQTT loop** — resolved by the retirement above (no code left that hand-types a root or opens its own session); the Cargo.lock refresh for contracts 0.2.0 asked of `SRC/Chromecast` is moot.
- **`rust_cast` types leaking out** — resolved by the retirement: no `rust_cast` dependency remains in the repo.
- **Payload-shape test for the panel and the device fields** — `the_panel_binds_only_what_is_published_and_obeyed` (`src/lib.rs`) reads `gui/chromecast/chromecast.json` and holds every `device_state` to `DEVICE_KEYS` and every `device_control` to the new `control::CONTROL_VERBS` (which the control agent now also uses to drop an unknown verb before opening a session).
- **CI pinned** — `ci.yml` → `plugin-ci.yml@sdk-v0.5` (was `@main`).
- **Shipping crate on the runner session** (common plugin item) — `run_browse_agent` and `run_control_agent` each built `rumqttc::MqttOptions` with a fixed id (`apkaudio-chromecast`, `apkaudio-chromecast-control` — two nodes on one broker evicted each other); now `Session::new("chromecast", "browse").spawn_drained()` and `Session::new("chromecast", "control").connect()` (its own paced loop kept so the watchdog tick runs per event, refusal via `session::is_refusal`). Local `say`/`restate` deleted for `apk_plugin_runner::unkept::{say, restate}`. Standalone build needs the next SDK tag (publishing tags = needs owner).
- **Compose volumes** — the copied volume block is `include: ../../../DISCOVERY.Engine/Docker/plugin-volumes.yml` (`docker compose config` byte-identical). The relative `extends`/`members/` symlink: Kept by design (house plugin pattern, PRINCIPLES.md).

Verified: `cargo test -p apkaudio-chromecast` 27 passed, no warnings.
- **LIB.MAC_LOOKUP pinned by tag** (owner-authorised tag wave, 2026-10-31) — `apkaudio-maclookup` repinned from `rev = "7ba39dd…"` to `tag = "maclookup-v0.2.0"` (b670f2c), beside the SDK at `sdk-v0.6`; the engine `[patch]`/`members/` design is unchanged. A standalone build now gets the multi-writer cache and `Mac` as well as the runner `Session`/`unkept` this crate adopted: verified by copying the crate alone (no `.cargo` patch, no lock) and running `cargo test` against GitHub — passes, as does the workspace `cargo test -p`.
- **SDK repinned to `sdk-v0.7`** (453e900) — the crate's `Cargo.toml` takes the runner and contracts, and `.github/workflows/ci.yml` calls `plugin-ci.yml`, at the same tag; it ships `docker/plugin-volumes.yml`, so plugin CI's standalone compose check resolves. Verified 2026-10-31: `git archive HEAD` alone, `cargo test` against GitHub — 27 pass; plugin-ci's compose step reproduced (`plugin-base.yml` + `plugin-volumes.yml` from `sdk-v0.7`, `docker compose config -q`) passes.
- **SDK `sdk-v0.9`** (PLAN-3432.01) — `SRC/Discovery.ChromeCast/Cargo.toml` takes the SDK at `tag = "sdk-v0.9"`; `.github/workflows/ci.yml` calls `plugin-ci.yml@sdk-v0.9`; LIB.MAC_LOOKUP at `maclookup-v0.3.0` (each released on `sdk-v0.9`). Verified 2026-10-31: the tree alone (`git archive`, no `.cargo` patch) against GitHub, `cargo test --workspace --locked` in `SRC/Discovery.ChromeCast` — 27 pass; one `apkaudio-contracts` in the lock.

## Delivered 2026-11-11 – 2026-11-12

From this repository's own commits (the commit message is the record):

- pin sdk-v2.4 and the providers re-released on it (ROAD-3731: contracts 2.4.0 published) (`0261d92`)
- ROAD-3731: error/warn prints go through apk_plugin_runner::elog! (4 lines) so they reach System/Log/<token>/<level> (`b0b8a28`)
- cast_v2.rs: one module per channel, tests out of line (ROAD-3758) (`7051f29`)

## Releases
- **Released `2.0.0`, tag `v2.0.0`** (2026-11-01, ROAD-3452, the owner's V2) — on `sdk-v2.0` (contracts 2.0.0); every manifest says 2.0.0; GitHub release `v2.0.0`.
