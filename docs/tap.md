# ij-tap: audio between Topology plugins without routing

`crates/ij-tap` lets any Topology plugin publish its audio and any other listen to it, with
nothing routed in the DAW: a routeless sidechain, or any knob following another track.

It is only the audio. Parameters, meters, state and route edits between plugins travel over
`ij-link` (named pipes, hub); see `docs/link.md`. A plugin that uses both announces the same
instance id on both.

## How it works

- One named shared-memory segment per Windows logon session, `Local\IronJawTaps.1`. Whichever
  plugin loads first creates it, the rest open it. No service, no hub, no socket.
- The segment is a table of 1024 slots and one ring per slot (65 536 mono f32 frames). It is
  reserved address space (268 MB); memory is used for the table (256 KB) and for each ring that
  has been claimed (256 KB).
- A plugin claims one slot per tap it offers and writes its block there in `process`, together
  with the host timeline position of the block's first sample.
- A listener asks for the samples of **its own** timeline position, minus its lookahead. If the
  source has produced them, it gets exactly those (`Read::Aligned`). If not (no timeline on one
  side, or the listener runs ahead of the source) it gets the newest samples (`Read::Latest`)
  and `Reader::shortfall()` says how many frames were missing.
- After a loop, seek or stop the previous timeline mapping is kept next to the current one, so a
  listener that has not reached the jump yet still reads aligned.
- A source that stops writing reads as `Stale` (after 0.25 s without a timeline, 1 s with); a
  source that is removed, or whose host crashed, reads as `Gone`. Both zero the buffer.

## Using it in a plugin (nih-plug shape, a sketch)

```rust
use ij_tap::{kind, Describe, InstanceId, Publisher, Reader, Taps, Target, NO_TIME, TAP_IN};

// initialize() (not the audio thread). Claim once; on later calls only update the rate.
if self.publisher.is_none() {
    if let Some(taps) = Taps::global() {
        let saved: InstanceId = self.params.instance_id();          // InstanceId::NONE for a new instance
        if let Ok(p) = taps.claim(&Describe { id: saved, tap: TAP_IN, kind: kind(b"CARV"), name: "Carve", sample_rate }) {
            self.params.set_instance_id(p.id());                    // may differ: duplicated track
            self.publisher = Some(p);
        }
        self.reader = Some(Reader::new(taps, sample_rate));
    }
}

// editor or a timer: the user picked a source; look it up again a few times a second
self.target.set(chosen_id, TAP_IN);
self.target.refresh(taps);

// process()
let transport = context.transport();
let time = if transport.playing { transport.pos_samples().unwrap_or(NO_TIME) } else { NO_TIME };
if let Some(p) = &mut self.publisher { p.write_stereo(left, right, time); }
if let Some(r) = &mut self.reader {
    r.follow(&self.target);
    let key_time = if time == NO_TIME { NO_TIME } else { time - self.lookahead as i64 };
    let status = r.read(&mut self.key[..n], key_time);              // zeroed unless status.is_live()
}
```

The listener stores its incoming routes itself (source instance id as 32 hex characters, tap
code, band, amount), so a project recalls with no other plugin involved.

Rules:

- Audio thread: `Publisher::write`, `write_stereo`, `Reader::read`, `follow`, `shortfall`,
  `available_until`, `Target::current`, everything in `envelope`. No locks, no allocation, no
  system calls (tested).
- Not the audio thread: `Taps::global`, `open`, `claim`, `sources`, `sweep`, `find`,
  `Target::refresh`, `Publisher::set_name`, dropping a `Publisher`.
- Offline renders only: `Reader::read_waiting` (it waits for the source, so it blocks).
- A tap after the plugin's own processing (`TAP_OUT`) must be stamped by the plugin with the
  position its samples really belong to: block position minus its reported latency.
- `Taps::global()` returning `None`, or `claim` returning `TapError::Full`, is not an error for
  the audio path: the plugin runs without taps and can show the reason.
- Offline renders and tests that must not hear the rest of the machine use `Taps::private`.

## What timing to expect

There are two things a plugin can do to be in time, and which one works depends on how the host
compensates for a plugin's reported latency (measured in REAPER 7.86, see "Host test" below):

- **The listener delays its own signal** by one buffer, reports that as latency, and reads the key
  that much earlier. This works in a host that compensates by delaying the other tracks (every
  plugin sees the same position in one buffer cycle). It does nothing in a host that compensates
  by running the latent track early, which REAPER does: the listener's position moves ahead by
  exactly the delay it added.
- **The source delays its own signal** by one buffer and reports that. In a host that runs latent
  tracks early, the source then publishes one buffer ahead of everyone, which is what the
  listener needs. In the other kind of host it changes nothing.

Doing both covers both kinds of host. The cost is one buffer of reported latency on each side,
which matters only when a plugin is played live.

| Situation | Result |
| --- | --- |
| Offline render, source rendered before the listener | sample exact |
| Offline render, listener ahead of the source (REAPER renders tracks in turns of several buffers) | sample exact if the listener uses `Reader::read_waiting`; otherwise late by however far it is ahead (up to 8192 frames seen) |
| Real time, the source has a buffer of head start (see above) | sample exact |
| Real time, no head start, listener processed before the source in the cycle | one buffer late (`shortfall()` says so) |
| Transport stopped, or a host with no position | newest samples, within one buffer |

`read_waiting` blocks, so it is only for offline renders. A VST3 host says when it renders
offline (`ProcessMode::Offline`); REAPER does not tell a CLAP plugin, so Spacemaker also treats
"audio is arriving more than 2.5 times faster than real time" as offline. That takes a tenth of a
second of audio to notice, so the first 100 ms of a CLAP render in REAPER can still be late.

A host position that moves by up to 2 samples more or less than the block length is treated as
rounding, not as a jump, so alignment can be off by up to 2 samples in such a host.

## The layout is a contract

Every Topology build loaded at the same time reads the same bytes (`src/layout.rs`):

- a field never moves or changes meaning;
- additions go into the reserved space with a higher `LAYOUT_MINOR`;
- anything else is a new `LAYOUT_MAJOR`, which is part of the segment name, so two majors never
  share a segment.

The sizes (slot count, ring length) belong to whoever creates the segment; everyone else reads
them from the header.

## Tools and tests

`ij-tap-probe list` shows the live taps. `ij-tap-probe watch <name>` meters one.
`ij-tap-probe tone --pulse` publishes a pulsing tone with no DAW, to key a plugin from.

`cargo test -p ij-tap` covers: registry (claim, rename, duplicate ids, full, release), aligned
and newest-sample reads, loop and stop jumps, ring overwrite, stale and gone sources, sample
rate mismatch, the offline wait, a writer and a reader thread racing, no allocation on the audio-thread calls,
hostile values in the shared fields, and three processes on one named segment (publish in one,
exact reads in another, a killed publisher swept, 1024 claims).

## The first two plugins

- **Topology Pulsar** (branch `ij-tap` of the ironjaw-pulsar repository, `plugin/src/tap.rs`) publishes
  its mix (`out `) and each lane (`kick`, `snar`, `clap`, `chh `, `ohh `, `perc`, `tom `, `cym `), nine
  slots per instance, and saves its instance id in the project. Its Link Lead setting (master
  section, off by default) is the "source delays its own signal" option above: one host buffer,
  reported as latency. Leave it off when Pulsar is played live.
- **Topology Spacemaker** (`plugins/ij-spacemaker/src/link.rs`) has a third key source, Link. The
  display's title row then shows which source the key comes from (a list of every live tap) and
  how the link is doing. The choice is saved with the project. While Link is selected Spacemaker
  delays its signal by one host buffer (at most 2048 frames) and reports it.

Developer aids in Spacemaker (environment variables, read on its background thread):
`IJ_TAP_LOG=<file>` appends link statistics four times a second; `IJ_TAP_PICK=<source name>`
makes an instance with nothing picked pick that source, for scripted host tests.

## Host test (2026-12-02)

`music claude.wtij-tap-testbed` holds a private portable REAPER 7.86, a Lua script that builds a
project (Pulsar on one track, a noise bed with Spacemaker on another), renders the bed dry, keyed
through Link and keyed by an ordinary sidechain send, plays it in real time with the master
muted, saves, and reopens. `run_test.ps1 -Phase 1 -Pick "Pulsar Mix"`, then `-Phase 2`;
`analyze.js` compares the renders. CLAP builds, 48 kHz, 512-frame buffers. Results:

- Both plugins load; Pulsar registers nine taps; Spacemaker lists and picks them.
- Offline render, Link against the sidechain send: the cut lines up to the sample (lag 0), and
  the two outputs differ by -47 to -51 dB, in every arrangement tried.
- Real-time playback as built: 29 of 845 buffers in time, the rest one buffer (512 frames) late.
- Real-time playback with Pulsar's Link Lead on: 842 of 843 buffers in time (first shown with a
  stand-in plugin after Pulsar that reports one buffer of latency: 827 of 842).
- Save, quit, reopen with nothing but the project: Spacemaker finds Pulsar again by id and reads
  in time (840 of 841 buffers in playback, 815 of 816 in a render).

## Not done yet

- Not tried in FL Studio or any host but REAPER, and only the CLAP builds were hosted. Nobody
  has clicked the source list inside a DAW (it was checked in the standalone build).
- With Link Lead off, REAPER playback is one buffer late.
- The first 100 ms of a CLAP render in REAPER (see above).
- Events (Pulsar steps, onsets) as a source type. The slot header has a `format` field for it.
- macOS and Linux: the segment is process-local there until a POSIX backend is written.
- Stereo taps, and a different sample rate on the two sides (today: silence, `RateMismatch`).
- A slot whose process dies in the few instructions between taking it and marking it live is
  never reclaimed (until every Topology plugin on the machine is closed).
