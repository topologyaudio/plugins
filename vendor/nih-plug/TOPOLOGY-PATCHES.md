# Topology patches to NIH-plug

This folder is NIH-plug (https://github.com/robbert-vdh/nih-plug, ISC licence, see `LICENSE`) at upstream commit
`de42101`, cut down to the crates the plugins use (`nih_plug`, `nih_plug_derive`, `nih_plug_egui`,
`nih_plug_xtask`), with the changes below. Every change is marked "Topology patch" or "IronJaw patch" in the source.
The workspace `Cargo.toml` points the three crates here with a `[patch]` section.

| File | Change | Why |
| --- | --- | --- |
| `src/wrapper/clap/wrapper.rs` | Two CLAP state fixes ("IronJaw patch") | A corrupt state could ask for any allocation size; the host was not told that values changed |
| `src/wrapper/util/buffer_management.rs` | A bus whose channel pointers are null, or that has no channels, counts as not provided. Auxiliary outputs without host buffers get scratch memory | Hosts pass a switched-off bus as a channel count with null pointers. Upstream built slices from the nulls: Spacemaker crashed with its Key input off, Pulsar with its lane outputs off |
| `src/wrapper/vst3/wrapper.rs`, `src/wrapper/clap/wrapper.rs` | Bus index checks use `>=` (and the input count for inputs) | Upstream read one bus past the array the host passed |
| `src/event_loop/background_thread.rs` | A task for an instance that is gone is skipped; shutdown never panics | Upstream ended the worker thread all instances share, so later tasks never ran and destroying the last instance aborted the host |
| `src/wrapper/state.rs`, `src/params/range.rs` | A stored parameter value outside its range is clamped into it when a state loads; a NaN or infinite one is ignored. Values inside the range are set exactly as stored | Out-of-range numbers in a saved state reached the DSP: 2500, Mono and Pulsar output NaN, Pulsar kept it until reloaded (release candidate 0.3.0) |

Found by the stress tests of 2026-12-03 (`vststress`: `info` layouts, `threads`, `unload`, `state`).
When moving to a newer upstream commit, carry these over and re-run those tests.
