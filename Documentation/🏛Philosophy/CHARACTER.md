# The character of PLUGIN.CHROMECAST

← [Philosophy](INDEX.md) · [Wiki home](../README.md) · [Repo README](../../README.md)

## What it cares about

It cares that the picture on the bus is true now. It cares that nothing acts without a gesture by an operator.

## Its voice

The config file states the promise: "nothing acts without an operator gesture" (`config.ini:9`).

A wrong door gets an answer, not silence: "A Cast device takes verbs. Publish to .../Control/<Verb> instead. Payload dropped" (`src/control.rs:362`).

The TLS code states its own weakness plainly: "Cast V2's TLS buys confidentiality on the local segment and nothing else, and the trust boundary is the LAN" (`src/cast_v2.rs:210`).

## Odd choices, and the scars behind them

- **It speaks Cast V2 by hand.** There was a second implementation on the `rust_cast` library. Nothing started it, and only its own agent read its topic tree. It was retired on 2026-10-30 (`src/lib.rs:39`).
- **Discovery is never retained.** A retained announcement would go on describing a speaker that is off.
- **A chime borrows the volume.** The agent raises the level, plays, and puts back the level that it found. When the device never answered a status, `found_level` is `None` (`src/cast_v2/announce.rs:112`).
- **The `Write` topic is refused out loud.** Panel files carried a `…/Write` topic for every device type. No code matched it, and messages fell into `_ => {}` "for the whole life of the tree" (PLAN-857.01, `src/control.rs:350`).
- **Own state is skipped in silence.** `Device/#` also delivers the fields that this plugin wrote. Each was once logged as unhandled: 649 lines per device in 30 minutes (PLAN-3368.01, `src/control.rs:368`).
- **One plugin has a port.** A Cast device must fetch a file by HTTP, and nothing else on the bench served the network. The owner chose this exception on 2026-10-31 (`src/media.rs`).

*Part of APK.audio. MIT Licence.*
