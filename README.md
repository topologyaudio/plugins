# Topology Audio plugins

Free, open-source analog-modeled audio plugins (VST3 + CLAP), written in Rust with
[nih-plug](https://github.com/robbert-vdh/nih-plug). Site: https://topologyaudio.com

**Download:** get the launcher or the plain zip files from the [latest release](https://github.com/topologyaudio/plugins/releases/latest).
The launcher is one file that installs, updates and removes every plugin. Questions and requests:
[Discord](https://discord.gg/NVm9WbSSwp). Bugs: [issues](https://github.com/topologyaudio/plugins/issues).

| Plugin | Device | Latency |
| --- | --- | --- |
| Topology G-Bus | Console bus compressor | 0 |
| Topology P-EQ 1A | Passive tube program EQ | 48 |
| Topology FET-76 | FET limiting amplifier | 48 |
| Topology Opto-2A | Optical tube leveling amplifier | 48 |
| Topology 2500 | VCA bus compressor with Thrust | 48 |
| Topology Tape 800 | 24-track tape machine | 74 |

Each model works at circuit level (triodes, JFET gain cell, opto cell, transformer flux, a tape saturation curve); all
but G-Bus run 4x oversampled. Each is scored on level match and on character (harmonics, transients) against reference behaviour, target 90%+
on both.

## Layout
- `crates/ij-dsp`: the six models. No dependencies, no allocation while processing.
- `crates/ij-ui`: the shared Topology Audio look (Graphite colours, Bench window layout) for nih-plug + egui. See
  `design/DESIGN.md`.
- `crates/ij-render`: offline renderer (`ij-render <model> in.wav out.wav knob=value ...`) used for testing.
- `crates/ij-launcher`: the Topology Launcher (eframe). Works offline from the plugins it carries; contacts
  github.com only when the user checks for updates, and topologyaudio.com only for a user who signs in for premium
  plugins. Build with `tools/build_launcher.ps1` after bundling the plugins.
- `crates/ij-link`: the local link that lets a hub (Topology Cohort) see and control every Topology plugin in a
  session, over a local named pipe (no network code). `ij-link-monitor` is a console hub for trying it. See
  `docs/link.md`.
- `crates/ij-license`: reads and verifies the per-user licence file for premium plugins (verify only, no network).
  The free plugins do not use it. `crates/ij-ui` has the lock screen that goes with it. See `docs/licensing.md`.
- `plugins/ij-*`: one plugin crate per device.
- `tools/`: test and site helpers. `vstcheck.js`, `lab_data.js` and `crates/ij-render/tools/null.js`
  compare against a private set of reference renders and an offline host, which are not part of this repository;
  they are here to show how the published results were produced.

## Build (Windows)
```
cargo xtask bundle -p ij-gbus -p ij-peq1a -p ij-fet76 -p ij-opto2a -p ij-api2500 -p ij-tape800 --release
```
Bundles land in `target/bundled/`. Copy the `.vst3` folders to `C:\Program Files\Common Files\VST3` and the
`.clap` files to `C:\Program Files\Common Files\CLAP`.

Standalone builds for UI work: `cargo build --release --features standalone -p ij-gbus --bin ij-gbus-standalone`,
then run with `--backend dummy`.

## License
GPL-3.0-or-later (see `LICENSE`). VST is a trademark of Steinberg Media Technologies GmbH. Inter font: SIL Open
Font License (`crates/ij-ui/assets/Inter-OFL-LICENSE.txt`). Product names of the original hardware belong to their
owners; Topology Audio is not affiliated with or endorsed by any hardware maker.
