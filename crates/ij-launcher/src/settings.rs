//! The launcher's own small per-user file, `%APPDATA%\IronJaw\launcher.json`
//! (`IJ_LAUNCHER_SETTINGS` points it elsewhere for tests and screenshots):
//! - whether to check for updates when the launcher opens (off unless the user switches it on);
//! - where the launcher's exe is, recorded each time the window opens, so the lock screen of a
//!   premium plugin can start it ("Open IronJaw Launcher", see ij-ui's lock module).
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub check_on_open: bool,
    /// full path of the launcher that ran last
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exe: Option<String>,
}

pub fn path() -> PathBuf {
    let env_path = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    env_path("IJ_LAUNCHER_SETTINGS").unwrap_or_else(|| {
        env_path("APPDATA").unwrap_or_else(std::env::temp_dir).join("IronJaw").join("launcher.json")
    })
}

impl Settings {
    /// Missing or unreadable means the defaults: nothing connects on its own.
    pub fn load(path: &Path) -> Settings {
        std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?)
    }

    /// Note where this launcher is, writing the file only when that changed. Called when the
    /// window opens (not by the headless commands). Failing to write is not a problem worth
    /// stopping for: the lock screen then shows the download address instead.
    pub fn record_exe(&mut self, path: &Path, exe: &Path) {
        let exe = exe.to_string_lossy().into_owned();
        if self.exe.as_deref() != Some(exe.as_str()) {
            self.exe = Some(exe);
            let _ = self.save(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checking_on_open_is_off_until_switched_on() {
        let tmp = crate::ops::tests::Tmp::new();
        let file = tmp.0.join("settings").join("launcher.json");
        assert!(!Settings::load(&file).check_on_open);
        assert!(!Settings::default().check_on_open);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"not json").unwrap();
        assert!(!Settings::load(&file).check_on_open);
        std::fs::write(&file, b"{}").unwrap();
        assert!(!Settings::load(&file).check_on_open);

        Settings { check_on_open: true, exe: None }.save(&file).unwrap();
        assert!(Settings::load(&file).check_on_open);
        Settings { check_on_open: false, exe: None }.save(&file).unwrap();
        assert!(!Settings::load(&file).check_on_open);
    }

    #[test]
    fn the_launcher_records_where_it_is_for_the_lock_screen() {
        let tmp = crate::ops::tests::Tmp::new();
        let file = tmp.0.join("user").join("launcher.json");
        let exe = tmp.0.join("IronJaw Launcher.exe");
        std::fs::write(&exe, b"x").unwrap();

        let mut settings = Settings { check_on_open: true, exe: None };
        settings.record_exe(&file, &exe);
        // the file a 0.2.1 launcher wrote keeps its setting, and gains the path
        let saved = Settings::load(&file);
        assert!(saved.check_on_open);
        assert_eq!(saved.exe.as_deref(), Some(exe.to_string_lossy().as_ref()));
        // ij-license (what the plugin's lock screen uses) reads the same file
        assert_eq!(ij_license::launcher_exe_from(&file), Some(exe.clone()));

        // unchanged: not written again
        std::fs::remove_file(&file).unwrap();
        settings.record_exe(&file, &exe);
        assert!(!file.exists());
        // moved: written again
        let moved = tmp.0.join("elsewhere.exe");
        std::fs::write(&moved, b"x").unwrap();
        settings.record_exe(&file, &moved);
        assert_eq!(ij_license::launcher_exe_from(&file), Some(moved));
        // a file from before this field existed still loads
        std::fs::write(&file, br#"{ "check_on_open": true }"#).unwrap();
        assert_eq!(Settings::load(&file), Settings { check_on_open: true, exe: None });
    }
}
