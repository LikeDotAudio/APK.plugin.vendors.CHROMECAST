# Principles — PLUGIN.CHROMECAST

The rules this plugin keeps, each pointed at the code that keeps it. Ecosystem rules (identity is serial/MAC never IP, unreachable is dead, device panels on the bus) live in the monorepo's root `Documentation/🏛Philosophy/` and are cited, not copied. The repo [README](../../README.md#philosophy) has the short list. Paths are under `SRC/Discovery:ChromeCast/` unless stated.

← [Philosophy](INDEX.md) · [Wiki home](../README.md)

## Kept

| Principle | Where the code keeps it |
|---|---|
| **Decode what is documented, publish the rest raw.** Only the stable low `ca` bits are decoded and `raw:<n>` always rides along; an unrecognised model is `Cast Device`, not a guess. | `src/lib.rs:170` (`decode_capabilities`), `:197` (`categorise`) |
| **Identity is the device's own id.** Presence is keyed on the Cast `id` (its UUID) as serial — never the friendly name, the category or the IP. | `src/lib.rs` (`run_browse_agent`, `sighting.serial(&cast_id)`) |
| **A derived category moves a device, never clones it.** A recategorised device is dropped from every other category's restate register and endpoint book. | `src/lib.rs:248` (`drop_other_categories`), `:280` (`remember_endpoint`) |
| **One discovery, two readers, no wait.** The browse agent hands each endpoint to the control agent in-process; the unkept `addresses`/`port` topics are the fallback. | `src/lib.rs:280`, `:294` (`endpoint_of`); `src/control.rs:289` (`handle_control`) |
| **A removal retracts what was filed.** The removal names the mDNS instance; the browse loop maps it to the device segment its topics used and drops those. | `src/lib.rs` (`devices` map, the `ServiceRemoved` arm) |
| **The topic root is derived, never typed.** Browser and controller both use `device_root()` from `topics::protocols`. | `src/lib.rs:111`; `src/control.rs:95` |
| **A press is an event, a level is state.** Retained or falsy presses are ignored; text fields (`AppId`, `MediaUrl`) are remembered, never acted on. | `src/control.rs:289` (`handle_control`); test `a_retained_press_is_ignored_and_a_retained_level_is_not` |
| **Discovery is not kept; stopping is the retraction.** Every publish is the runner's `unkept::say` (QoS 0, no retain), restated every 30 s; this crate chooses no QoS of its own, held by a test that reads the source. | `use apk_plugin_runner::unkept::{restate, say}` and `RESTATE` in `src/lib.rs`; test `nothing_this_agent_publishes_is_kept` |
| **The heartbeat is the session.** A Cast device drops a channel that misses PING for 10 s, so every open session is pumped every 5 s and dropped on error. | `src/cast_v2.rs:71` (`HEARTBEAT_INTERVAL`); `src/control.rs:432` (`pump`) |
| **One owner for Cast control, one Cast V2 implementation.** This crate owns it (PLAN-661.01); the `rust_cast` research crate `SRC/Chromecast` and its `System/Vendors/…` tree were retired 2026-10-30 (restorable from `ce90ef8`). | `src/lib.rs` header; `src/control.rs` header |
| **A panel binds only what is published and obeyed.** Every `device_state` in `gui/chromecast/chromecast.json` is a `DEVICE_KEYS` leaf and every `device_control` a `CONTROL_VERBS` verb. | test `the_panel_binds_only_what_is_published_and_obeyed`; `CONTROL_VERBS`, `src/control.rs` |

## Where the code falls short

- **The topic tree is keyed on the friendly name** (`…/Device/<category>/<fn>/…`), which a person can rename in the Google Home app; a rename moves every topic and console binding. Presence is keyed on the UUID; the tree is not (owner decision, confirmed 2026-10-30: kept, because every Cast console addresses the friendly-name key).
- **The TLS layer does not verify the device.** Cast devices present self-signed certificates, so `DeviceCertUnverifiable` accepts any (`src/cast_v2.rs:201`).
- **One tick for two agents.** Browse and control both call `apk_plugin_runner::tick()` each pass, but the runner keeps one process-wide clock (`LAST_TICK` in `DISCOVERY.Engine/SRC/RUNNER/src/lib.rs`), so one agent wedged while the other keeps ticking is not caught by the stall watchdog.

## Where the code bends a rule

* **The compose file and build reach into DISCOVERY.Engine by relative path (kept by design).**
  `extends: ../../../DISCOVERY.Engine/Docker/plugin-base.yml`, the `plugin-volumes.yml` include and
  the `members/PLUGIN.CHROMECAST` symlink are the house plugin pattern — one plugin image, one
  capability floor, one volume declaration (`.apk.scripts/plugin_standalone.py`). Standalone CI takes
  the same files from the SDK tag.
