# Development ideas in PLUGIN.CHROMECAST

← [Notes and Ideas](INDEX.md) · [Wiki home](../README.md) · [Repo README](../../README.md)

These are directions that the code and its history show. This page holds no to-do list. Roadmap items live only in the monorepo `roadmap.htm`.

## Every Cast device is an instrument

ROAD-3523 made each device a touch panel, keyed by its Cast UUID. The panel then needed no console of its own. ROAD-3545 moved one rule into the OS frames: a `device_control` field is a command. It is sent live once and never seeded. The reason is that the act of opening a panel must move nothing.

## One implementation per protocol

The history retires duplicates: one browser, one Cast V2 client, one topic tree (PLAN-661.01, PLAN-1043.01). The retired research crate kept the measurement ideas `BoundedStatus` and `ChimeVerdict`; the README records where to find them.

## Bytes over the bus, not a write door

The file drop takes bytes over MQTT and serves them read only. The reason: a command already needs the bus, so the drop adds no write path on the network.

## Speech can stay local

`tts_url` is a template with `{text}` and `{lang}`. The default is a Google link. The config names a local server such as Piper as the replacement that keeps speech on the network.

## Private services are fragile by nature

The YouTube path uses a lounge protocol that Google does not publish. The code logs the step that failed, so a change by YouTube is found fast.

*Part of APK.audio. MIT Licence.*
