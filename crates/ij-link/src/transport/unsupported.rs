//! Placeholder for platforms without a transport yet (Unix domain sockets go here). Everything
//! fails with `Unsupported`, so the client simply never finds a hub.
use super::{Connection, Listener, Transport};
use std::io;
use std::sync::{Condvar, Mutex};
use std::time::Duration;

pub struct Unsupported;

fn no<T>() -> io::Result<T> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "ij-link has no transport on this platform yet"))
}

impl Transport for Unsupported {
    fn listen(&self, _: &str) -> io::Result<Box<dyn Listener>> {
        no()
    }
    fn connect(&self, _: &str) -> io::Result<Box<dyn Connection>> {
        no()
    }
    fn valid_address(&self, _: &str) -> bool {
        false
    }
    fn new_address(&self, pid: u32) -> String {
        format!("ironjaw-link-{pid}")
    }
}

/// A settable flag that a thread can wait on.
pub struct Wake {
    set: Mutex<bool>,
    cv: Condvar,
}
impl Wake {
    pub fn new() -> io::Result<Wake> {
        Ok(Wake { set: Mutex::new(false), cv: Condvar::new() })
    }
    pub fn set(&self) {
        *self.set.lock().unwrap() = true;
        self.cv.notify_all();
    }
    pub fn reset(&self) {
        *self.set.lock().unwrap() = false;
    }
    /// Wait until set or `timeout`; true when set.
    pub fn wait(&self, timeout: Duration) -> bool {
        let g = self.set.lock().unwrap();
        let (g, _) = self.cv.wait_timeout_while(g, timeout, |s| !*s).unwrap();
        *g
    }
}
