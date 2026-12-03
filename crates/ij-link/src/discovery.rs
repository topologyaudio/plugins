//! How plugins find a hub: each running hub writes `hub-<pid>.json` into one folder and removes it
//! when it stops. The folder is `%APPDATA%\IronJaw\link`, or `IJ_LINK_DIR` when that is set (tests,
//! troubleshooting). `IJ_LINK=0` switches the plugin side off completely.
//!
//! A client only ever reads these files; it never deletes, writes or follows anything in them
//! except a pipe name, and it accepts only local pipe names of the expected form.
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const DIR_ENV: &str = "IJ_LINK_DIR";
pub const SWITCH_ENV: &str = "IJ_LINK";
/// A hub file larger than this is ignored.
pub const MAX_FILE: u64 = 4096;
/// At most this many hub files are looked at per scan.
pub const MAX_FILES: usize = 64;

/// The discovery folder: `IJ_LINK_DIR`, else `%APPDATA%\IronJaw\link`.
pub fn link_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os(DIR_ENV).filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(d));
    }
    let appdata = std::env::var_os("APPDATA").filter(|v| !v.is_empty())?;
    Some(PathBuf::from(appdata).join("IronJaw").join("link"))
}

/// False when `IJ_LINK=0`.
pub fn enabled() -> bool {
    std::env::var(SWITCH_ENV).map(|v| v.trim() != "0").unwrap_or(true)
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct HubFile {
    pub v: u32,
    pub pid: u32,
    /// the pipe to connect to
    pub pipe: String,
    /// "IronJaw Cohort", "ij-link-monitor"
    pub app: String,
    pub version: String,
    /// seconds since the Unix epoch
    pub started: f64,
}

/// The file name for a hub: `hub-<pid>.json`, or `hub-<pid>-<tag>.json` when one process runs
/// several hubs (tests).
pub fn file_name(pid: u32, tag: Option<&str>) -> String {
    match tag {
        Some(t) => format!("hub-{pid}-{t}.json"),
        None => format!("hub-{pid}.json"),
    }
}

/// Write the hub file (to a temporary name, then renamed, so readers never see half a file).
pub fn write_hub_file(dir: &Path, name: &str, f: &HubFile) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(name);
    let tmp = dir.join(format!("{name}.tmp"));
    std::fs::write(&tmp, serde_json::to_vec_pretty(f)?)?;
    std::fs::rename(&tmp, &path)?;
    Ok(path)
}

/// Every live hub in `dir`: files that parse, have this protocol version and a local pipe name,
/// and whose process is still running.
pub fn scan(dir: &Path) -> Vec<HubFile> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let transport = crate::transport::platform();
    let mut out = Vec::new();
    for entry in rd.flatten().take(MAX_FILES * 4) {
        if out.len() >= MAX_FILES {
            break;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !(name.starts_with("hub-") && name.ends_with(".json")) {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() || meta.len() > MAX_FILE {
            continue;
        }
        let Ok(bytes) = std::fs::read(entry.path()) else { continue };
        let Ok(f) = serde_json::from_slice::<HubFile>(&bytes) else { continue };
        if f.v != crate::proto::VERSION || !transport.valid_address(&f.pipe) || !process_alive(f.pid) {
            continue;
        }
        out.push(f);
    }
    out
}

/// Remove hub files whose process is gone (a hub that crashed). Only hubs call this.
pub fn remove_stale(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for entry in rd.flatten().take(MAX_FILES * 4) {
        let name = entry.file_name().to_string_lossy().to_string();
        if !(name.starts_with("hub-") && (name.ends_with(".json") || name.ends_with(".json.tmp"))) {
            continue;
        }
        let pid = name.trim_start_matches("hub-").split(['-', '.']).next().and_then(|p| p.parse::<u32>().ok());
        if let Some(pid) = pid {
            if !process_alive(pid) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

/// Pick the one hub a client in process `me` should use, given its ancestor processes (parent
/// first): a hub in the same process; else a hub in the nearest ancestor (a sandboxed or bridged
/// plugin host is a child of its DAW); else the only hub, when exactly one exists; otherwise none
/// (with several unrelated DAWs running, guessing could connect a plugin to the wrong session).
pub fn choose(hubs: &[HubFile], me: u32, ancestors: &[u32]) -> Option<HubFile> {
    let newest = |pid: u32| hubs.iter().filter(|h| h.pid == pid).max_by(|a, b| a.started.total_cmp(&b.started)).cloned();
    if let Some(h) = newest(me) {
        return Some(h);
    }
    for &a in ancestors {
        if let Some(h) = newest(a) {
            return Some(h);
        }
    }
    if hubs.len() == 1 {
        return Some(hubs[0].clone());
    }
    None
}

/// The chain of parent processes of `pid`, nearest first (at most 32).
pub fn ancestors(pid: u32) -> Vec<u32> {
    let map = parent_map();
    let mut out = Vec::new();
    let mut cur = pid;
    while out.len() < 32 {
        match map.iter().find(|(p, _)| *p == cur) {
            Some(&(_, parent)) if parent != 0 && parent != cur && !out.contains(&parent) => {
                out.push(parent);
                cur = parent;
            }
            _ => break,
        }
    }
    out
}

#[cfg(windows)]
pub fn process_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    if pid == std::process::id() {
        return true;
    }
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            // a process of another user can refuse the query: count it as alive (its pipe will not
            // accept us anyway); a pid that does not exist gives ERROR_INVALID_PARAMETER
            return windows_sys::Win32::Foundation::GetLastError() == windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED;
        }
        let mut code = 0u32;
        let ok = GetExitCodeProcess(h, &mut code);
        CloseHandle(h);
        ok != 0 && code == STILL_ACTIVE as u32
    }
}

#[cfg(not(windows))]
pub fn process_alive(pid: u32) -> bool {
    pid == std::process::id() || Path::new(&format!("/proc/{pid}")).exists()
}

/// Parent process id (one snapshot of the process list; only called while looking for a hub).
#[cfg(windows)]
pub fn parent_pid(pid: u32) -> Option<u32> {
    parent_map().into_iter().find(|(p, _)| *p == pid).map(|(_, parent)| parent)
}

/// (pid, parent pid) for every process.
#[cfg(windows)]
pub fn parent_map() -> Vec<(u32, u32)> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
    };
    let mut out = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return out;
        }
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        if Process32FirstW(snap, &mut e) != 0 {
            loop {
                out.push((e.th32ProcessID, e.th32ParentProcessID));
                if Process32NextW(snap, &mut e) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
    }
    out
}

#[cfg(not(windows))]
pub fn parent_pid(_pid: u32) -> Option<u32> {
    None
}

#[cfg(not(windows))]
pub fn parent_map() -> Vec<(u32, u32)> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ij-link-disc-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn hub(pid: u32, started: f64) -> HubFile {
        HubFile { v: 1, pid, pipe: crate::transport::platform().new_address(pid), app: "t".into(), version: "1".into(), started }
    }

    #[test]
    fn scan_keeps_only_live_well_formed_local_hubs() {
        let d = tmp("scan");
        let me = std::process::id();
        write_hub_file(&d, &file_name(me, None), &hub(me, 1.0)).unwrap();
        // dead process (pid 0 is never a user process we can open; 4 is System which is alive but
        // the pid below is chosen to be absent)
        write_hub_file(&d, &file_name(0x7fff_fff0, None), &hub(0x7fff_fff0, 2.0)).unwrap();
        // a remote pipe name and a path are refused even for a live pid
        let mut bad = hub(me, 3.0);
        bad.pipe = r"\\fileserver\pipe\ironjaw-link-1".into();
        write_hub_file(&d, &file_name(me, Some("remote")), &bad).unwrap();
        bad.pipe = r"C:\Windows\System32\cmd.exe".into();
        write_hub_file(&d, &file_name(me, Some("path")), &bad).unwrap();
        let mut old = hub(me, 4.0);
        old.v = 99;
        write_hub_file(&d, &file_name(me, Some("v99")), &old).unwrap();
        std::fs::write(d.join("hub-1-junk.json"), b"{not json").unwrap();
        std::fs::write(d.join("hub-2-big.json"), vec![b' '; 5000]).unwrap();
        std::fs::write(d.join("notes.txt"), b"x").unwrap();
        let found = scan(&d);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].pid, me);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_hub_is_chosen_own_process_then_ancestor_then_only_one() {
        let me = 100;
        let anc = [50, 4];
        let pick = |hs: &[HubFile]| choose(hs, me, &anc).map(|h| h.pid);
        assert_eq!(pick(&[hub(9, 5.0), hub(100, 0.5), hub(50, 9.0)]), Some(100));
        assert_eq!(pick(&[hub(9, 5.0), hub(4, 1.0), hub(50, 0.1)]), Some(50), "nearest ancestor");
        assert_eq!(pick(&[hub(9, 5.0)]), Some(9), "the only hub");
        assert_eq!(pick(&[hub(9, 5.0), hub(8, 6.0)]), None, "two unrelated hubs: stay unconnected");
        assert_eq!(pick(&[]), None);
        let mine = ancestors(std::process::id());
        assert!(!mine.is_empty(), "a test process has a parent");
    }

    #[test]
    fn stale_files_are_removed_by_hubs() {
        let d = tmp("stale");
        let me = std::process::id();
        write_hub_file(&d, &file_name(me, None), &hub(me, 1.0)).unwrap();
        write_hub_file(&d, &file_name(0x7fff_fff0, None), &hub(0x7fff_fff0, 2.0)).unwrap();
        remove_stale(&d);
        assert!(d.join(file_name(me, None)).exists());
        assert!(!d.join(file_name(0x7fff_fff0, None)).exists());
        let _ = std::fs::remove_dir_all(&d);
    }
}
