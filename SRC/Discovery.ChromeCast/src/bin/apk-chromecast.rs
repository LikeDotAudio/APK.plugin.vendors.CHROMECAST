// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! `apk-chromecast` — Chromecast browse AND control, one process for the same reason as AppleTV (PLAN-3316.01).
//!
//! `run_media_agent` takes files dropped on the Cast manager over the bus and
//! serves them read-only on `media_port` for a device to fetch (src/media.rs).
//!
//! `panels = [chromecast]` (PLAN-3413.01): the runner compiles in
//! `gui/manifest.json` + `gui/chromecast/chromecast.json` and presents every
//! Cast device this plugin publishes as its own panel, retained at
//! `APK.audio/System/Gui/Panels/chromecast-<serial>` and placed at
//! `Instruments/Cast` — every Cast device is a touch point under Touch Points
//! › Cast (ROAD-3523).
//!
//! `manifest = "agent.toml"` (ROAD-3478): the manifest is compiled in, and the
//! runner serves `GET /status` / `GET /telemetry` on 127.0.0.1:8196 — `running`
//! until the first mDNS answer about a Cast device or Cast v2 frame, `serving`
//! after.

apk_plugin_runner::main!(
    token = "chromecast",
    lib = apkaudio_chromecast,
    run = [run_browse_agent, run_control_agent, run_media_agent],
    panels = [chromecast],
    manifest = "agent.toml",
);
