# APK:plugin:CHROMECAST

Chromecast browse and control, one container.

| | |
|---|---|
| **Recipe** | `Docker/docker-compose.yml` — no Dockerfile: it runs a binary from the shared plugin image built by `APK:plugins:Build` |
| **Source** | `SRC/` (this repository — https://github.com/LikeDotAudio/APK.plugin.vendors.CHROMECAST.git) — crate `SRC/Discovery:ChromeCast`, bin `apk-chromecast` (`SRC/Chromecast` is the research crate beside it); built by the shared plugin image |
| **Profile** | `vendors` |
| **Talks to** | the broker only |

Two threads in `workers/discovery.rs`; one process for the same reason as AppleTV. Moved into its own container by PLAN-3316.01.

---

*© 2026 — Written & Maintained by Anthony P. Kuzub. MIT Licence.*
