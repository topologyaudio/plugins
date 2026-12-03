//! Windows named pipes (`\\.\pipe\ironjaw-link-...`), overlapped I/O so every wait has a timeout.
//!
//! - The hub creates the first pipe instance with `FILE_FLAG_FIRST_PIPE_INSTANCE`, so nobody else
//!   can own the name, and with `PIPE_REJECT_REMOTE_CLIENTS`, so only processes on this computer
//!   can connect.
//! - The pipe's security descriptor lets only the current user and SYSTEM open it.
//! - Clients open the pipe with `SECURITY_IDENTIFICATION`: the hub may learn who they are but cannot
//!   act as them.
//! - A pending read stays owned by the connection between calls (the buffer and the OVERLAPPED are
//!   boxed and never move) and is cancelled and waited for on drop.
use super::{Connection, Listener, ReadStatus, Transport};
use std::io;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_IO_PENDING, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE, HANDLE,
    INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
    SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, GetNamedPipeServerProcessId, WaitNamedPipeW, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows_sys::Win32::System::Threading::{CreateEventW, ResetEvent, SetEvent, WaitForMultipleObjects, WaitForSingleObject};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

const PREFIX: &str = r"\\.\pipe\ironjaw-link-";
const BUF: usize = 64 * 1024;

pub struct NamedPipes;

struct Handle(HANDLE);
// a kernel handle may be used and closed from any thread
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}
impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            unsafe { CloseHandle(self.0) };
        }
    }
}

fn last_error() -> io::Error {
    io::Error::last_os_error()
}

fn millis(d: Duration) -> u32 {
    d.as_millis().min((u32::MAX - 1) as u128) as u32
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn new_event() -> io::Result<Handle> {
    // manual reset, not signalled
    let h = unsafe { CreateEventW(null(), 1, 0, null()) };
    if h.is_null() {
        Err(last_error())
    } else {
        Ok(Handle(h))
    }
}

/// A manual-reset event: `set` wakes a waiting read or accept until `reset`.
pub struct Wake {
    ev: Handle,
}
impl Wake {
    pub fn new() -> io::Result<Wake> {
        Ok(Wake { ev: new_event()? })
    }
    pub fn set(&self) {
        unsafe { SetEvent(self.ev.0) };
    }
    pub fn reset(&self) {
        unsafe { ResetEvent(self.ev.0) };
    }
    /// Wait until set or `timeout`; true when set.
    pub fn wait(&self, timeout: Duration) -> bool {
        unsafe { WaitForSingleObject(self.ev.0, millis(timeout)) == WAIT_OBJECT_0 }
    }
}

// owned by one connection, which may move between threads; the kernel only sees its address
unsafe impl Send for Ov {}

/// An OVERLAPPED with its own event; boxed so its address stays put while I/O is pending.
struct Ov {
    ov: OVERLAPPED,
    ev: Handle,
}
impl Ov {
    fn new() -> io::Result<Box<Ov>> {
        let ev = new_event()?;
        let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
        ov.hEvent = ev.0;
        Ok(Box::new(Ov { ov, ev }))
    }
    fn arm(&mut self) -> *mut OVERLAPPED {
        self.ov = unsafe { std::mem::zeroed() };
        self.ov.hEvent = self.ev.0;
        &mut self.ov
    }
}

/// Wait for `a` or the wake; WAIT_OBJECT_0 for `a`, WAIT_OBJECT_0 + 1 for the wake, WAIT_TIMEOUT.
fn wait_either(a: HANDLE, wake: Option<&Wake>, timeout: Duration) -> u32 {
    match wake {
        Some(w) => {
            let hs = [a, w.ev.0];
            unsafe { WaitForMultipleObjects(2, hs.as_ptr(), 0, millis(timeout)) }
        }
        None => unsafe { WaitForSingleObject(a, millis(timeout)) },
    }
}

pub struct PipeConn {
    rd: Box<Ov>,
    wr: Box<Ov>,
    rd_buf: Box<[u8]>,
    rd_pending: bool,
    peer: Option<u32>,
    // last: closed after the pending I/O was cancelled in Drop
    h: Handle,
}

impl PipeConn {
    fn new(h: Handle, server: bool) -> io::Result<PipeConn> {
        let mut pid = 0u32;
        let ok = unsafe { if server { GetNamedPipeClientProcessId(h.0, &mut pid) } else { GetNamedPipeServerProcessId(h.0, &mut pid) } };
        Ok(PipeConn { rd: Ov::new()?, wr: Ov::new()?, rd_buf: vec![0u8; BUF].into_boxed_slice(), rd_pending: false, peer: (ok != 0).then_some(pid), h })
    }
}

impl Connection for PipeConn {
    fn read_some(&mut self, out: &mut Vec<u8>, timeout: Duration, wake: Option<&Wake>) -> io::Result<ReadStatus> {
        if !self.rd_pending {
            let p = self.rd.arm();
            let ok = unsafe { ReadFile(self.h.0, self.rd_buf.as_mut_ptr(), self.rd_buf.len() as u32, null_mut(), p) };
            if ok == 0 && unsafe { GetLastError() } != ERROR_IO_PENDING {
                return Err(last_error());
            }
            // completed or pending: either way the event tells, and GetOverlappedResult has the count
            self.rd_pending = true;
        }
        let r = wait_either(self.rd.ev.0, wake, timeout);
        if r == WAIT_OBJECT_0 {
            let mut n = 0u32;
            let ok = unsafe { GetOverlappedResult(self.h.0, &self.rd.ov, &mut n, 0) };
            self.rd_pending = false;
            if ok == 0 {
                return Err(last_error());
            }
            out.extend_from_slice(&self.rd_buf[..n as usize]);
            Ok(ReadStatus::Data(n as usize))
        } else if r == WAIT_OBJECT_0 + 1 {
            Ok(ReadStatus::Woken)
        } else if r == WAIT_TIMEOUT {
            Ok(ReadStatus::Timeout)
        } else {
            Err(last_error())
        }
    }

    fn write_all(&mut self, data: &[u8], timeout: Duration) -> io::Result<()> {
        let deadline = Instant::now() + timeout;
        let mut off = 0;
        while off < data.len() {
            let chunk = (data.len() - off).min(BUF) as u32;
            let p = self.wr.arm();
            let ok = unsafe { WriteFile(self.h.0, data[off..].as_ptr(), chunk, null_mut(), p) };
            if ok == 0 && unsafe { GetLastError() } != ERROR_IO_PENDING {
                return Err(last_error());
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if unsafe { WaitForSingleObject(self.wr.ev.0, millis(left)) } != WAIT_OBJECT_0 {
                let mut n = 0u32;
                unsafe {
                    CancelIoEx(self.h.0, &self.wr.ov);
                    GetOverlappedResult(self.h.0, &self.wr.ov, &mut n, 1);
                }
                return Err(io::Error::new(io::ErrorKind::TimedOut, "peer is not reading"));
            }
            let mut n = 0u32;
            if unsafe { GetOverlappedResult(self.h.0, &self.wr.ov, &mut n, 0) } == 0 {
                return Err(last_error());
            }
            off += n as usize;
        }
        Ok(())
    }

    fn peer_pid(&self) -> Option<u32> {
        self.peer
    }

    fn writer(&self) -> io::Result<Box<dyn Connection>> {
        use windows_sys::Win32::Foundation::{DuplicateHandle, DUPLICATE_SAME_ACCESS};
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        let mut h2 = std::ptr::null_mut();
        let ok = unsafe { DuplicateHandle(GetCurrentProcess(), self.h.0, GetCurrentProcess(), &mut h2, 0, 0, DUPLICATE_SAME_ACCESS) };
        if ok == 0 {
            return Err(last_error());
        }
        Ok(Box::new(PipeConn { rd: Ov::new()?, wr: Ov::new()?, rd_buf: vec![0u8; 16].into_boxed_slice(), rd_pending: false, peer: self.peer, h: Handle(h2) }))
    }
}

impl Drop for PipeConn {
    fn drop(&mut self) {
        if self.rd_pending {
            let mut n = 0u32;
            unsafe {
                CancelIoEx(self.h.0, &self.rd.ov);
                GetOverlappedResult(self.h.0, &self.rd.ov, &mut n, 1);
            }
        }
    }
}

/// A security descriptor that lets only the current user and SYSTEM open the pipe.
struct Sd(*mut core::ffi::c_void);
unsafe impl Send for Sd {}
impl Drop for Sd {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { windows_sys::Win32::Foundation::LocalFree(self.0 as _) };
        }
    }
}

/// The current user's SID as text ("S-1-5-21-...").
fn user_sid() -> io::Result<String> {
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut tok = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok) == 0 {
            return Err(last_error());
        }
        let tok = Handle(tok);
        let mut buf = vec![0u64; 64]; // aligned, 512 bytes is plenty for TOKEN_USER
        let mut len = 0u32;
        if GetTokenInformation(tok.0, TokenUser, buf.as_mut_ptr() as _, (buf.len() * 8) as u32, &mut len) == 0 {
            return Err(last_error());
        }
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut w: *mut u16 = std::ptr::null_mut();
        if ConvertSidToStringSidW(user.User.Sid, &mut w) == 0 {
            return Err(last_error());
        }
        let mut n = 0;
        while *w.add(n) != 0 {
            n += 1;
        }
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(w, n));
        windows_sys::Win32::Foundation::LocalFree(w as _);
        Ok(s)
    }
}

fn owner_only_sd() -> io::Result<Sd> {
    use windows_sys::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
    // protected DACL: full access for SYSTEM and this user, nobody else
    let sddl = wide(&format!("D:P(A;;GA;;;SY)(A;;GA;;;{})", user_sid()?));
    let mut sd = std::ptr::null_mut();
    if unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut sd, std::ptr::null_mut()) } == 0 {
        return Err(last_error());
    }
    Ok(Sd(sd))
}

pub struct PipeListener {
    sd: Sd,
    address: String,
    wname: Vec<u16>,
    /// the instance waiting for a client: handle, its connect OVERLAPPED, and whether a client was
    /// already there when it was created
    cur: Option<(Handle, Box<Ov>, bool)>,
    first: bool,
}

impl PipeListener {
    fn create_instance(&mut self) -> io::Result<()> {
        let mut flags = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
        if self.first {
            flags |= FILE_FLAG_FIRST_PIPE_INSTANCE;
        }
        let sa = windows_sys::Win32::Security::SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<windows_sys::Win32::Security::SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.sd.0,
            bInheritHandle: 0,
        };
        let h = unsafe {
            CreateNamedPipeW(
                self.wname.as_ptr(),
                flags,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                BUF as u32,
                BUF as u32,
                0,
                &sa,
            )
        };
        if h == INVALID_HANDLE_VALUE {
            return Err(last_error());
        }
        let h = Handle(h);
        self.first = false;
        let mut ov = Ov::new()?;
        let ok = unsafe { ConnectNamedPipe(h.0, ov.arm()) };
        let mut ready = ok != 0;
        if ok == 0 {
            match unsafe { GetLastError() } {
                ERROR_IO_PENDING => {}
                ERROR_PIPE_CONNECTED => ready = true,
                _ => return Err(last_error()),
            }
        }
        if ready {
            unsafe { SetEvent(ov.ev.0) };
        }
        self.cur = Some((h, ov, ready));
        Ok(())
    }
}

impl Listener for PipeListener {
    fn accept(&mut self, timeout: Duration, wake: Option<&Wake>) -> io::Result<Option<Box<dyn Connection>>> {
        if self.cur.is_none() {
            self.create_instance()?;
        }
        let ev = self.cur.as_ref().map(|c| c.1.ev.0).unwrap();
        let r = wait_either(ev, wake, timeout);
        if r != WAIT_OBJECT_0 {
            return if r == WAIT_TIMEOUT || r == WAIT_OBJECT_0 + 1 { Ok(None) } else { Err(last_error()) };
        }
        let (h, ov, ready) = self.cur.take().unwrap();
        let connected = ready || {
            let mut n = 0u32;
            unsafe { GetOverlappedResult(h.0, &ov.ov, &mut n, 0) != 0 }
        };
        drop(ov);
        // the next instance is ready before this one is handed out, so clients rarely see "busy"
        let next = self.create_instance();
        let conn = if connected { Some(Box::new(PipeConn::new(h, true)?) as Box<dyn Connection>) } else { None };
        next?;
        Ok(conn)
    }

    fn address(&self) -> &str {
        &self.address
    }
}

impl Drop for PipeListener {
    fn drop(&mut self) {
        if let Some((h, ov, ready)) = &self.cur {
            if !ready {
                let mut n = 0u32;
                unsafe {
                    CancelIoEx(h.0, &ov.ov);
                    GetOverlappedResult(h.0, &ov.ov, &mut n, 1);
                }
            }
        }
    }
}

impl Transport for NamedPipes {
    fn listen(&self, address: &str) -> io::Result<Box<dyn Listener>> {
        if !self.valid_address(address) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not an ij-link pipe name"));
        }
        let mut l = PipeListener { sd: owner_only_sd()?, address: address.to_string(), wname: wide(address), cur: None, first: true };
        l.create_instance()?;
        Ok(Box::new(l))
    }

    fn connect(&self, address: &str) -> io::Result<Box<dyn Connection>> {
        if !self.valid_address(address) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not an ij-link pipe name"));
        }
        let w = wide(address);
        for attempt in 0..2 {
            let h = unsafe {
                CreateFileW(
                    w.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    0,
                    null(),
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                    null_mut(),
                )
            };
            if h != INVALID_HANDLE_VALUE {
                return Ok(Box::new(PipeConn::new(Handle(h), false)?));
            }
            if attempt == 0 && unsafe { GetLastError() } == ERROR_PIPE_BUSY {
                unsafe { WaitNamedPipeW(w.as_ptr(), 100) };
                continue;
            }
            return Err(last_error());
        }
        Err(io::Error::new(io::ErrorKind::WouldBlock, "pipe busy"))
    }

    fn valid_address(&self, address: &str) -> bool {
        // only the local pipe namespace ("\\.\pipe\"), never "\\server\pipe\": nothing leaves the computer
        match address.strip_prefix(PREFIX) {
            Some(rest) => !rest.is_empty() && rest.len() <= 64 && rest.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
            None => false,
        }
    }

    fn new_address(&self, pid: u32) -> String {
        format!("{PREFIX}{pid}-{}", &crate::new_uuid()[..16])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pipe_admits_only_this_user_and_system() {
        use windows_sys::Win32::Security::Authorization::{ConvertSecurityDescriptorToStringSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1, SE_KERNEL_OBJECT};
        use windows_sys::Win32::Security::DACL_SECURITY_INFORMATION;
        let t = NamedPipes;
        let addr = t.new_address(std::process::id());
        let l = PipeListener { sd: owner_only_sd().unwrap(), address: addr.clone(), wname: wide(&addr), cur: None, first: true };
        let mut l = l;
        l.create_instance().unwrap();
        let h = l.cur.as_ref().unwrap().0 .0;
        let text = unsafe {
            let mut sd = std::ptr::null_mut();
            let mut dacl = std::ptr::null_mut();
            assert_eq!(GetSecurityInfo(h, SE_KERNEL_OBJECT, DACL_SECURITY_INFORMATION, null_mut(), null_mut(), &mut dacl, null_mut(), &mut sd), 0);
            let mut w: *mut u16 = null_mut();
            assert_ne!(ConvertSecurityDescriptorToStringSecurityDescriptorW(sd, SDDL_REVISION_1, DACL_SECURITY_INFORMATION, &mut w, null_mut()), 0);
            let mut n = 0;
            while *w.add(n) != 0 {
                n += 1;
            }
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(w, n));
            windows_sys::Win32::Foundation::LocalFree(w as _);
            windows_sys::Win32::Foundation::LocalFree(sd as _);
            s
        };
        let me = user_sid().unwrap();
        assert!(text.starts_with("D:P"), "{text}");
        assert!(text.contains(";;;SY)") && text.contains(&format!(";;;{me})")), "{text}");
        assert_eq!(text.matches("(A;").count(), 2, "exactly two grants: {text}");
        assert!(!text.contains("WD") && !text.contains("AN") && !text.contains(";BU)"), "{text}");
        // this user can still connect
        assert!(t.connect(&addr).is_ok());
    }
}
