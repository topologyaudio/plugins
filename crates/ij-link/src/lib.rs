//! ij-link: lets a hub (IronJaw Cohort) see and talk to every IronJaw plugin loaded in a DAW session.
//!
//! Everything stays on the computer. Plugins never open a socket: they talk to the hub over a local
//! named pipe (`\\.\pipe\...`, remote clients rejected), found through small files in one folder
//! (see [`discovery`]). The protocol is JSON lines ([`proto`]); `docs/link.md` describes it.
//!
//! Modules:
//! - [`proto`]: the messages, versioned, size-capped, validated.
//! - [`transport`]: a small connection trait and the Windows named pipe implementation.
//! - [`discovery`]: the hub files in `%APPDATA%\IronJaw\link` (or `IJ_LINK_DIR`).
//! - [`fp`]: block fingerprints computed on the audio thread and the lock-free ring that carries them.
//! - [`chain`]: works out which plugins share a channel, and in what order, from the fingerprints.
//! - [`client`]: the plugin side, one background thread per plugin binary.
//! - [`hub`]: the hub side, a library for Cohort to embed.
pub mod chain;
pub mod client;
pub mod discovery;
pub mod fp;
pub mod hub;
pub mod proto;
pub mod transport;

use std::sync::OnceLock;
use std::time::Instant;

/// Library version, sent in `hello` / `welcome` for troubleshooting.
pub const LIB_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Keeps this module (the plugin file) in memory until the host process ends.
///
/// Call it wherever a thread is started that is not joined before the plugin instance is gone.
/// A host may unload the plugin file as soon as the last instance is destroyed (REAPER does for
/// CLAP, plugin scanners do); a thread that wakes up after that runs code that is no longer there
/// and takes the host down. Cheap to call again: only the first call does anything.
/// Windows only for now; elsewhere it does nothing.
pub fn pin_module() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_PIN};
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            let mut module = std::ptr::null_mut();
            // the address of this function lies in this module
            let here = pin_module as *const () as *const u16;
            unsafe { GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN, here, &mut module) };
        });
    }
}

/// Milliseconds since the first call in this process (monotonic). Not for the audio thread.
pub fn now_ms() -> u64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// Seconds since the Unix epoch.
pub fn unix_time() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// A fresh instance id: 32 lowercase hex characters (128 bits from the OS-seeded hasher, the time,
/// the process id and a counter).
pub fn new_uuid() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let mut parts = [0u64; 2];
    for (i, part) in parts.iter_mut().enumerate() {
        let mut h = RandomState::new().build_hasher();
        h.write_u128(t);
        h.write_u64(n);
        h.write_u32(std::process::id());
        h.write_usize(i);
        *part = h.finish();
    }
    format!("{:016x}{:016x}", parts[0], parts[1])
}
