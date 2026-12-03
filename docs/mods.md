# Links and humanize on dials

Every continuous dial of a Topology plugin can follow another Topology plugin's audio (a link) or vary at
random (humanize). The user-facing side is in `topology-brand/ui/BENCH.md` ("Links and humanize") and
`design/DESIGN.md`; this page is for whoever works on the code.

- `crates/ij-ui/src/mods.rs`: the engine. One `Mods` per instance. It publishes the instance's input and
  output as ij-tap taps (`in  `, `out `, see `docs/tap.md`), reads the taps its routes name, runs a detector
  band and an attack/release follower per link and a smoothed random generator per humanize route, and stores
  one offset per parameter. `ij_ui::link::Eff::eff()` adds the offset inside `Mods::scope()`, so the model
  sees base + offset while the host parameter stays where the user or automation put it.
- `crates/ij-ui/src/modui.rs`: the right-click menu, the range arc and depth bar on a dial, the Manage links panel.
- `ij_device_plugin!` wires all of it: `Mods::new`, `keep_fresh`, state under the field `ij-mods`,
  `prepare`, `publish_in` / `publish_out`, and `advance` in chunks of 64 samples while a route is in effect.
  Spacemaker does the same by hand.

## Timing

In real time a link reads the source at its own timeline position when the source ran earlier in the buffer
cycle, otherwise the newest audio, at most one host buffer late (the same rules as `docs/tap.md`). In an
offline render the listener waits for the source's track (`Reader::read_waiting`, at most 25 ms per chunk),
because a host that renders tracks in turns would otherwise hand it stale audio. Offline is taken from
`ProcessMode::Offline` or, for hosts that do not say (REAPER with CLAP), from audio arriving more than 2.5
times faster than real time; that takes a tenth of a second of audio to notice.

Humanize is free-running: two renders of the same bar differ unless they start from the same state.

## Host test (2026-12-03)

`tools/hosttest/` holds the script for a private portable REAPER (copy of the ij-tap testbed, here
`music claude\.wt\topology-testbed`): a pulsed 200 Hz tone through FET-76 on one track, a steady noise bed
through G-Bus on another, G-Bus's Make Up dial linked to the FET-76 instance at full depth
(`run_test.ps1 -Phase 1 -Pick "G-Bus|makeup|FET-76|1.0"`, then `-Phase 2`, then `node analyze.js dry link`).
REAPER 7.86, CLAP and VST3 builds (`IJ_TEST_FORMAT=VST3`), 48 kHz. Results:

- Both plugins load as "Topology ... (Topology Audio)".
- Real-time playback: the link's level follows the tone (0.55 while it sounds, 0 between), status Live.
- Save, quit, reopen with nothing but the project: the link is back (it is in the plugin state).
- Offline render of the reopened project, against the same G-Bus with no link (a control run): the bed is
  8.3 dB louder while the tone sounds, which is the dial's 15 dB range times the link's level of 0.55, and
  1.7 dB louder 150 to 450 ms after the tone stops (the release tail). The gain passes its halfway point 0 to
  20 ms after each tone start. Before the offline wait was added the same render moved it by only 1.4 dB.
- The control run shows no tone-related change (0.2 dB between the two halves of each second).
- The same test with the VST3 builds gives the same numbers.
- The host parameter stays at 0.0 dB throughout.

Developer aids (environment variables, read on a background thread, off unless set):
`IJ_MODS_PICK=product|parameter id|part of a source name|depth` makes an instance with no routes create that
link; `IJ_MODS_LOG=product|file` logs each route's depth, level and status ten times a second;
`IJ_MODS_DEMO=dial|panel` makes a standalone add a demo link and humanize for screenshots.

Not tested: FL Studio or any host but REAPER, CPU cost with many routes, a link between different sample rates
(reads as silence, status "Sample rates differ").

## New plugins in a host (2026-12-03)

`tools/hosttest/test_new.lua` (`run_new.ps1`) loads Meter, Unmask, Mono, Align and Limiter as VST3 on one track in
the private REAPER, at neutral settings (Limiter ceiling 0 dBTP, so nothing is limited), and renders the track with
the chain bypassed and enabled. All five load under the vendor Topology Audio; REAPER reads the Limiter's 96 samples
of latency and compensates it (best alignment lag 0). The two renders null to the last bit of 24-bit: 14 of
768 000 samples differ by one step (-138.5 dBFS), which is the file's rounding, not the plugins.

## Linked reads in a host (2026-12-03, release candidate 0.3.0)

`tools/hosttest/run_linked.ps1` runs `test_linked.lua` in the private REAPER (7.86) on its own Win32 desktop (no window
on the user's screen, no focus), as VST3 and as CLAP. Known signals from `make_media.js`: a 1 kHz tone at -23 dBFS
(Meter, own mode, the stereo source), band noise at 250 Hz and 2 kHz (Mono, the source for Align and Unmask), that
noise 120 samples late and upside down (Align), other noise sharing only the 2 kHz band (Unmask), and a Meter in
"Linked track" mode. Phase 1 picks the sources with `IJ_TAP_PICK` and saves; phase 2 reopens with no hint, so the
links have to come back from the project. Readings go to `IJ_TAP_LOG` (see `crates/ij-ui/src/devtap.rs`); `judge.js`
decides. Result in both formats and both phases: Align +120.00 samples, inverted, on every reading; Unmask fights
in the 2 kHz region and never at 250 Hz or 8 kHz; the linked Meter reads -23.0 LUFS (momentary and integrated).
The first runs found Align a host block early or late now and then (REAPER processes tracks in parallel); it now
reads the reference a fixed distance back on the timeline and delays its own copy as much.

Not tested in a host: anything in FL Studio.
