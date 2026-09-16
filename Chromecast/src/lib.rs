// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! `apkaudio-google-cast` — Google Cast V2 status and control for APK.audio.
//!
//! There are a lot of Cast boxes on this network — Chromecasts, Nest speakers,
//! Nest Hubs, and the JBL/Sony/Lenovo hardware that also speaks Cast — and
//! APK.audio could already see them and nothing more. The sibling crate
//! `apkaudio-chromecast` (Vendors/Google/Discovery:ChromeCast) browses
//! `_googlecast._tcp` and publishes what each device *is*; this crate answers
//! what each is *doing*: volume, mute, standby, app loaded, and what plays.
//!
//! # It does not implement the protocol
//!
//! Cast V2 is a TLS socket to port 8009 carrying protobuf-framed messages
//! multiplexed over virtual channels, with a heartbeat. That is a real protocol
//! implementation, and the sibling crate's own docs already point at the answer:
//! [`rust_cast`] (azasypkin/rust-cast) is the established open-source Rust
//! implementation, and it is what this crate is built on. Nothing here reframes
//! or hides it — [`session`] is a thin, opinionated shell around it, and the
//! library's own types (`Volume`, `PlayerState`) come straight back out.
//!
//! Using the public library rather than a private reimplementation is the whole
//! point of the request behind this crate: one well-travelled implementation of
//! the wire format, upgraded by upgrading a dependency.
//!
//! # Two front doors, one library
//!
//! * `cast-menu` — an interactive terminal menu. Discover, pick a device, read
//!   its status, change volume, mute, play/pause/stop. Nothing to configure.
//! * `cast-agent` — the bare-metal MQTT agent. Polls every discovered device on
//!   a cycle, publishes retained state, and accepts commands on `cmd/` topics.
//!
//! Both get their devices from [`discovery`] — either browsing mDNS themselves
//! or reading the retained tree the existing Rust discovery agent has already
//! published. Neither ever asks anyone to type an IP address.
//!
//! # What Cast does not give you
//!
//! There is no audio metering in Cast V2. No peak, no RMS, no loudness, no
//! spectrum — the protocol simply has no such message. The only "level" a Cast
//! device reports is its volume setting, 0.0 – 1.0, which is what
//! [`status::DeviceStatus::volume_level`] carries. Anything in APK.audio that
//! wants a real meter off a Cast endpoint has to get the audio itself; it
//! cannot get it from the device.
//!
//! # Example
//!
//! ```no_run
//! use std::time::Duration;
//! use apkaudio_google_cast::{discovery, session};
//!
//! let devices = discovery::browse_mdns(Duration::from_secs(3))?;
//! for endpoint in &devices {
//!     match session::read_status(endpoint, session::DEFAULT_CONNECT_TIMEOUT) {
//!         Ok(status) => println!("{:<24} {}", endpoint.label(), status.summary()),
//!         Err(e) => eprintln!("{:<24} {e}", endpoint.label()),
//!     }
//! }
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! # THIS CRATE DOES NOT OWN CAST CONTROL. `apkaudio-chromecast` DOES
//!
//! The other implementation is `Vendors/Google/Discovery:ChromeCast`, crate
//! **`apkaudio-chromecast`** — named by crate as well as by directory so the
//! next move of either is survivable by `grep`. **PLAN-661.01 ruled that it is
//! the owner of control, and this crate is research.** The measurement, so the
//! ruling can be re-checked rather than remembered:
//!
//! * `Core/orchestrator/src/workers/discovery.rs:12,17` spawns that crate's
//!   browse and control agents on startup. **Nothing in this repository
//!   launches `cast-agent`** — no compose file, no unit, no script, no Rust
//!   caller. `Vendors/README.md` already said "no caller"; this says which
//!   crate got the caller instead.
//! * That crate is a workspace member (`APK:BareMetal/Cargo.toml:149`) and an
//!   orchestrator dependency. This one is its own workspace island.
//! * Thirteen device consoles under `7_Device_Consoles/*/chromecast.json`
//!   publish onto `…/Protocols/chromecast/Device/<cat>/<dev>/Control/<Verb>`.
//!   **Zero publish onto this crate's `…/Vendors/Google/Chromecast/…`, and
//!   nothing subscribes to it either**, so this tree has no reader but the
//!   binary that writes it.
//! * The contract declares `System/Protocols/{proto}/{...path}`
//!   (`contracts/src/topics/tree.ts:369`). `Vendors` appears nowhere in
//!   `contracts/src/`.
//!
//! The two crates deferred this to PLAN-133.01 and PLAN-142.02, and **both have
//! been closed and swept off disk** — so the block was gone and the deferral
//! was never repointed. That is what PLAN-661.01 found.
//!
//! WHAT THIS CRATE STILL HAS THAT THE OWNER DOES NOT: nothing a console asks
//! for. `LOAD` and `chime` were the two, and PLAN-1043.01 ported them — the
//! owner now has `CastSession::load` and
//! `::chime` on its own hand-rolled Cast V2 path, so a console press for either
//! is served there. What is still only here is the `rust_cast`-backed
//! measurement apparatus around them: [`session::BoundedStatus`], the
//! `accepted_state` reading of a LOAD reply, and [`ChimeVerdict`]. Those are
//! research, and research is what this crate is for.
//!
//! [`session`] remains the current word on what a `LOAD` actually does on the
//! wire — read its header before changing the ported verb, not this paragraph.
//!
//! # WHY IT IS UNFILED ON THE PIPELINE, AND WHERE THAT IS WRITTEN DOWN
//!
//! This crate has no row in `APK:OS/system/pipeline.json`'s `apps` map, and that
//! is a decision rather than an oversight — taken twice, and lost once. The map
//! has two roles, `execution` (runs work) and `document` (what a run produced),
//! and this crate is neither: nothing launches `cast-agent` and nothing
//! subscribes to its retained tree, so a second `06b`/`execution` row beside the
//! owner would draw a second answer onto the pipeline band.
//!
//! The reason used to live in `.apk.scripts/pipeline_crates.baseline.json`,
//! which was deleted along with the checker that read it in `05e22b605` — and
//! for a day this crate read as plain unfiled, with the decision recoverable
//! only from a plan. It is now an entry in that same `pipeline.json`'s
//! `_unfiled` map, beside the file it is a decision about, where a reader
//! reaches it without a tool. PLAN-2040.01.
//!
//! And still: do not give this crate a caller, do not resolve the split by
//! moving a folder, and do not add a verb here that a console needs. And whenever you write the sibling down, name it by CRATE as well as
//! by directory — `apkaudio-chromecast`, at `Vendors/Google/Discovery:ChromeCast`
//! — so the next move of either survives a grep. PLAN-863.01.

pub mod discovery;
pub mod mqtt;
pub mod session;
pub mod status;

pub use discovery::{CastEndpoint, browse_mdns, from_mqtt_retained};
pub use session::{
    BoundedStatus, CastError, Chime, ChimeVerdict, Loaded, RestoreOutcome, Session, StreamType,
    chime, read_status,
};
pub use status::{DeviceStatus, NowPlaying};

/// Topic-safe name for a device, for both the retained tree and the menu.
///
/// Cast friendly names are free text — "Anthony's Office (rear)" — and carry
/// spaces, apostrophes and occasionally the MQTT separator itself. The one
/// sanitiser for the whole namespace lives in the contracts crate; this is
/// simply where this crate reaches for it, so it cannot drift into a tenth
/// private opinion about what a topic level may contain.
pub fn device_segment(endpoint: &CastEndpoint) -> String {
    apkaudio_contracts::topics::sanitize_segment(endpoint.label())
}
