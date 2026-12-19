# Topology Audio

**[Download the Windows member launcher](https://topologyaudio.com/download/)** · [Release notes](https://topologyaudio.com/changelog/) · [Compare plans](https://topologyaudio.com/membership/)

## Members 1.1.5 · Launcher 0.4.9

Use the launcher to install the VST3 and CLAP plugins in your plan. If you already subscribe, use your existing membership. You do not need to buy an update.

- **Updating from an earlier edition?** [Get the new ZIP](https://topologyaudio.com/download/). Back up your song, close the DAW and extract the ZIP into a new folder. Open the launcher in that folder. Keep the same plugin formats and locations, then rescan in your DAW.
- **Already on 1.1.5?** The footer shows the bundled edition. **Check for updates** compares that version with the published release. **Get latest** opens the member download page. Nothing installs in the background.
- **Checking the files?** The Windows build is unsigned. [Compare both SHA-256 checksums](./updates/windows-x64.json) with the downloaded ZIP and extracted launcher. Stop if either differs.

[See the 1.1.5 changes and verification steps](./updates/1.1.5.md) · [Set up your first connected session](https://topologyaudio.com/download/start/)

## Working with the source in this repository

The source here has its own license and build instructions. The member installer is distributed through the Topology Audio website. GitHub’s source archives do not contain the member plugins. Never post recovery codes, licenses, payment details or private project files in an issue.

### Source tree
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
  `crates/ij-ui` has the lock screen that goes with it. See `docs/licensing.md`.
- `plugins/ij-*`: one plugin crate per device.
- `tools/`: test and site helpers. `vstcheck.js`, `lab_data.js` and `crates/ij-render/tools/null.js`
  compare against a private set of reference renders and an offline host, which are not part of this repository;
  they are here to show how the published results were produced.

### Build the repository source on Windows
```
cargo xtask bundle -p ij-gbus -p ij-peq1a -p ij-fet76 -p ij-opto2a -p ij-api2500 -p ij-tape800 --release
```
Bundles land in `target/bundled/`. Use a separate test directory to keep your local build apart from a member installation.

Standalone builds for UI work: `cargo build --release --features standalone -p ij-gbus --bin ij-gbus-standalone`,
then run with `--backend dummy`.

### Repository license
GPL-3.0-or-later (see `LICENSE`). VST is a trademark of Steinberg Media Technologies GmbH. Inter font: SIL Open
Font License (`crates/ij-ui/assets/Inter-OFL-LICENSE.txt`). Product names of the original hardware belong to their
owners; Topology Audio is not affiliated with or endorsed by any hardware maker.
