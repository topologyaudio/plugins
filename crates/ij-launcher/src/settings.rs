//! The one per-user setting: whether to check for updates when the launcher opens (off unless the
//! user switches it on). Kept in `%APPDATA%\IronJaw\launcher.json`; `IJ_LAUNCHER_SETTINGS` points
//! it elsewhere for tests and screenshots. The file is only written when the user changes the box.
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub check_on_open: bool,
}

pub fn path() -> PathBuf {
    let env_path = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    env_path("IJ_LAUNCHER_SETTINGS").unwrap_or_else(|| {
        env_path("APPDATA").unwrap_or_else(std::env::temp_dir).join("IronJaw").join("launcher.json")
    })
}

impl Settings {
    /// Missing or unreadable means the defaults: nothing connects on its own.
    pub fn load(path: &std::path::Path) -> Settings {
        std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self, path: &std::path::Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?)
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

        Settings { check_on_open: true }.save(&file).unwrap();
        assert!(Settings::load(&file).check_on_open);
        Settings { check_on_open: false }.save(&file).unwrap();
        assert!(!Settings::load(&file).check_on_open);
    }
}
