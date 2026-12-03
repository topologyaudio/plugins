//! The one place that asks for administrator rights. The window itself always runs unelevated
//! (the exe manifest says asInvoker); when a plan needs a folder this process cannot write to,
//! the same exe is started again with the "runas" verb and `--apply <plan.json> --result
//! <result.json>`, which shows the Windows consent prompt. That copy has no window: it applies the
//! plan, writes the report and exits, and this side waits for it and reads the report.
//!
//! plan.json sits in the user's temp folder while the prompt is up, so any program running as
//! the same user could rewrite it. The elevated copy therefore takes very little from it
//! (`vet_plan`): which plugins, which formats, which operation. The folders must be the built-in
//! ones (worked out by Windows itself, not from the environment or the command line), and the
//! report goes only into a new file with the launcher's own kind of name (`result_path_allowed`).
use crate::ops::{same_path, Dirs, Plan, Report};
use std::path::{Path, PathBuf};

pub const CUSTOM_FOLDERS: &str =
    "Custom folders are not supported for an administrator install. Run the launcher as administrator yourself to use them.";

/// What an `--apply` run may do with the plan it was handed. Not elevated: anything, as before
/// (that is how the tests and a hand-made plan use it; it has no more rights than whoever wrote
/// the plan). Elevated: only the built-in folders, and the download cache only if it is the
/// built-in one (otherwise the step simply downloads for itself).
pub fn vet_plan(elevated: bool, mut plan: Plan, defaults: &Dirs) -> Result<Plan, String> {
    if !elevated {
        return Ok(plan);
    }
    let folders_are_builtin = same_path(&plan.vst3_dir, &defaults.vst3)
        && same_path(&plan.clap_dir, &defaults.clap)
        && same_path(&plan.state_file, &defaults.state);
    if !folders_are_builtin {
        return Err(CUSTOM_FOLDERS.to_string());
    }
    // use the built-in spelling from here on, not the plan's
    plan.vst3_dir = defaults.vst3.clone();
    plan.clap_dir = defaults.clap.clone();
    plan.state_file = defaults.state.clone();
    plan.cache_dir = plan.cache_dir.filter(|cache| same_path(cache, &defaults.cache)).map(|_| defaults.cache.clone());
    Ok(plan)
}

const RESULT_PREFIX: &str = "ironjaw-launcher-result-";

/// "ironjaw-launcher-result-<hex>.json": the only kind of name an elevated run writes its report to.
pub fn result_name_ok(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else { return false };
    let Some(hex) = name.strip_prefix(RESULT_PREFIX).and_then(|rest| rest.strip_suffix(".json")) else { return false };
    (8..=64).contains(&hex.len()) && hex.bytes().all(|c| c.is_ascii_hexdigit())
}

/// Where an `--apply` run may write its report. (It is always written with create-new, so an
/// existing file is never replaced; when elevated the name has to be the launcher's own as well.)
pub fn result_path_allowed(elevated: bool, path: &Path) -> bool {
    !elevated || result_name_ok(path)
}

/// A fresh name for one run's report, from the standard library's per-process random keys.
fn fresh_result_name() -> String {
    use std::hash::{BuildHasher, Hasher};
    let random = || std::collections::hash_map::RandomState::new().build_hasher().finish();
    format!("{RESULT_PREFIX}{:016x}{:016x}.json", random(), random())
}

/// The built-in folders, asked from Windows directly (known folders). Nothing in the environment
/// (`IJ_LAUNCHER_*`, `CommonProgramFiles`, `ProgramData`) and nothing on the command line changes
/// these: they are what an elevated install is allowed to use.
pub fn system_dirs() -> Dirs {
    #[cfg(windows)]
    let (common, program_data, local) = {
        use windows_sys::Win32::UI::Shell::{
            FOLDERID_LocalAppData, FOLDERID_ProgramData, FOLDERID_ProgramFilesCommon, FOLDERID_ProgramFilesCommonX64,
        };
        (
            known_folder(&FOLDERID_ProgramFilesCommonX64).or_else(|| known_folder(&FOLDERID_ProgramFilesCommon)),
            known_folder(&FOLDERID_ProgramData),
            known_folder(&FOLDERID_LocalAppData),
        )
    };
    #[cfg(not(windows))]
    let (common, program_data, local): (Option<PathBuf>, Option<PathBuf>, Option<PathBuf>) = (None, None, None);

    let common = common.unwrap_or_else(|| PathBuf::from(r"C:\Program Files\Common Files"));
    let program_data = program_data.unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    Dirs {
        vst3: common.join("VST3"),
        clap: common.join("CLAP"),
        state: program_data.join("IronJaw").join("installed.json"),
        // no known folder: no cache (the install step then downloads for itself)
        cache: local.map(|l| l.join("IronJaw").join("cache")).unwrap_or_default(),
    }
}

#[cfg(windows)]
fn known_folder(id: &windows_sys::core::GUID) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::{System::Com::CoTaskMemFree, UI::Shell::SHGetKnownFolderPath};
    let mut raw: *mut u16 = std::ptr::null_mut();
    // SAFETY: `raw` is a valid out pointer; on success it holds a NUL-terminated string that is
    // read up to its terminator and then released with CoTaskMemFree, as the API requires (a
    // null pointer is fine to free).
    unsafe {
        let ok = SHGetKnownFolderPath(id, 0, std::ptr::null_mut(), &mut raw) >= 0 && !raw.is_null();
        let path = ok.then(|| {
            let len = (0..).take_while(|&i| *raw.add(i) != 0).count();
            PathBuf::from(std::ffi::OsString::from_wide(std::slice::from_raw_parts(raw, len)))
        });
        CoTaskMemFree(raw as *const core::ffi::c_void);
        path.filter(|p| p.is_absolute())
    }
}

/// This process runs with an elevated (administrator) token.
#[cfg(windows)]
pub fn is_elevated() -> bool {
    use windows_sys::Win32::{
        Foundation::CloseHandle,
        Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY},
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };
    // SAFETY: plain Win32 calls with valid out pointers; the token handle is closed again.
    unsafe {
        let mut token = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            // cannot tell: assume the stricter case
            return true;
        }
        let mut info = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut len = 0u32;
        let size = std::mem::size_of::<TOKEN_ELEVATION>() as u32;
        let ok = GetTokenInformation(token, TokenElevation, &mut info as *mut _ as *mut core::ffi::c_void, size, &mut len);
        CloseHandle(token);
        ok == 0 || info.TokenIsElevated != 0
    }
}

#[cfg(not(windows))]
pub fn is_elevated() -> bool {
    false
}

#[cfg(windows)]
pub fn run_elevated(plan: &Plan) -> Result<Report, String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::{
        Foundation::{CloseHandle, GetLastError, ERROR_CANCELLED},
        System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE},
        UI::{
            Shell::{ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW},
            WindowsAndMessaging::SW_HIDE,
        },
    };

    let exe = std::env::current_exe().map_err(|e| format!("Cannot find the launcher's own path ({e})."))?;
    // A fresh folder and a fresh, random report name for every run. This side only picks the
    // name: the elevated copy creates the file itself and refuses to write over an existing one.
    let result_name = fresh_result_name();
    let work = std::env::temp_dir().join(result_name.replace("result", "run").replace(".json", ""));
    std::fs::create_dir(&work).map_err(|e| format!("Cannot create {} ({e}).", work.display()))?;
    let plan_file = work.join("plan.json");
    let result_file = work.join(&result_name);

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ops::{Op, Overrides},
        payload::Format,
    };

    fn defaults() -> Dirs {
        Dirs {
            vst3: PathBuf::from(r"C:\Program Files\Common Files\VST3"),
            clap: PathBuf::from(r"C:\Program Files\Common Files\CLAP"),
            state: PathBuf::from(r"C:\ProgramData\IronJaw\installed.json"),
            cache: PathBuf::from(r"C:\Users\someone\AppData\Local\IronJaw\cache"),
        }
    }

    fn plan_in(dirs: &Dirs) -> Plan {
        Plan::new(Op::Install, vec!["g-bus".into()], Format::ALL.to_vec(), dirs)
    }

    #[test]
    fn an_elevated_step_only_works_in_the_built_in_folders() {
        let builtin = defaults();
        // the plan the window writes for a normal install: accepted either way
        for elevated in [false, true] {
            let plan = vet_plan(elevated, plan_in(&builtin), &builtin).unwrap();
            assert_eq!((plan.vst3_dir, plan.clap_dir, plan.state_file), (builtin.vst3.clone(), builtin.clap.clone(), builtin.state.clone()));
            assert_eq!(plan.cache_dir, Some(builtin.cache.clone()));
        }
        // the same folders spelled differently are the same folders
        let mut spelled = plan_in(&builtin);
        spelled.vst3_dir = PathBuf::from("c:/program files/common files/vst3/");
        spelled.clap_dir = PathBuf::from(r"C:\PROGRAM FILES\Common Files\CLAP");
        spelled.state_file = PathBuf::from("C:/ProgramData/IronJaw/installed.json");
        let plan = vet_plan(true, spelled, &builtin).unwrap();
        assert_eq!(plan.vst3_dir, builtin.vst3, "the built-in spelling is what gets used");

        // any other folder, in any of the three places: refused when elevated, fine when not
        let edits: [fn(&mut Plan); 7] = [
            |p| p.vst3_dir = PathBuf::from(r"C:\Windows\System32"),
            |p| p.clap_dir = PathBuf::from(r"C:\Users\someone\Desktop\CLAP"),
            |p| p.state_file = PathBuf::from(r"C:\Windows\System32\drivers\etc\hosts"),
            |p| p.state_file = PathBuf::from(r"C:\ProgramData\IronJaw\other.json"),
            |p| p.vst3_dir = PathBuf::from(r"C:\Program Files\Common Files\VST3\sub"),
            |p| p.vst3_dir = PathBuf::from(r"C:\Program Files\Common Files\VST3\..\..\..\Windows"),
            |p| p.clap_dir = PathBuf::from(r"\\server\share\CLAP"),
        ];
        for edit in edits {
            let mut plan = plan_in(&builtin);
            edit(&mut plan);
            assert_eq!(vet_plan(true, plan.clone(), &builtin).unwrap_err(), CUSTOM_FOLDERS);
            let untouched = vet_plan(false, plan.clone(), &builtin).unwrap();
            assert_eq!((untouched.vst3_dir, untouched.clap_dir, untouched.state_file), (plan.vst3_dir, plan.clap_dir, plan.state_file));
        }

        // a cache folder that is not the built-in one is not an error: it is just not used
        let mut plan = plan_in(&builtin);
        plan.cache_dir = Some(PathBuf::from(r"\\server\share\cache"));
        assert_eq!(vet_plan(true, plan.clone(), &builtin).unwrap().cache_dir, None);
        assert_eq!(vet_plan(false, plan, &builtin).unwrap().cache_dir, Some(PathBuf::from(r"\\server\share\cache")));
    }

    #[test]
    fn an_elevated_step_writes_its_report_only_to_its_own_kind_of_name() {
        for good in [
            r"C:\Users\x\AppData\Local\Temp\ironjaw-launcher-run-0123\ironjaw-launcher-result-0123456789abcdef0123456789abcdef.json",
            "ironjaw-launcher-result-DEADBEEF.json",
        ] {
            assert!(result_name_ok(Path::new(good)), "{good}");
        }
        for bad in [
            r"C:\Windows\System32\drivers\etc\hosts",
            r"C:\ProgramData\IronJaw\installed.json",
            "result.json",
            "ironjaw-launcher-result-.json",
            "ironjaw-launcher-result-123.json",
            "ironjaw-launcher-result-xyz12345.json",
            "ironjaw-launcher-result-0123456789abcdef.json.exe",
            "ironjaw-launcher-result-0123456789abcdef.JSON.bat",
            "ironjaw-launcher-result-0123456789abcdef",
            "x-ironjaw-launcher-result-0123456789abcdef.json",
            r"ironjaw-launcher-result-0123456789abcdef.json\..\evil.json",
            "",
        ] {
            assert!(!result_name_ok(Path::new(bad)), "{bad}");
            assert!(!result_path_allowed(true, Path::new(bad)), "{bad}");
            assert!(result_path_allowed(false, Path::new(bad)), "not elevated: as before");
        }
        // every run picks a new, valid name
        let (a, b) = (fresh_result_name(), fresh_result_name());
        assert!(result_name_ok(Path::new(&a)) && result_name_ok(Path::new(&b)));
        assert_ne!(a, b);
    }

    #[test]
    fn the_built_in_folders_ignore_overrides() {
        // the tests never run elevated (an elevated test run would be a mistake worth noticing)
        #[cfg(windows)]
        assert!(!is_elevated(), "run the tests without administrator rights");

        let sys = system_dirs();
        assert!(sys.vst3.is_absolute() && sys.vst3.ends_with(r"Common Files\VST3"), "{}", sys.vst3.display());
        assert!(sys.clap.ends_with(r"Common Files\CLAP"));
        assert!(sys.state.ends_with(r"IronJaw\installed.json"));

        // what the window and the plain commands use can be pointed elsewhere ...
        let over = Overrides {
            vst3: Some("V".into()),
            clap: Some("C".into()),
            state: Some("S.json".into()),
            cache: Some("K".into()),
            ..Default::default()
        };
        let custom = Dirs::resolve(&over);
        assert_eq!(custom.vst3, PathBuf::from("V"));
        // (no other test reads this variable)
        std::env::set_var("IJ_LAUNCHER_CLAP_DIR", r"C:\somewhere\else");
        assert_eq!(Dirs::resolve(&Overrides::default()).clap, PathBuf::from(r"C:\somewhere\else"));
        assert_eq!(system_dirs().clap, sys.clap, "the environment moved the built-in folder");
        std::env::remove_var("IJ_LAUNCHER_CLAP_DIR");
        // ... so a plan made from that is refused by an elevated step, whatever its own
        // environment or command line says: system_dirs() takes neither
        let plan = Plan::new(Op::Install, vec!["g-bus".into()], Format::ALL.to_vec(), &custom);
        assert_eq!(vet_plan(true, plan, &system_dirs()).unwrap_err(), CUSTOM_FOLDERS);
        assert!(vet_plan(true, Plan::new(Op::Remove, vec![], vec![], &sys), &system_dirs()).is_ok());
        // and the plan the window makes with nothing overridden names the built-in folders: an
        // administrator install of a normal setup must never be refused
        let window = Dirs::resolve(&Overrides::default());
        for (from_env, built_in) in [(&window.vst3, &sys.vst3), (&window.clap, &sys.clap), (&window.state, &sys.state)] {
            assert!(same_path(from_env, built_in), "{} is not {}", from_env.display(), built_in.display());
        }
        let plan = Plan::new(Op::Install, vec!["g-bus".into()], Format::ALL.to_vec(), &window);
        assert!(vet_plan(true, plan, &system_dirs()).is_ok());
    }
}
