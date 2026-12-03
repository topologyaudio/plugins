//! Topology Launcher: installs, updates and removes the Topology plugins from one self-contained
//! exe. The plugin bundles are embedded (see build.rs and payload.rs), so it works with no
//! connection. It contacts github.com only when the user checks for updates (release.rs): to read
//! the release list and, if asked, to download a plugin that is newer than the embedded one.
//!
//! - `gui.rs`      the window (eframe/egui, custom painted in the IronJaw look)
//! - `ops.rs`      install / update / remove / status on given folders, and installed.json
//! - `release.rs`  the release list, downloads and their checks (the only network code)
//! - `cli.rs`      headless flags for tests and automation
//! - `elevate.rs`  the UAC step: the window is unelevated, only the install step runs as admin
//! - `settings.rs` the per-user "check when the launcher opens" switch (off by default)
//! - `account.rs`  signing in with Patreon and renewing the licence for premium plugins; talks
//!   to topologyaudio.com, and only for a user who signs in (docs/licensing.md)
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod account;
mod cli;
mod elevate;
mod gui;
mod ops;
mod payload;
mod release;
mod settings;
mod theme;

fn main() {
    // lossy on purpose: odd bytes in an argument must not stop the launcher from starting
    let args: Vec<String> = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    let code = match cli::parse(&args) {
        cli::Mode::Gui(over) => gui::run(over),
        cli::Mode::Headless(cmd) => cli::run(cmd),
        cli::Mode::Usage { error, result } => cli::usage(&error, result.as_ref()),
    };
    std::process::exit(code);
}
