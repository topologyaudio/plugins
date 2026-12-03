//! The one place that asks for administrator rights. The window itself always runs unelevated
//! (the exe manifest says asInvoker); when a plan needs a folder this process cannot write to,
//! the same exe is started again with the "runas" verb and `--apply <plan.json> --result
//! <result.json>`, which shows the Windows consent prompt. That copy has no window: it applies the
//! plan, writes the report and exits, and this side waits for it and reads the report.
use crate::ops::{Plan, Report};

#[cfg(windows)]
pub fn run_elevated(plan: &Plan) -> Result<Report, String> {
    use std::{os::windows::ffi::OsStrExt, time::SystemTime};
    use windows_sys::Win32::{
        Foundation::{CloseHandle, GetLastError, ERROR_CANCELLED},
        System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE},
        UI::{
            Shell::{ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW},
            WindowsAndMessaging::SW_HIDE,
        },
    };

    let exe = std::env::current_exe().map_err(|e| format!("Cannot find the launcher's own path ({e})."))?;
    let nonce = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
    let work = std::env::temp_dir().join(format!("ironjaw-launcher-{}-{nonce:08x}", std::process::id()));
    std::fs::create_dir(&work).map_err(|e| format!("Cannot create {} ({e}).", work.display()))?;
    let plan_file = work.join("plan.json");
    let result_file = work.join("result.json");

    let outcome = (|| -> Result<Report, String> {
        let json = serde_json::to_vec_pretty(plan).map_err(|e| e.to_string())?;
        std::fs::write(&plan_file, json).map_err(|e| format!("Cannot write {} ({e}).", plan_file.display()))?;

        let wide = |s: &std::ffi::OsStr| s.encode_wide().chain(Some(0)).collect::<Vec<u16>>();
        let verb = wide("runas".as_ref());
        let file = wide(exe.as_os_str());
        let params = wide(format!("--apply \"{}\" --result \"{}\"", plan_file.display(), result_file.display()).as_ref());

        // SAFETY: the struct is zero-initialised as the API expects, every pointer in it outlives
        // the call, and the process handle it returns is closed below.
        let (code, launched) = unsafe {
            let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
            info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC;
            info.lpVerb = verb.as_ptr();
            info.lpFile = file.as_ptr();
            info.lpParameters = params.as_ptr();
            info.nShow = SW_HIDE;
            if ShellExecuteExW(&mut info) == 0 {
                (GetLastError(), false)
            } else if info.hProcess.is_null() {
                (0, false)
            } else {
                WaitForSingleObject(info.hProcess, INFINITE);
                let mut exit = 0u32;
                GetExitCodeProcess(info.hProcess, &mut exit);
                CloseHandle(info.hProcess);
                (exit, true)
            }
        };
        if !launched {
            return Err(if code == ERROR_CANCELLED {
                "Administrator permission was not given. Nothing was changed.".to_string()
            } else {
                format!("Windows could not start the install step (error {code}). Nothing was changed.")
            });
        }
        let bytes = std::fs::read(&result_file)
            .map_err(|_| format!("The install step ended without a result (exit code {code})."))?;
        serde_json::from_slice(&bytes).map_err(|e| format!("The install step wrote an unreadable result ({e})."))
    })();

    let _ = std::fs::remove_file(&plan_file);
    let _ = std::fs::remove_file(&result_file);
    let _ = std::fs::remove_dir(&work);
    outcome
}

#[cfg(not(windows))]
pub fn run_elevated(_plan: &Plan) -> Result<Report, String> {
    Err("No permission to write to the plugin folders.".to_string())
}
