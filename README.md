# APK:plugin:CHROMECAST

**Documentation:** [Manual](Documentation/%F0%9F%A7%A9Manual%20and%20Artifacts/MANUAL.md) · [Contracts](Documentation/%F0%9F%A4%9DStandards%20and%20Protocols/CONTRACTS.md) · [Character](Documentation/%F0%9F%8F%9BPhilosophy/CHARACTER.md) · [Development ideas](Documentation/%F0%9F%92%A1Notes%20and%20Ideas/DEVELOPMENT-IDEAS.md)

Chromecast browse and control, one container.

| | |
|---|---|
| **Recipe** | `Docker/docker-compose.yml` — no Dockerfile: it `extends:` the `plugin-host` service in `PODS/POD.THICK/DISCOVERY.Engine/Docker/plugin-base.yml` and runs one binary from the shared `apk-plugins:local` image (target `plugins` of `DISCOVERY.Engine/Docker/Dockerfile`) |
| **Container** | `Plugin-CHROMECAST`, compose project `apk-audio`, `network_mode: host` (mDNS needs the LAN) |
| **Source** | `SRC/` (this repository — https://github.com/LikeDotAudio/APK.plugin.vendors.CHROMECAST.git): crate `apkaudio-chromecast` in `SRC/Discovery.ChromeCast`, bin `apk-chromecast` — the one Cast V2 implementation. The `rust_cast` research crate that stood beside it is retired (below) |
| **Profile** | `vendors` |
| **Talks to** | the broker; mDNS on the LAN (browse only); each Cast device's Cast V2 port (TLS, advertised port, default **8009**) when a console sends a command |
| **Module token** | `chromecast` — the `[chromecast]` section of `config.ini` |

**Wiki:** [Documentation/README.md](Documentation/README.md) — principles (with the code that keeps each), architecture, delivery.

## What runs

`src/bin/apk-chromecast.rs` is one line: `apk_plugin_runner::main!(token = "chromecast", …, run = [run_browse_agent, run_control_agent])`.
The runner (`DISCOVERY.Engine/SRC/RUNNER`) owns the broker connection, the
retained config, the last will, the telemetry tick, the self test and the
watchdog; it runs each agent on its own thread and exits the process non-zero if
either returns or panics, so Docker restarts it. One process for the same
reason as AppleTV: two copies would be two publishers on one tree (PLAN-3316.01).

| Agent | File | Does |
|---|---|---|
| `run_browse_agent` | `src/lib.rs` | browses `_googlecast._tcp`, decodes the TXT record into named columns, files each device under a category |
| `run_control_agent` | `src/control.rs` + `src/cast_v2.rs` | holds one Cast V2 session per device (opened on the first command), heartbeats every 5 s, and turns console `Control/<Verb>` writes into Cast messages |

`src/cast_v2.rs` is a hand-rolled Cast V2 client: `CastMessage` declared by hand
for `prost` (no `protoc`), `rustls` with `ring`, the connection / heartbeat /
receiver / media namespaces. Cast devices present self-signed certificates, so
the TLS layer does not verify them (`DeviceCertUnverifiable`).

## Files dropped on the Cast manager (`src/media.rs`)

A Cast device plays a URL by fetching it, and nothing else on the bench serves
the LAN, so this plugin does — the deliberate exception to the no-port rule,
like PLUGIN.AES67's :8130 (owner's choice, 2026-10-31).

* **In, over the bus:** the browser publishes the bytes to
  `…/chromecast/Media/Upload/<id>.<ext>` (QoS 1, never retained; not a bridged
  topic). The media agent answers `…/Media/Stored/<id>.<ext>` (`{"bytes":n}`)
  or `…/Media/Refused/<id>.<ext>` (`{"reason":…}`).
* **Out, read only:** `GET`/`HEAD http://<host>:8140/media/<id>.<ext>` with byte
  ranges; no listing, no other path, no write method.
* **Cast it:** `Control/Cast` = `apkmedia:<id>.<ext>`; the control agent turns
  it into a URL on this host's address toward that device.
* **Bounds** (`config.ini`): `media_max_mb` (50) per file, the newest
  `media_keep` (40) kept. Stored on the `apk-audio-chromecast-media` volume.

## What it publishes

| Topic | Kept? | Written by |
|---|---|---|
| `APK.audio/System/Protocols/chromecast/Device/{category}/{name}/{field}` — `friendly_name`, `model`, `device_type`, `capabilities`, `addresses`, `mac`, `vendor`, `port`, `hostname`, `cast_id`, `protocol_version`, `status_text`, `status`, `last_online`, `online_since` | **no** — QoS 0, retain clear, restated every 30 s | browse agent (`say`) |
| `APK.audio/Discovery/chromecast/{deviceId}` presence document, and `presence_topic` + identity leaves beside the device | retained | `apk_plugin_runner::presence` |
| `APK.audio/System/Protocols/chromecast/config`, `/status`, `/host`, `incoming/api`, `incoming/state`, `incoming/telemetry`, `outgoing/selftest` | as the runner sets them | `apk-plugin-runner` |

* `{category}` is one of `Speaker`, `Video_Cast`, `Smart_Display`,
  `Speaker_Group`, `Cast_Device` (`categorise`, from the `md` model string then
  the capability bits). Recategorising MOVES a device: its old category leaves
  the restate register (`drop_other_categories`).
* `{name}` is the sanitised friendly name (`fn` TXT key).
* `capabilities` decodes the low six bits of `ca` and always carries `raw:<n>`.
* The presence identity is the Cast `id` (the device's UUID) as serial — never
  the friendly name, the category or the IP.

The control agent publishes **live status** beside the discovery fields, for
every device it holds a session to (a device is given one by its first
command, or by `Status`): `cast_app`, `cast_app_id`, `volume_level` (percent),
`muted`, `player_state`, `position`, `duration` (seconds), `now_playing`
(content id / URL) and `media_session`. Not retained, restated every 5 s
heartbeat, and blanked (empty payloads) when the session closes. Every value
is what the device last said, never what this agent last sent.

The Google Cast manager in the OS (`OS/Google Cast/manager`, launched from the
`SPOG.Chromecast` softapp entry) is the front end for all of it.

## What it listens to

The control agent subscribes to `APK.audio/System/Protocols/chromecast/Device/#`
(derived from `topics::protocols`, the same root the browser writes):

* `{category}/{name}/addresses` and `/port` — the fallback address book. Both are
  unkept (restated every 30 s), so the control agent first asks the browse agent
  in the same process (`endpoint_of`), which has the endpoint the moment mDNS
  resolves the device.
* `{category}/{name}/Control/<Verb>` — a number, `true`/`on`, text, or the
  console's `{"value": …}` envelope.

| Verb | Cast message |
|---|---|
| `Volume` (0–100) | receiver `SET_VOLUME` level (÷100) |
| `Mute` | receiver `SET_VOLUME` muted |
| `Play` / `Pause` / `Stop` / `Next` / `Previous` | media `PLAY` / `PAUSE` / `STOP` / `QUEUE_NEXT` / `QUEUE_PREV` to the running app, naming its `mediaSessionId` (learned from `MEDIA_STATUS`; the Default Media Receiver refuses a transport command without one) |
| `Seek` (seconds) | media `SEEK` to that position — live only, and `0` is a position, not a button at rest |
| `Cast` (text: a link) | **one gesture.** A YouTube / YouTube Music link (watch, `youtu.be`, shorts, live, embed, `music.youtube.com`, `list=` playlists or a bare 11-character id) launches YouTube's receiver (`233637DE`), reads its `screenId` on `urn:x-cast:com.google.youtube.mdx`, and plays it through YouTube's lounge (`src/youtube.rs`: lounge token → bind → `setPlaylist`, HTTPS from this host to youtube.com). Anything else is a `LOAD` on the Default Media Receiver, as `MediaUrl` + `Load` |
| `ContentType` (text) | remembered MIME type for the next `Load` / `Cast`; empty = guess from the URL (audio, video, HLS `m3u8`, DASH `mpd`, images) |
| `Status` | opens a session if none is open and asks the receiver and the running app for status |
| `Announce` (text) | speaks the text: `tts_url` from `config.ini` (`{text}`, `{lang}` filled in; default Google Translate TTS, swap for a local TTS server to stay on the LAN) is `LOAD`ed at `announce_level` with the words as the title (a screen shows them), the wait ends when the receiver reports the speech finished (cap `announce_max_s`), and the volume is put back. Each device announces on its own thread, so many speak at once; interrupts whatever was playing |
| `AppId` (text) | remembered for the next `Launch`; default `CC1AD845` (Default Media Receiver) |
| `MediaUrl` (text) | remembered for the next `Load` or `Chime` |
| `Launch` / `Quit` | receiver `LAUNCH` the remembered app / `STOP` it |
| `Load` | media `LOAD` of `MediaUrl` (content type guessed from the URL) |
| `Chime` | raises the volume to the chime level, `LOAD`s `MediaUrl`, waits up to 20 s, then puts the volume back to where it was found — the session is taken out of the shared map while it rings so other devices keep their heartbeat |

`Volume` and `Mute` are levels and are obeyed however they arrive; every other
verb is a press and is obeyed only when live (not retained) and truthy, so a
retained `Play` cannot replay at every reconnect.

It also subscribes to `APK.audio/System/Protocols/chromecast/Group/#` (`group_root()`,
the same contract call) for ganged controls. `Group/All/Control/Volume` and
`Group/All/Control/Mute` are applied, as the per-device verbs above, to every
device this process has an address for, less `Speaker_Group/*` (a Cast group's
volume scales its members, who are already in the list). A ganged level is
obeyed only live: a retained one would reset every speaker at each reconnect.
Any other group or verb is logged and dropped. Every Cast console's
"All Cast devices" block (fader and `MUTE ALL`) publishes there.

## Nothing the browse agent publishes is kept

Every discovery topic goes out at **QoS 0 with the retain flag clear** — the one
combination MQTT offers that the broker neither stores on the topic, nor queues
for an absent subscriber, nor writes to its persistence file. A discovery
announcement describes what is on the network *now*; retained, it goes on
describing a speaker that has been switched off, and the agent that would correct it need not be running.

**Stopping is the retraction.** There is no empty-retained-payload delete in
the crate — there is nothing left to delete.

### The restate timer is load-bearing

mDNS resolution is an *event*, not a schedule. Publishing only on that event would put the picture on the bus once
and leave it invisible to every subscriber that connected afterwards. So the
full set is restated every **30 s** (`RESTATE`) from values already in hand,
and every field is written on every resolution: skipping a write is free only
while the broker is holding the last copy of it.

| | |
|---|---|
| A fresh subscriber | has the full picture within 30 s |
| A device that leaves | stops being restated; nothing to clear |
| While the agent is down | the tree is **empty** |

Presence (`Discovery/chromecast/{id}`) and the `config.ini` publication stay
retained: both belong to `apk-plugin-runner`, are shared with every plugin, and
presence is what says a device has *gone* rather than merely gone quiet.

Every publish is the runner's `apk_plugin_runner::unkept::say` / `restate`;
the test `nothing_this_agent_publishes_is_kept` (`src/lib.rs`) holds that
`lib.rs` makes no publish call of its own and names no QoS. Both agents' broker
sessions are the runner's `Session` (client ids unique per node and process).

## The retired research crate — `SRC/Chromecast` (`apkaudio-google-cast`)

A second Cast V2 implementation on the `rust_cast` library (bins `cast-menu`,
`cast-agent`), its own workspace, with its own `_googlecast` browser, its own
rumqttc sessions and a hand-typed `APK.audio/System/Vendors/Google/Chromecast/…`
tree. Nothing built it into an image or started it, and nothing read that tree
but `cast-agent` itself; `apkaudio-chromecast` owns Cast control (PLAN-661.01,
PLAN-1043.01 ported `Load` and `Chime` across).

**Retired 2026-10-30** (architecture audit: one Cast V2 implementation, one
browser, one topic tree). Reversible: the crate is whole at `ce90ef8`, and

```sh
git -C PODS/POD.THICK/PLUGINS/PLUGIN.CHROMECAST checkout ce90ef8 -- SRC/Chromecast
```

restores it. What lived only there was research around the `rust_cast` verbs —
`BoundedStatus`, the reading of a `LOAD` reply that looks like success, and
`ChimeVerdict` (`src/session/`) — and that is where to look if the
measurement is wanted again.

## Configuration — `SRC/Discovery.ChromeCast/config.ini`

Compiled into the binary (`include_str!`); `APK_PLUGIN_CONFIG=<file>` overrides
it at run time. Published retained at `APK.audio/System/Protocols/chromecast/config`.

| Key | Value | Read by |
|---|---|---|
| `enabled` | `true` | the runner's config publication |
| `service_type`, `domain` | `_googlecast._tcp`, `local.` | published only; the browse type is the constant `CAST_SERVICE` in `lib.rs` |
| `presence_protocols` | `chromecast` | `apk_plugin_runner::presence` |
| `presence_inactive_after_s` | `0` — departures only (mDNS goodbye or lapsed TTL) | `apk_plugin_runner::presence` |
| `panels_expire_after_s` | `120` — four missed 30 s restates | `apk_plugin_runner::panels::expire_after_from_config` |

Environment (from `plugin-base.yml`): `MQTT_HOST` (`APK_BAREMETAL_MQTT_HOST`,
default `127.0.0.1`), `MQTT_PORT` (default `1883`), `APK_MQTT_USERNAME`,
`APK_MQTT_PASSWORD`, `APK_NODE`, `APK_IMAGE_REV`.

## Console — one touch panel per Cast device

`SRC/Discovery.ChromeCast/gui/manifest.json` declares the `chromecast` family
(`tree` `Instruments/Cast`, `key_by` `serial`); the panel template is
`gui/chromecast/chromecast.json`.

Each device presents its own panel (PLAN-3413.01, ROAD-3523). `apk-chromecast.rs`
names `panels = [chromecast]`, so apk-plugin-runner compiles both files in, binds
the template to every device this plugin publishes under
`…/chromecast/Device/<category>/<device>` (`${model}`, `${name}`, `device_state` →
`<device>/<field>`, `device_control` → `<device>/Control/<Verb>`), and keeps it
retained at `APK.audio/System/Gui/Panels/chromecast-<serial>` — keyed by the
unit's Cast UUID (the presence `serial` leaf), never its friendly name, category
or IP, so a rename keeps the one panel. Its placement is `Instruments/Cast`:
that is what gives every Cast device a touch point under **Touch Points › Cast**
(`OS/Device Under Test/touch-panels`), and the Touch Panel Builder opens it from
its link (`?model=&family=chromecast&serial=`), its controls publishing straight
to the device's `Control/<Verb>` (no KOMAND between).

Laid out like a bench instrument, four bins: **playback** (now playing readouts,
⏮ ▶ ⏸ ⏹ ⏭ actuators, volume fader + mute, seek, status), **cast** (cast a URL or
YouTube link, content type, announce, media URL + load + chime), **session** (app
id, launch, quit, the "All Cast devices" fader and `MUTE ALL`) and **device**
(identity). Every verb `control.rs` obeys (`CONTROL_VERBS`) is a listed control,
and every control is a verb it obeys — `the_panel_binds_only_what_is_published_and_obeyed`
holds both directions. Presses are `_GuiActuator` (true on press, live). Every
`device_control` field is a command to the OS frames (`OaIsCommandControl`,
WEB.Frontend-Assets `comMQTT/MqttProvider.jsx`, ROAD-3545): sent live once, never
seeded on open, no retained settle — so opening a panel moves nothing and a cast
is cast once. The All-devices controls, bound by `topic`, carry `komand_seed: false`. The panel is emptied when the device has been
silent for `panels_expire_after_s`.

## Build, run, test

```sh
# the shipping crate (from the workspace root)
cd PODS/POD.THICK/DISCOVERY.Engine/SRC && cargo test -p apkaudio-chromecast

# the container, on its own
COMPOSE_PROFILES=vendors docker compose -f 'PODS/POD.THICK/PLUGINS/PLUGIN.CHROMECAST/Docker/docker-compose.yml' up -d --build
```

The self test (`src/self_test.rs`, module `chromecast`) checks, without a socket,
that the self-test topics build, `config.ini` still names the module and a Cast
message encodes with its length prefix. Last checked 2026-10-30:
`apkaudio-chromecast` 27 tests passed.

## Philosophy

What this code actually does, and where it does it.

* **Decode what is documented, publish the rest raw.** The `ca` bitmask decodes
  only its stable low bits and always carries `raw:<n>`; an unrecognised model
  lands in `Cast Device` rather than a guessed bucket — `decode_capabilities`,
  `categorise`, `src/lib.rs`.
* **Identity is the device's own id.** Presence is keyed on the Cast UUID, not
  the friendly name, the category or the IP — `src/lib.rs` (`sighting.serial(&cast_id)`).
  The topic *tree* is still keyed on category and friendly name, which a person
  can rename.
* **One discovery, two readers.** The control agent takes each endpoint from the
  browse agent in the same process (`remember_endpoint` / `endpoint_of`), with
  the `addresses`/`port` topics as fallback — never a second scan — `src/lib.rs`,
  `src/control.rs`.
* **The topic root is derived, never typed.** Browser and controller both use
  `device_root()` from `topics::protocols` — `src/lib.rs`, `src/control.rs`.
* **A press is an event, a level is state.** Retained or falsy presses are
  ignored — `handle_control`, `src/control.rs`, with a test.
* **Discovery is not kept; stopping is the retraction.** QoS 0, no retain, a
  30 s restate, one `say` — `src/lib.rs`, enforced by a test.
* **Own the protocol you ship, once.** The shipping crate speaks Cast V2 by hand with
  no `protoc` and no `rust_cast`; the library-based research crate is retired
  (restorable from `ce90ef8`) — `src/cast_v2.rs`, `Cargo.toml`.
* **One plugin, one process, one restart domain** — `src/bin/apk-chromecast.rs`.

---

*© 2026 — Written & Maintained by Anthony P. Kuzub. MIT Licence.*

<!-- wiki:smoke -->
**Smoke test** — ✅ PASS 2/2 since 2026-10-30 12:51 EDT — [results](Documentation/%F0%9F%A7%A9Manual%20and%20Artifacts/SMOKE.md)
<!-- /wiki:smoke -->
