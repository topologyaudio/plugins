# IronJaw

Free, open-source analog-modeled audio plugins (VST3 + CLAP), written in Rust with
[nih-plug](https://github.com/robbert-vdh/nih-plug). Site: https://ironjawaudio.com

**Download:** get the launcher or the plain zip files from the [latest release](https://github.com/ironjawaudio/ironjaw/releases/latest).
The launcher is one file that installs, updates and removes every plugin. Questions and requests:
[Discord](https://discord.gg/NVm9WbSSwp). Bugs: [issues](https://github.com/ironjawaudio/ironjaw/issues).

| Plugin | Device | Latency |
| --- | --- | --- |
| IronJaw G-Bus | Console bus compressor | 0 |
| IronJaw P-EQ 1A | Passive tube program EQ | 48 |
| IronJaw FET-76 | FET limiting amplifier | 48 |
| IronJaw Opto-2A | Optical tube leveling amplifier | 48 |
| IronJaw 2500 | VCA bus compressor with Thrust | 48 |
| IronJaw Tape 800 | 24-track tape machine | 74 |

Each model works at circuit level (triodes, JFET gain cell, opto cell, transformer and tape hysteresis), oversampled
4x, and is scored on level match and on character (harmonics, transients) against reference behaviour, target 90%+
on both.

## Layout
- `crates/ij-dsp`: the six models. No dependencies, no allocation while processing.
- `crates/ij-ui`: the shared IronJaw look (flat matte grey, orange accent) for nih-plug + egui. See
  `design/DESIGN.md`.
- `crates/ij-render`: offline renderer (`ij-render <model> in.wav out.wav knob=value ...`) used for testing.
- `crates/ij-launcher`: the IronJaw Launcher (eframe). Works offline from the plugins it carries; contacts
  github.com only when the user checks for updates. Build with `tools/build_launcher.ps1` after bundling the plugins.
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
owners; IronJaw is not affiliated with or endorsed by any hardware maker.
