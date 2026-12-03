//! Developer aids for scripted host tests of the plugins that read another track through Topology
//! Link (Align, Unmask, Meter), like Spacemaker's `IJ_TAP_PICK` / `IJ_TAP_LOG`. Inert unless the
//! variable is set; nothing here runs on the audio thread.
//!
//! - `IJ_TAP_PICK=<product>=<source name>;<product>=<source name>`: an instance of that product with
//!   nothing picked picks the live source of exactly that name published from the same host process
//!   (what a click in its editor does; never an instance in another program).
//! - `IJ_TAP_LOG=<file>`: every instance appends one line with its reading about once a second, and
//!   measures as if its editor were open.
use ij_tap::{InstanceId, Source, Taps};
use std::io::Write;

/// The live source the pick hint names for `product`, other than this instance itself.
pub fn pick(product: &str, own: InstanceId) -> Option<Source> {
    let hint = std::env::var("IJ_TAP_PICK").ok()?;
    let wanted = hint.split(';').find_map(|e| e.split_once('=').filter(|(p, _)| p.trim() == product).map(|(_, n)| n.trim().to_string()))?;
    let taps = Taps::global()?;
    taps.sources().into_iter().find(|s| s.id != own && s.active && s.same_process && s.name == wanted)
}

/// A log file is set: measure as if someone were looking.
pub fn logging() -> bool {
    std::env::var_os("IJ_TAP_LOG").is_some()
}

/// Append `line` to the log file, if one is set.
pub fn log(line: &str) {
    let Some(path) = std::env::var_os("IJ_TAP_LOG") else { return };
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{} {line}", ij_link::now_ms());
    }
}
