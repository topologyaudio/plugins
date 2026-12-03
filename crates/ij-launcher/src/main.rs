//! IronJaw Launcher: installs, updates and removes the IronJaw plugins from one self-contained
//! exe. The plugin bundles are embedded (see build.rs and payload.rs); there is no network code.
//!
//! - `gui.rs`      the window (eframe/egui, custom painted in the IronJaw look)
//! - `ops.rs`      install / remove / status on given folders, and installed.json
//! - `cli.rs`      headless flags for tests and automation
//! - `elevate.rs`  the UAC step: the window is unelevated, only the install step runs as admin
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod cli;
mod elevate;
mod gui;
mod ops;
mod payload;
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
