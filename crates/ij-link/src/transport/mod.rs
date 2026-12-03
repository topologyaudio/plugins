//! Local connections between a hub and plugins.
//!
//! The rest of the crate only sees the traits here, so another local transport (Unix domain
//! sockets on macOS and Linux) can be added next to the named pipe one without touching the
//! client or the hub. Every call that can wait takes a timeout, and reads can also be cut short by
//! a [`Wake`], so no thread ever blocks forever on a peer that stopped answering.
use std::io;
use std::time::Duration;

#[cfg(windows)]
mod pipe;
#[cfg(windows)]
pub use pipe::{NamedPipes, Wake};

#[cfg(not(windows))]
mod unsupported;
#[cfg(not(windows))]
pub use unsupported::{Unsupported as NamedPipes, Wake};

/// What a read produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadStatus {
    /// this many bytes were appended
    Data(usize),
    /// nothing arrived within the timeout
    Timeout,
    /// the wake handle was set
    Woken,
}

/// One connected peer. Not shared between threads: one thread owns it.
pub trait Connection: Send {
    /// Append whatever arrives to `out`, waiting at most `timeout`, or until `wake` is set.
    /// An error means the connection is gone.
    fn read_some(&mut self, out: &mut Vec<u8>, timeout: Duration, wake: Option<&Wake>) -> io::Result<ReadStatus>;
    /// Write everything or fail; never waits longer than `timeout` (a peer that stopped reading
    /// gets disconnected instead of stalling the caller).
    fn write_all(&mut self, data: &[u8], timeout: Duration) -> io::Result<()>;
    /// The process id on the other end, when the transport can tell.
    fn peer_pid(&self) -> Option<u32>;
    /// A second handle on the same connection for writing from another thread, so a slow write
    /// never stops the owner from reading (two peers both blocked writing would stall each other).
    fn writer(&self) -> io::Result<Box<dyn Connection>> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "no separate writer"))
    }
}

/// The hub's end: hands out connections.
pub trait Listener: Send {
    /// Wait up to `timeout` (or until `wake`) for the next peer.
    fn accept(&mut self, timeout: Duration, wake: Option<&Wake>) -> io::Result<Option<Box<dyn Connection>>>;
    /// The address peers connect to (written into the hub file).
    fn address(&self) -> &str;
}

pub trait Transport: Send + Sync {
    /// Start listening on `address` (fails if someone else already owns it).
    fn listen(&self, address: &str) -> io::Result<Box<dyn Listener>>;
    fn connect(&self, address: &str) -> io::Result<Box<dyn Connection>>;
    /// True for an address of this transport that stays on this computer. Clients refuse
    /// anything else, whatever a hub file says.
    fn valid_address(&self, address: &str) -> bool;
    /// A fresh unique address for a hub in process `pid`.
    fn new_address(&self, pid: u32) -> String;
}

/// The transport for this platform.
pub fn platform() -> &'static dyn Transport {
    static T: NamedPipes = NamedPipes;
    &T
}
