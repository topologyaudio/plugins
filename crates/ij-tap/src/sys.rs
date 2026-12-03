//! What the operating system provides: the named memory both sides map, a clock every process
//! agrees on, and "is that process still running".
//!
//! Windows has the real thing. Elsewhere the segment is plain process memory for now (links work
//! between plugins loaded in the same process and in the same binary only); a POSIX `shm_open`
//! backend goes here when the plugins ship for macOS or Linux.
use crate::TapError;
use std::alloc::Layout;
use std::ptr::NonNull;

pub(crate) struct Segment {
    base: NonNull<u8>,
    len: usize,
    backing: Backing,
}
enum Backing {
    Heap(Layout),
    #[cfg(windows)]
    Shared(windows_sys::Win32::Foundation::HANDLE),
}
// The memory is only ever touched through atomics.
unsafe impl Send for Segment {}
unsafe impl Sync for Segment {}

impl Segment {
    pub fn base(&self) -> *mut u8 {
        self.base.as_ptr()
    }
    pub fn len(&self) -> usize {
        self.len
    }

    /// Zeroed memory that only this process sees.
    pub fn heap(len: usize) -> Result<Self, TapError> {
        let layout = Layout::from_size_align(len.max(1), 4096).map_err(|_| TapError::BadConfig)?;
        // SAFETY: the layout has a non-zero size.
        let ptr = unsafe { std::alloc::alloc_zeroed(layout) };
        let base = NonNull::new(ptr).ok_or(TapError::Os(0))?;
        Ok(Self { base, len, backing: Backing::Heap(layout) })
    }

    /// Opens the named segment of this logon session, creating it (`len` bytes of reserved
    /// address space, nothing committed) when it does not exist yet. An existing segment keeps its
    /// own size. Call `commit` for a range before touching it.
    #[cfg(windows)]
    pub fn shared(name: &str, len: usize) -> Result<Self, TapError> {
        use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, MapViewOfFile, VirtualQuery, FILE_MAP_ALL_ACCESS, MEMORY_BASIC_INFORMATION,
            PAGE_READWRITE, SEC_RESERVE,
        };
        let wide: Vec<u16> = format!("Local\\{name}").encode_utf16().chain(std::iter::once(0)).collect();
        let size = len as u64;
        // SAFETY: plain Win32 calls with valid arguments; every failure path is checked.
        unsafe {
            let handle = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE | SEC_RESERVE,
                (size >> 32) as u32,
                size as u32,
                wide.as_ptr(),
            );
            if handle.is_null() {
                return Err(TapError::Os(GetLastError()));
            }
            let view = MapViewOfFile(handle, FILE_MAP_ALL_ACCESS, 0, 0, 0); // 0 = the whole section
            let Some(base) = NonNull::new(view.Value as *mut u8) else {
                let err = GetLastError();
                CloseHandle(handle);
                return Err(TapError::Os(err));
            };
            // The view's size: walk its regions (committed and reserved runs are separate regions).
            let mut mapped = 0usize;
            for _ in 0..65536 {
                let mut info: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
                let at = (view.Value as *const u8).add(mapped);
                let got = VirtualQuery(at.cast(), &mut info, std::mem::size_of::<MEMORY_BASIC_INFORMATION>());
                if got == 0 || info.AllocationBase != view.Value || info.RegionSize == 0 {
                    break;
                }
                mapped += info.RegionSize;
            }
            Ok(Self { base, len: mapped, backing: Backing::Shared(handle) })
        }
    }
}

impl Segment {
    /// Makes `len` bytes at `offset` usable (zero-filled the first time, untouched afterwards).
    /// Other processes that map the segment see the same pages. A system call: never on the
    /// audio thread.
    pub fn commit(&self, offset: usize, len: usize) -> Result<(), TapError> {
        if offset.checked_add(len).is_none_or(|end| end > self.len) {
            return Err(TapError::Incompatible("range outside the mapping"));
        }
        match self.backing {
            Backing::Heap(_) => Ok(()),
            #[cfg(windows)]
            Backing::Shared(_) => {
                use windows_sys::Win32::Foundation::GetLastError;
                use windows_sys::Win32::System::Memory::{VirtualAlloc, MEM_COMMIT, PAGE_READWRITE};
                // SAFETY: the range lies inside our view of the section.
                unsafe {
                    let at = self.base.as_ptr().add(offset);
                    if VirtualAlloc(at.cast(), len, MEM_COMMIT, PAGE_READWRITE).is_null() {
                        return Err(TapError::Os(GetLastError()));
                    }
                }
                Ok(())
            }
        }
    }
}

impl Drop for Segment {
    fn drop(&mut self) {
        match self.backing {
            // SAFETY: allocated in `heap` with this layout.
            Backing::Heap(layout) => unsafe { std::alloc::dealloc(self.base.as_ptr(), layout) },
            #[cfg(windows)]
            Backing::Shared(handle) => {
                use windows_sys::Win32::Foundation::CloseHandle;
                use windows_sys::Win32::System::Memory::{UnmapViewOfFile, MEMORY_MAPPED_VIEW_ADDRESS};
                // SAFETY: the view and the handle came from `shared` and are released once.
                unsafe {
                    UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.base.as_ptr().cast() });
                    CloseHandle(handle);
                }
            }
        }
    }
}

/// Milliseconds on a clock all processes on this machine share. Safe on the audio thread (on
/// Windows it reads a page the kernel keeps mapped into every process; no system call).
#[cfg(windows)]
pub(crate) fn now_ms() -> u64 {
    // SAFETY: no arguments, cannot fail.
    unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() }.max(1)
}
#[cfg(not(windows))]
pub(crate) fn now_ms() -> u64 {
    use std::sync::OnceLock;
    use std::time::Instant;
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
}

pub(crate) fn own_pid() -> u32 {
    std::process::id()
}

/// Creation time of this process (0 when unknown).
pub(crate) fn own_start() -> u64 {
    use std::sync::OnceLock;
    static START: OnceLock<u64> = OnceLock::new();
    *START.get_or_init(|| {
        #[cfg(windows)]
        {
            // SAFETY: the pseudo handle of the current process is always valid.
            unsafe { process_start(windows_sys::Win32::System::Threading::GetCurrentProcess()) }
        }
        #[cfg(not(windows))]
        {
            0
        }
    })
}

#[cfg(windows)]
unsafe fn process_start(handle: windows_sys::Win32::Foundation::HANDLE) -> u64 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::GetProcessTimes;
    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    if GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) == 0 {
        return 0;
    }
    ((created.dwHighDateTime as u64) << 32) | created.dwLowDateTime as u64
}

/// Is the process that claimed a slot still running? `start` is its creation time as it stored
/// it (0 = unknown). Makes system calls: never on the audio thread.
#[cfg(windows)]
pub(crate) fn owner_alive(pid: u32, start: u64) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ACCESS_DENIED};
    use windows_sys::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    const STILL_ACTIVE: u32 = 259;
    if pid == own_pid() {
        return true;
    }
    // SAFETY: plain Win32 calls; the handle is closed on every path.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            // a process we may not look at (another user, elevated) is running; anything else is gone
            return GetLastError() == ERROR_ACCESS_DENIED;
        }
        let mut code = 0u32;
        let running = GetExitCodeProcess(handle, &mut code) != 0 && code == STILL_ACTIVE;
        let same = start == 0 || {
            let now = process_start(handle);
            now == 0 || now == start
        };
        CloseHandle(handle);
        running && same
    }
}
#[cfg(not(windows))]
pub(crate) fn owner_alive(pid: u32, _start: u64) -> bool {
    pid == own_pid()
}
