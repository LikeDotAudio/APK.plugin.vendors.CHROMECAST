// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! `apk-chromecast` — Chromecast browse AND control, one process for the same reason as AppleTV (PLAN-3316.01).

apk_plugin_runner::main!(token = "chromecast", lib = apkaudio_chromecast, run = [run_browse_agent, run_control_agent]);
