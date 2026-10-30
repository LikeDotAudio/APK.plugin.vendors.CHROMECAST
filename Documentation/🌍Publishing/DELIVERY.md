# Delivery — PLUGIN.CHROMECAST

How it is built, tested and shipped, and where it lands.

← [Publishing](INDEX.md) · [Wiki home](../README.md)

## Build

- **No Dockerfile of its own.** `apk-chromecast` is built into the shared plugin image `apk-plugins:local` by `PODS/POD.THICK/DISCOVERY.Engine/Docker/Dockerfile` (`cargo build --release --locked --bins --keep-going` over the `DISCOVERY.Engine/SRC` workspace, which lists `../../PLUGINS/PLUGIN.CHROMECAST/SRC/Discovery:ChromeCast`). A crate that fails to compile becomes a sleeping stub listed in `/usr/local/bin/FAILED`. The panel files under `gui/` are compiled into the binary.
- `SRC/Chromecast` (`apkaudio-google-cast`) is its own workspace and is **not** in any image.

## Test

By hand, before a push — nothing runs it automatically:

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

- The monorepo CI builds and tests nothing here (`.github/workflows/ci.yml` only deploys the website).
- No registry: the image is built on each bench.
- Control against real devices (and `Chime` audibly ringing) is checked by hand.
