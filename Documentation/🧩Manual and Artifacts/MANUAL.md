# PLUGIN.CHROMECAST operator manual

← [Manual and Artifacts](INDEX.md) · [Wiki home](../README.md) · [Repo README](../../README.md)

This manual is in ASD-STE100 Simplified Technical English.

## Purpose

This plugin finds Google Cast devices on your network. It lets you control them from a touch panel or from the MQTT bus. It can also speak text on a device and send a file to a device.

## Before you start

- The broker must run on the node.
- The node and the Cast devices must be on the same network. mDNS does not cross a router.
- The node must have the `vendors` role, or you must use the `vendors` profile.
- TCP port 8140 must be free on the node. The plugin uses it for files that you drop.

## Start the plugin

1. Open a terminal in the APK.audio monorepo.
2. Start the container:

```sh
COMPOSE_PROFILES=vendors docker compose -f 'PODS/POD.THICK/PLUGINS/PLUGIN.CHROMECAST/Docker/docker-compose.yml' up -d
```

3. Wait 30 seconds.
4. Look for `APK.audio/System/Protocols/chromecast/Device/` topics on the bus.

The container name is `Plugin-CHROMECAST`.

## Screen description

Each Cast device has its own touch panel. The panel has four pages: PLAYBACK, CAST, SESSION and DEVICE.

![Playback page of the shipped Cast panel template](../%F0%9F%93%B8Shots/panel-playback.png)

The picture shows the shipped panel template with no device. The Touch Panel Builder draws it. The header says that the panel sends nothing.

![Cast page of the shipped Cast panel template](../%F0%9F%93%B8Shots/panel-cast.png)

| Page | Controls |
|---|---|
| PLAYBACK | Now playing readouts, previous, play, pause, stop, next, volume, mute, seek, status |
| CAST | Link or YouTube link, content type, announce text, media URL, load, chime |
| SESSION | Application ID, launch, quit, volume and mute for all Cast devices |
| DEVICE | Identity of the device |

## Operate

### Play a link

1. Open the panel of the device. In the OS, find it under Touch Points, Cast.
2. Open the CAST page.
3. Enter a link in the cast field.
4. Send it. A YouTube link plays in the YouTube receiver. Another link loads in the Default Media Receiver.

### Speak a text

CAUTION: Announce stops the media that plays on the device.

1. Enter the text in the announce field.
2. Send it. The device speaks at the level `announce_level` (45 percent).
3. The plugin then sets the volume back to the level that it found.

### Set all devices

CAUTION: The all-devices fader changes every Cast device that the plugin knows. It does not change Cast speaker groups.

1. Open the SESSION page.
2. Move the fader for all Cast devices, or push MUTE ALL.

### Play a file from your computer

1. Open the Google Cast manager in the OS.
2. Drop the file on the manager. The limit is 50 MB.
3. Cast the stored file to a device.

WARNING: Port 8140 is open on the network. Any computer on the network can read a stored file if it knows the name. Do not drop private files.

## Troubleshooting

| Problem | Cause | Action |
|---|---|---|
| No device appears | The node is on another network segment, or mDNS is blocked | Put the node and the device on one segment |
| A device appears after 30 seconds | The fields are restated every 30 seconds | Wait 30 seconds |
| The panel is empty | The device was silent for 120 seconds | Power the device and wait |
| The log says `has no address yet` | A command came before mDNS found the device | Wait, then send the command again |
| `Seek` does nothing | There is no media session | Start media first |
| A YouTube link does not play | YouTube changed its private lounge service | Read the log. It names the step that failed |
| A dropped file is refused | The file is too large, or the type is not a media type | Read `Media/Refused` for the reason |

## Limits

- Discovery topics are not retained. When the plugin stops, the device tree is empty.
- The plugin does not verify the certificate of a Cast device. Cast devices use self-signed certificates.
- The plugin keeps the newest 40 dropped files.
- Announce uses a Google text-to-speech link by default. It needs the internet. Set `tts_url` to a local server to stay on your network.

*Part of APK.audio. MIT Licence.*
