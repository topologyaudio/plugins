//! Install, update, remove and status. No UI and no elevation in here: everything works on the
//! folders it is given, so the tests and the headless CLI can run it against temp folders.
//!
//! Safety rules (see the tests at the bottom):
//! - only "Topology <name>.vst3" / ".clap" bundles are ever created, replaced or deleted (plus this
//!   launcher's own "<bundle>.ijtmp" / ".ijold"): the names come from the payload inside the exe
//!   or from the validated release list, never from a path on disk;
//! - the one exception is the old name of a renamed product ("IronJaw G-Bus" for "Topology
//!   G-Bus", see `payload::other_name`): that exact bundle counts as the product's older copy, is
//!   removed once the new-named one is in place, and is removed by Remove. No other "IronJaw ..."
//!   bundle is ever touched;
//! - a path recorded in installed.json is deleted only if its file name is that plugin's bundle
//!   name, so a damaged or edited marker cannot point the launcher at anything else;
//! - a bundle that is open in a host is detected before anything is changed;
//! - a plugin is installed from the copy inside the exe unless the plan asks for the release
//!   (`SourceMode`); a release copy is always fetched, verified and unpacked by the process that
//!   installs it (`release::Net`), so the elevated step trusts nothing but "which plugins, which
//!   formats, which folders";
//! - an installed version is never replaced by an older one.
use crate::{
    payload::{other_name, same_name, Bundle, Format, Payload, Plugin, NAME_PREFIX},
    release::{self, Net, ReleaseList, ReleasePlugin},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

// ---------- folders ----------

#[derive(Clone, Debug)]
pub struct Dirs {
    pub vst3: PathBuf,
    pub clap: PathBuf,
    /// installed.json
    pub state: PathBuf,
    /// downloaded release zips (per user)
    pub cache: PathBuf,
}

/// Folder overrides from the command line (`--vst3-dir` ...); each wins over the environment.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Overrides {
    pub vst3: Option<PathBuf>,
    pub clap: Option<PathBuf>,
    pub state: Option<PathBuf>,
    pub cache: Option<PathBuf>,
    /// the per-user licence and session files (account.rs); never part of a plan
    pub license: Option<PathBuf>,
    pub session: Option<PathBuf>,
}

impl Dirs {
    /// The real system folders, unless `IJ_LAUNCHER_VST3_DIR` / `IJ_LAUNCHER_CLAP_DIR` /
    /// `IJ_LAUNCHER_STATE` / `IJ_LAUNCHER_CACHE` or the command line point somewhere else
    /// (tests, screenshots).
    pub fn resolve(over: &Overrides) -> Dirs {
        let env_path = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
        // CommonProgramW6432 is the 64-bit folder even when asked from a 32-bit process
        let common = env_path("CommonProgramW6432")
            .or_else(|| env_path("CommonProgramFiles"))
            .unwrap_or_else(|| PathBuf::from(r"C:\Program Files\Common Files"));
        let program_data = env_path("ProgramData").unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
        let local = env_path("LOCALAPPDATA").unwrap_or_else(std::env::temp_dir);
        Dirs {
            vst3: over.vst3.clone().or_else(|| env_path("IJ_LAUNCHER_VST3_DIR")).unwrap_or_else(|| common.join("VST3")),
            clap: over.clap.clone().or_else(|| env_path("IJ_LAUNCHER_CLAP_DIR")).unwrap_or_else(|| common.join("CLAP")),
            state: over
                .state
                .clone()
                .or_else(|| env_path("IJ_LAUNCHER_STATE"))
                .unwrap_or_else(|| program_data.join("IronJaw").join("installed.json")),
            cache: over
                .cache
                .clone()
                .or_else(|| env_path("IJ_LAUNCHER_CACHE"))
                .unwrap_or_else(|| local.join("IronJaw").join("cache")),
        }
    }

    pub fn dir(&self, format: Format) -> &Path {
        match format {
            Format::Vst3 => &self.vst3,
            Format::Clap => &self.clap,
        }
    }
}

// ---------- installed.json ----------

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct State {
    #[serde(default)]
    pub schema: u32,
    #[serde(default)]
    pub plugins: BTreeMap<String, Installed>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Installed {
    pub name: String,
    /// "Bus compressor". Recorded so a plugin that came from a release (and is not inside this
    /// launcher) can still be listed and removed without a connection. Absent in files written
    /// by launcher 0.2.0.
    #[serde(default, rename = "type")]
    pub kind: String,
    /// version written by the most recent install
    pub version: String,
    /// exactly what this launcher wrote
    pub items: Vec<Item>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Item {
    pub format: Format,
    pub path: String,
    pub version: String,
}

/// Said in the report whenever installed.json is there but cannot be read.
pub const RECORD_UNREADABLE: &str = "The install record could not be read, so installed versions are unknown.";

impl State {
    /// The record, and whether a file is there that could not be read or parsed. In that case
    /// the state starts empty: what is on disk is still found by name, with its version unknown.
    pub fn read(path: &Path) -> (State, bool) {
        match fs::read(path) {
            Ok(bytes) => match serde_json::from_slice(&bytes) {
                Ok(state) => (state, false),
                Err(_) => (State::default(), true),
            },
            Err(e) => (State::default(), e.kind() != io::ErrorKind::NotFound),
        }
    }

    pub fn load(path: &Path) -> State {
        State::read(path).0
    }

    /// Before an unreadable record is replaced, keep what was there as "installed.json.bad".
    /// Best effort: an existing copy is never overwritten and a failure here stops nothing.
    fn keep_unreadable_copy(path: &Path) {
        let mut name = path.file_name().unwrap_or_default().to_os_string();
        name.push(".bad");
        if let Ok(bytes) = fs::read(path) {
            if let Ok(mut copy) = fs::OpenOptions::new().write(true).create_new(true).open(path.with_file_name(name)) {
                let _ = io::Write::write_all(&mut copy, &bytes);
            }
        }
    }

    pub fn save(&mut self, path: &Path) -> io::Result<()> {
        self.schema = 1;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_vec_pretty(self).map_err(io::Error::other)?)?;
        fs::rename(&tmp, path).inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })
    }
}

// ---------- plan and report ----------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Op {
    Install,
    /// like Install, but only for the formats a plugin already has on disk and only when the
    /// source is newer than what is installed
    Update,
    Remove,
    List,
    Check,
}

/// Where an install takes a plugin from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceMode {
    /// the copy inside the exe; no network at all
    #[default]
    Embedded,
    /// the release copy when it is newer than the one inside the exe or the exe has none
    Auto,
    /// always the release copy
    Release,
}

impl SourceMode {
    pub fn parse(s: &str) -> Option<SourceMode> {
        match s.trim().to_ascii_lowercase().as_str() {
            "embedded" => Some(SourceMode::Embedded),
            "auto" => Some(SourceMode::Auto),
            "release" => Some(SourceMode::Release),
            _ => None,
        }
    }
}

/// One unit of work. This is also the file handed to the elevated copy (`--apply plan.json`):
/// which plugins, which formats, which operation, which folders, and nothing else. In particular
/// no download address, no checksum and no file content: the installing process gets those itself.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Plan {
    pub op: Op,
    pub slugs: Vec<String>,
    pub formats: Vec<Format>,
    pub vst3_dir: PathBuf,
    pub clap_dir: PathBuf,
    pub state_file: PathBuf,
    #[serde(default)]
    pub source: SourceMode,
    /// where verified downloads may already be waiting (read, checked again, never trusted)
    #[serde(default)]
    pub cache_dir: Option<PathBuf>,
}

impl Plan {
    pub fn new(op: Op, slugs: Vec<String>, formats: Vec<Format>, dirs: &Dirs) -> Plan {
        Plan {
            op,
            slugs,
            formats,
            vst3_dir: dirs.vst3.clone(),
            clap_dir: dirs.clap.clone(),
            state_file: dirs.state.clone(),
            source: SourceMode::Embedded,
            cache_dir: Some(dirs.cache.clone()),
        }
    }
    pub fn from_source(mut self, source: SourceMode) -> Plan {
        self.source = source;
        self
    }
    pub fn dirs(&self) -> Dirs {
        Dirs {
            vst3: self.vst3_dir.clone(),
            clap: self.clap_dir.clone(),
            state: self.state_file.clone(),
            cache: self.cache_dir.clone().unwrap_or_default(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Failure {
    pub slug: String,
    pub name: String,
    pub error: String,
    /// true when a host has the plugin open
    pub locked: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Report {
    pub ok: bool,
    pub op: Op,
    /// one line for the user
    pub message: String,
    /// installed or updated
    pub installed: Vec<String>,
    pub removed: Vec<String>,
    pub failed: Vec<Failure>,
    /// things left alone on purpose ("already up to date", "newer version installed")
    #[serde(default)]
    pub notes: Vec<String>,
    pub log: Vec<String>,
    /// version of the plugins inside this launcher
    pub version: String,
    #[serde(default)]
    pub launcher_version: String,
    pub vst3_dir: String,
    pub clap_dir: String,
    pub state_file: String,
    pub plugins: Vec<PluginStatus>,
    /// filled by `--check`
    #[serde(default)]
    pub check: Option<CheckInfo>,
    /// true only in a test build that can be pointed at a local server; never in a release
    #[serde(default)]
    pub devtools: bool,
}

impl Report {
    pub fn error(op: Op, message: impl Into<String>) -> Report {
        Report {
            ok: false,
            op,
            message: message.into(),
            installed: vec![],
            removed: vec![],
            failed: vec![],
            notes: vec![],
            log: vec![],
            version: String::new(),
            launcher_version: env!("CARGO_PKG_VERSION").into(),
            vst3_dir: String::new(),
            clap_dir: String::new(),
            state_file: String::new(),
            plugins: vec![],
            check: None,
            devtools: cfg!(feature = "devtools"),
        }
    }
}

// ---------- status ----------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    NotInstalled,
    Installed,
    UpdateAvailable,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PluginStatus {
    pub slug: String,
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    /// against the copy inside this launcher (a release check adds `Row::action`)
    pub status: Status,
    /// "Not installed" / "Installed 0.2.0" / "Update available"
    pub status_text: String,
    /// this launcher carries the plugin
    #[serde(default = "yes")]
    pub embedded: bool,
    /// version inside this launcher; empty when it carries none
    pub available_version: String,
    /// lowest version found on disk; none when nothing is installed, or when something is there
    /// whose version is not recorded or cannot be read (that is then offered an update)
    pub installed_version: Option<String>,
    pub formats: Vec<Format>,
    pub paths: Vec<String>,
}

fn yes() -> bool {
    true
}

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// The same place on disk: separators and letter case do not matter, nor does a trailing separator.
pub(crate) fn same_path(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| p.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_ascii_lowercase();
    norm(a) == norm(b)
}

/// The numbers of a version ("0.2.0" -> 0, 2, 0); none when it is not digits and dots.
fn version_numbers(v: &str) -> Option<Vec<u64>> {
    v.trim().trim_start_matches('v').split('.').map(|p| p.parse().ok()).collect()
}

/// How two versions compare, or none when either of them cannot be read. An unreadable version
/// is "unknown", never "older" or "newer": what follows from that is decided by the callers
/// (`is_newer`, `OnDisk`), not by accident here.
pub fn compare_versions(a: &str, b: &str) -> Option<std::cmp::Ordering> {
    let (mut x, mut y) = (version_numbers(a)?, version_numbers(b)?);
    let n = x.len().max(y.len());
    x.resize(n, 0);
    y.resize(n, 0);
    Some(x.cmp(&y))
}

/// `candidate` is known to be newer than `than`. An unknown candidate is never newer than
/// anything, and nothing is known to be newer than an unknown version.
pub fn is_newer(candidate: &str, than: &str) -> bool {
    compare_versions(candidate, than) == Some(std::cmp::Ordering::Greater)
}

/// What is known about the version of a plugin on disk.
#[derive(Clone, Debug, PartialEq)]
enum OnDisk {
    Nothing,
    /// every bundle found has a readable recorded version; this is the lowest of them
    Version(String),
    /// something is there, but a version is not recorded for it or cannot be read
    Unknown,
}

impl OnDisk {
    fn of<'a>(versions: impl Iterator<Item = Option<&'a String>>) -> OnDisk {
        let mut out = OnDisk::Nothing;
        for version in versions {
            out = match (out, version.filter(|v| version_numbers(v).is_some())) {
                (OnDisk::Unknown, _) | (_, None) => OnDisk::Unknown,
                (OnDisk::Version(low), Some(v)) if !is_newer(&low, v) => OnDisk::Version(low),
                (_, Some(v)) => OnDisk::Version(v.clone()),
            };
        }
        out
    }

    /// Installing `candidate` would be an update: it is readable, and what is on disk is older
    /// or of unknown version. (An unknown installed version is offered an update; an unknown
    /// candidate is never treated as newer.)
    fn would_update_to(&self, candidate: &str) -> bool {
        match self {
            OnDisk::Nothing => false,
            OnDisk::Unknown => version_numbers(candidate).is_some(),
            OnDisk::Version(installed) => is_newer(candidate, installed),
        }
    }
}

/// A plugin the launcher can list or remove: one it carries, or one it installed from a release
/// earlier and recorded in installed.json.
#[derive(Clone, Debug)]
struct Known {
    slug: String,
    name: String,
    kind: String,
    /// none = not inside this launcher
    embedded_version: Option<String>,
}

impl Known {
    fn of(plugin: &Plugin) -> Known {
        Known {
            slug: plugin.slug.clone(),
            name: plugin.name.clone(),
            kind: plugin.kind.clone(),
            embedded_version: Some(plugin.version.clone()),
        }
    }
    /// The plugin's own name and, for a renamed product, its other name ("IronJaw G-Bus"). Both
    /// are this plugin's copies, whichever of the two is on disk.
    fn names(&self) -> Vec<String> {
        std::iter::once(self.name.clone()).chain(other_name(&self.slug, &self.name)).collect()
    }
    /// "Topology G-Bus.vst3" (and "IronJaw G-Bus.vst3"): the names this plugin has in a format folder
    fn roots(&self, format: Format) -> Vec<String> {
        self.names().iter().map(|name| format!("{name}.{}", format.ext())).collect()
    }
}

/// Plugins inside the launcher first, then recorded ones it does not carry. A record only counts
/// when its id and name pass the same checks as a release list entry (the marker is a file on
/// disk and is not trusted further than that).
fn known_plugins(payload: &Payload, state: &State) -> Vec<Known> {
    let mut out: Vec<Known> = payload.manifest.plugins.iter().map(Known::of).collect();
    for (slug, rec) in &state.plugins {
        let clash = out.iter().any(|k| k.slug == *slug || same_name(&k.slug, &k.name, &rec.name));
        if !clash && release::slug_ok(slug) && release::name_ok(&rec.name) {
            out.push(Known { slug: slug.clone(), name: rec.name.clone(), kind: rec.kind.clone(), embedded_version: None });
        }
    }
    out
}

/// A recorded path is honoured only when it is exactly this plugin's own bundle, "<name>.vst3" or
/// "<name>.clap" (under its name or its old name), directly inside this run's folder for that format. Nothing is ever read from,
/// looked at or deleted at any other path that installed.json names: the record is a file on
/// disk, and whoever can edit it must not be able to point the launcher anywhere.
fn honoured(known: &Known, dirs: &Dirs, item: &Item) -> bool {
    known.roots(item.format).iter().any(|root| same_path(Path::new(&item.path), &dirs.dir(item.format).join(root)))
}

/// What is on disk for one plugin, in this run's folders: (format, path, recorded version).
fn found_on_disk(known: &Known, dirs: &Dirs, state: &State) -> Vec<(Format, PathBuf, Option<String>)> {
    let recorded = state.plugins.get(&known.slug);
    let mut found = Vec::new();
    for format in Format::ALL {
        // the plugin's own name first, then its old name (both can be there after a failed removal)
        for root in known.roots(format) {
            let path = dirs.dir(format).join(root);
            if exists(&path) {
                let version = recorded
                    .and_then(|rec| rec.items.iter().find(|item| item.format == format && same_path(Path::new(&item.path), &path)))
                    .map(|item| item.version.clone());
                found.push((format, path, version));
            }
        }
    }
    found
}

pub fn status(payload: &Payload, dirs: &Dirs) -> Vec<PluginStatus> {
    let state = State::load(&dirs.state);
    let mut out = Vec::new();
    for known in known_plugins(payload, &state) {
        let found = found_on_disk(&known, dirs, &state);
        if found.is_empty() && known.embedded_version.is_none() {
            continue; // a record of something that is gone and that this launcher cannot reinstall
        }
        let on_disk = OnDisk::of(found.iter().map(|(_, _, v)| v.as_ref()));
        let outdated = known.embedded_version.as_deref().is_some_and(|embedded| on_disk.would_update_to(embedded));
        let status = if found.is_empty() {
            Status::NotInstalled
        } else if outdated {
            Status::UpdateAvailable
        } else {
            Status::Installed
        };
        let lowest = match on_disk {
            OnDisk::Version(v) => Some(v),
            _ => None,
        };
        let status_text = match (status, &lowest) {
            (Status::NotInstalled, _) => "Not installed".to_string(),
            (Status::UpdateAvailable, _) => "Update available".to_string(),
            (Status::Installed, Some(v)) => format!("Installed {v}"),
            (Status::Installed, None) => "Installed".to_string(),
        };
        let formats: Vec<Format> =
            Format::ALL.into_iter().filter(|format| found.iter().any(|(f, _, _)| f == format)).collect();
        out.push(PluginStatus {
            slug: known.slug.clone(),
            name: known.name.clone(),
            kind: known.kind.clone(),
            status,
            status_text,
            embedded: known.embedded_version.is_some(),
            available_version: known.embedded_version.clone().unwrap_or_default(),
            installed_version: lowest,
            formats,
            paths: found.iter().map(|(_, p, _)| p.to_string_lossy().into_owned()).collect(),
        });
    }
    out
}

// ---------- what a release check adds ----------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// installed, nothing newer known
    Current,
    /// installed, and a newer version is inside the launcher or in the release
    Update,
    /// not installed, inside this launcher
    Install,
    /// not installed and not inside this launcher: only the release has it
    New,
}

/// One plugin as the window and `--check` show it: what is on disk, what the launcher carries
/// and, after a check, what the release has.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Row {
    #[serde(flatten)]
    pub plugin: PluginStatus,
    pub release_version: Option<String>,
    pub action: Action,
    /// version an install or update would put on disk
    pub target_version: Option<String>,
    /// that version would be downloaded rather than taken from inside the launcher
    pub download: bool,
    /// the release marks it as a premium plugin (it installs like any other and locks itself)
    #[serde(default)]
    pub premium: bool,
}

/// The release entry for a slug, unless it disagrees with this launcher about which plugin
/// that id names (then it is ignored rather than allowed to rename things).
fn release_entry<'a>(payload: &Payload, list: &'a ReleaseList, slug: &str) -> Option<&'a ReleasePlugin> {
    list.plugin(slug).filter(|r| consistent(payload, r).is_ok())
}

fn consistent(payload: &Payload, r: &ReleasePlugin) -> Result<(), String> {
    for p in &payload.manifest.plugins {
        // a list from before the rename names the same plugin by its old name
        if (p.slug == r.slug) != same_name(&p.slug, &p.name, &r.name) {
            return Err(format!("The update list does not match this launcher for \"{}\". Nothing was changed for it.", r.slug));
        }
    }
    Ok(())
}

pub fn rows(payload: &Payload, dirs: &Dirs, list: Option<&ReleaseList>) -> Vec<Row> {
    let mut out: Vec<Row> = Vec::new();
    for plugin in status(payload, dirs) {
        let release_version = list.and_then(|l| release_entry(payload, l, &plugin.slug)).map(|r| r.version.clone());
        let embedded = plugin.embedded.then(|| plugin.available_version.clone());
        let (target_version, download) = match (&embedded, &release_version) {
            (Some(e), Some(r)) if is_newer(r, e) => (Some(r.clone()), true),
            (Some(e), _) => (Some(e.clone()), false),
            (None, Some(r)) => (Some(r.clone()), true),
            (None, None) => (None, false),
        };
        // on disk with no version on record (or an unreadable one): unknown, so offered an update
        let on_disk = match (plugin.status, &plugin.installed_version) {
            (Status::NotInstalled, _) => OnDisk::Nothing,
            (_, Some(installed)) => OnDisk::Version(installed.clone()),
            (_, None) => OnDisk::Unknown,
        };
        let action = match &target_version {
            _ if on_disk == OnDisk::Nothing => Action::Install,
            Some(target) if on_disk.would_update_to(target) => Action::Update,
            _ => Action::Current,
        };
        let premium = list.and_then(|l| release_entry(payload, l, &plugin.slug)).is_some_and(|r| r.premium);
        out.push(Row { plugin, release_version, action, target_version, download, premium });
    }
    for r in list.map(|l| l.plugins.as_slice()).unwrap_or_default() {
        if out.iter().any(|row| row.plugin.slug == r.slug) || consistent(payload, r).is_err() {
            continue;
        }
        out.push(Row {
            plugin: PluginStatus {
                slug: r.slug.clone(),
                name: r.name.clone(),
                kind: r.kind.clone(),
                status: Status::NotInstalled,
                status_text: "Not installed".to_string(),
                embedded: false,
                available_version: String::new(),
                installed_version: None,
                formats: vec![],
                paths: vec![],
            },
            release_version: Some(r.version.clone()),
            action: Action::New,
            target_version: Some(r.version.clone()),
            download: true,
            premium: r.premium,
        });
    }
    out
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CheckInfo {
    pub release_version: String,
    pub launcher_version: String,
    pub latest_launcher: Option<String>,
    /// a newer launcher than this one is out
    pub launcher_update: bool,
    pub rows: Vec<Row>,
}

pub fn check(payload: &Payload, dirs: &Dirs, list: &ReleaseList) -> CheckInfo {
    let own = env!("CARGO_PKG_VERSION");
    CheckInfo {
        release_version: list.version.clone(),
        launcher_version: own.to_string(),
        latest_launcher: list.launcher_version.clone(),
        launcher_update: list.launcher_version.as_deref().is_some_and(|latest| is_newer(latest, own)),
        rows: rows(payload, dirs, Some(list)),
    }
}

impl CheckInfo {
    /// One line per plugin and one for the launcher, for `--check`.
    pub fn lines(&self) -> Vec<String> {
        let dash = |v: &Option<String>| v.clone().unwrap_or_else(|| "-".to_string());
        let mut out = Vec::new();
        for row in &self.rows {
            let p = &row.plugin;
            let installed = match (&p.installed_version, p.status) {
                (Some(v), _) => v.clone(),
                (None, Status::NotInstalled) => "-".to_string(),
                (None, _) => "unknown".to_string(),
            };
            let from = if row.download { "download from GitHub" } else { "from this launcher" };
            let target = dash(&row.target_version);
            let would = match row.action {
                Action::Current => "up to date".to_string(),
                Action::Update => format!("update to {target} ({from})"),
                Action::Install => format!("not installed; install would give {target} ({from})"),
                Action::New => format!("new; install would give {target} ({from})"),
            };
            out.push(format!(
                "{:<12} installed {:<8} embedded {:<8} release {:<8} {would}",
                p.slug,
                installed,
                if p.embedded { p.available_version.as_str() } else { "-" },
                dash(&row.release_version),
            ));
        }
        out.push(match (&self.latest_launcher, self.launcher_update) {
            (Some(latest), true) => {
                format!("launcher     {} here, {latest} is out: get it at {}", self.launcher_version, release::RELEASES_PAGE)
            }
            (Some(latest), false) => format!("launcher     {} here, {latest} in the release: up to date", self.launcher_version),
            (None, _) => format!("launcher     {} here, the release names no launcher", self.launcher_version),
        });
        out
    }
}

// ---------- errors ----------

#[derive(Debug)]
enum Fail {
    /// a host has the file open
    Locked,
    /// no permission to write to this folder
    Denied(PathBuf),
    Other(String),
}

impl Fail {
    fn text(&self, name: &str) -> String {
        match self {
            Fail::Locked => format!("{name} is in use. Close your DAW and try again."),
            Fail::Denied(dir) => {
                format!("No permission to write to {}. Run the launcher as administrator.", dir.display())
            }
            Fail::Other(e) => format!("{name}: {e}"),
        }
    }
}

/// The nearest existing ancestor of `path` accepts a new file. Creates and deletes an empty probe file.
pub fn writable(path: &Path) -> bool {
    let mut dir = path;
    while !dir.is_dir() {
        match dir.parent() {
            Some(parent) => dir = parent,
            None => return false,
        }
    }
    let probe = dir.join(format!(".ironjaw-launcher-probe-{}", std::process::id()));
    match fs::OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(file) => {
            drop(file);
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// Sort an I/O error on something inside `dir` into "in use", "no permission" or other.
fn classify(err: io::Error, dir: &Path, what: &Path) -> Fail {
    match err.raw_os_error() {
        // ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION
        Some(32) | Some(33) if cfg!(windows) => Fail::Locked,
        _ if err.kind() == io::ErrorKind::PermissionDenied => {
            // Access denied on a file in a folder we can write to means the file itself is held open
            if writable(dir) {
                Fail::Locked
            } else {
                Fail::Denied(dir.to_path_buf())
            }
        }
        _ => Fail::Other(format!("{} ({err})", what.display())),
    }
}

/// Fail early if any file below `target` cannot be opened for writing (a host has the plugin loaded).
fn check_not_in_use(target: &Path, dir: &Path) -> Result<(), Fail> {
    let Ok(meta) = fs::symlink_metadata(target) else { return Ok(()) };
    if meta.file_type().is_symlink() {
        return Ok(()); // only the link itself is ever replaced or removed
    }
    if meta.is_dir() {
        for entry in fs::read_dir(target).map_err(|e| classify(e, dir, target))? {
            let entry = entry.map_err(|e| classify(e, dir, target))?;
            check_not_in_use(&entry.path(), dir)?;
        }
        Ok(())
    } else {
        fs::OpenOptions::new().write(true).open(target).map(drop).map_err(|e| classify(e, dir, target))
    }
}

/// Delete a file, a folder tree or a link (never what a link points at). Missing is fine.
fn remove_any(path: &Path, dir: &Path) -> Result<(), Fail> {
    let Ok(meta) = fs::symlink_metadata(path) else { return Ok(()) };
    let result = if meta.file_type().is_symlink() {
        fs::remove_dir(path).or_else(|_| fs::remove_file(path))
    } else if meta.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    result.map_err(|e| classify(e, dir, path))
}

// ---------- install ----------

/// Write one bundle into `dir`, replacing an existing one of the same name. The new copy is
/// extracted next to the target under a temp name and renamed into place. `source` is the
/// payload inside the exe or one made from a verified release zip.
fn install_bundle(source: &Payload, bundle: &Bundle, dir: &Path) -> Result<PathBuf, Fail> {
    fs::create_dir_all(dir).map_err(|e| classify(e, dir, dir))?;
    let target = dir.join(&bundle.root);
    let stage = dir.join(format!("{}.ijtmp", bundle.root));
    let old = dir.join(format!("{}.ijold", bundle.root));
    check_not_in_use(&target, dir)?;
    remove_any(&stage, dir)?;
    remove_any(&old, dir)?;

    let extracted = (|| -> Result<(), Fail> {
        for file in &bundle.files {
            // validated when the payload was opened: `path` is `root` or `root/...`, no "..", no drive
            let rest = file.path[bundle.root.len()..].trim_start_matches('/');
            let mut out_path = stage.clone();
            for part in rest.split('/').filter(|p| !p.is_empty()) {
                out_path.push(part);
            }
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent).map_err(|e| classify(e, dir, parent))?;
            }
            let mut out = fs::File::create(&out_path).map_err(|e| classify(e, dir, &out_path))?;
            let written =
                source.extract(&file.entry, file.size, &mut out).map_err(|e| classify(e, dir, &out_path))?;
            if written != file.size {
                return Err(Fail::Other(format!("{} is not the {} bytes expected", file.path, file.size)));
            }
        }
        Ok(())
    })();
    if let Err(e) = extracted {
        let _ = remove_any(&stage, dir);
        return Err(e);
    }

    let swapped = (|| -> Result<(), Fail> {
        let existing = fs::symlink_metadata(&target).ok();
        match existing {
            None => fs::rename(&stage, &target).map_err(|e| classify(e, dir, &target)),
            // file over file: one atomic replace
            Some(meta) if meta.is_file() && bundle.is_single_file() => {
                fs::rename(&stage, &target).map_err(|e| classify(e, dir, &target))
            }
            Some(_) => {
                fs::rename(&target, &old).map_err(|e| classify(e, dir, &target))?;
                if let Err(e) = fs::rename(&stage, &target) {
                    let _ = fs::rename(&old, &target); // put the previous copy back
                    return Err(classify(e, dir, &target));
                }
                remove_any(&old, dir)
            }
        }
    })();
    if let Err(e) = swapped {
        let _ = remove_any(&stage, dir);
        return Err(e);
    }
    Ok(target)
}

fn plural(n: usize) -> String {
    if n == 1 {
        "1 plugin".to_string()
    } else {
        format!("{n} plugins")
    }
}

fn format_names(formats: &[Format]) -> String {
    formats.iter().map(|f| f.label()).collect::<Vec<_>>().join(" + ")
}

/// The copy of a plugin an install will use.
pub enum Chosen<'a> {
    /// from inside the exe
    Embedded(&'a Plugin),
    /// from inside the exe because GitHub could not be asked whether there is something newer
    Fallback(&'a Plugin),
    /// from the release: to be downloaded (or read from the cache) and verified
    Release(ReleasePlugin),
}

/// Decide where a plugin comes from. Only `Auto` and `Release` touch the network, and only to
/// read the list.
pub fn choose<'a>(payload: &'a Payload, mode: SourceMode, slug: &str, net: &mut Net) -> Result<Chosen<'a>, String> {
    let embedded = payload.plugin(slug);
    let unknown = || format!("Unknown plugin \"{slug}\".");
    if mode == SourceMode::Embedded {
        return embedded.map(Chosen::Embedded).ok_or_else(unknown);
    }
    let list = match net.list() {
        Ok(list) => list,
        Err(e) => {
            return match (mode, embedded) {
                (SourceMode::Auto, Some(plugin)) => Ok(Chosen::Fallback(plugin)),
                _ if e.message == release::UNREACHABLE => {
                    let name = embedded.map(|p| p.name.as_str()).unwrap_or(slug);
                    Err(format!("Could not reach GitHub, so {name} was not downloaded."))
                }
                _ => Err(e.message),
            }
        }
    };
    let release = list.plugin(slug);
    if let Some(r) = release {
        consistent(payload, r)?;
    }
    match (embedded, release) {
        (None, None) => Err(unknown()),
        (Some(e), None) if mode == SourceMode::Auto => Ok(Chosen::Embedded(e)),
        (Some(e), None) => Err(format!("{} is not in the release on GitHub.", e.name)),
        (None, Some(r)) => Ok(Chosen::Release(r.clone())),
        (Some(e), Some(r)) => {
            if mode == SourceMode::Release || is_newer(&r.version, &e.version) {
                Ok(Chosen::Release(r.clone()))
            } else {
                Ok(Chosen::Embedded(e))
            }
        }
    }
}

struct Work {
    dirs: Dirs,
    state: State,
    formats: Vec<Format>,
    /// Op::Update: only what is installed, only when the source is newer
    update: bool,
    /// installed.json needs writing
    dirty: bool,
    installed: Vec<String>,
    removed: Vec<String>,
    failed: Vec<Failure>,
    notes: Vec<String>,
    log: Vec<String>,
}

impl Work {
    fn fail(&mut self, slug: &str, name: &str, error: String, locked: bool) {
        self.log.push(error.clone());
        self.failed.push(Failure { slug: slug.to_string(), name: name.to_string(), error, locked });
    }

    fn note(&mut self, text: String) {
        self.log.push(text.clone());
        self.notes.push(text);
    }

    /// The formats to write for this plugin at this version, or none when it is to be left alone:
    /// nothing installed to update, already up to date, or a newer version is installed.
    fn formats_for(&mut self, slug: &str, name: &str, version: &str) -> Option<Vec<Format>> {
        let known = Known { slug: slug.to_string(), name: name.to_string(), kind: String::new(), embedded_version: None };
        // every "<name>.<ext>" in this run's folders, with the version this launcher recorded for it
        let found = found_on_disk(&known, &self.dirs, &self.state);
        let formats: Vec<Format> = if self.update {
            Format::ALL.into_iter().filter(|format| found.iter().any(|(f, _, _)| f == format)).collect()
        } else {
            self.formats.clone()
        };
        if formats.is_empty() {
            self.note(format!("{name} is not installed."));
            return None;
        }
        let versions: Vec<Option<&String>> =
            found.iter().filter(|(f, _, _)| formats.contains(f)).map(|(_, _, v)| v.as_ref()).collect();
        // Never a downgrade: only a version that is known to be newer blocks. An unknown installed
        // version blocks nothing, and an unknown candidate is not "older" than anything either.
        if let Some(newer) = versions.iter().flatten().find(|installed| is_newer(installed, version)) {
            self.note(format!("{name} {newer} is installed and is newer than {version}. Left as it is."));
            return None;
        }
        // An update needs the candidate to be known newer than what is there, or what is there to be unknown.
        if self.update && !OnDisk::of(versions.into_iter()).would_update_to(version) {
            self.note(format!("{name} is already up to date."));
            return None;
        }
        Some(formats)
    }

    fn install(&mut self, source: &Payload, plugin: &Plugin, formats: &[Format]) {
        let mut done: Vec<(Format, PathBuf)> = Vec::new();
        // look at every format first, so a plugin that is open in a host is not half updated
        let mut failure = formats.iter().find_map(|format| {
            let dir = self.dirs.dir(*format);
            check_not_in_use(&dir.join(&plugin.bundle(*format)?.root), dir).err()
        });
        for format in formats {
            if failure.is_some() {
                break;
            }
            let Some(bundle) = plugin.bundle(*format) else { continue };
            match install_bundle(source, bundle, self.dirs.dir(*format)) {
                Ok(path) => {
                    done.push((*format, path));
                    self.remove_old_copy(plugin, *format);
                }
                Err(e) => {
                    failure = Some(e);
                    break;
                }
            }
        }
        if !done.is_empty() {
            // record what was written, also when a later format failed
            self.dirty = true;
            let rec = self.state.plugins.entry(plugin.slug.clone()).or_default();
            rec.name = plugin.name.clone();
            rec.kind = plugin.kind.clone();
            rec.version = plugin.version.clone();
            for (format, path) in &done {
                rec.items.retain(|item| !same_path(Path::new(&item.path), path));
                rec.items.push(Item {
                    format: *format,
                    path: path.to_string_lossy().into_owned(),
                    version: plugin.version.clone(),
                });
            }
        }
        match failure {
            Some(e) => {
                let locked = matches!(e, Fail::Locked);
                self.fail(&plugin.slug, &plugin.name, e.text(&plugin.name), locked);
            }
            None if done.is_empty() => {
                self.note(format!("{}: nothing to install for {}", plugin.name, format_names(formats)))
            }
            None => {
                let written: Vec<Format> = done.iter().map(|(f, _)| *f).collect();
                let verb = if self.update { "Updated" } else { "Installed" };
                self.log.push(format!("{verb} {} {} ({})", plugin.name, plugin.version, format_names(&written)));
                self.installed.push(plugin.slug.clone());
            }
        }
    }

    /// After "Topology X" is fully in place in a format folder: delete "IronJaw X" (the same
    /// product under its old name) from that same folder, if it is there. Only that exact name and
    /// only for a renamed product. (The other way round too: should a release still ship a renamed
    /// product under its old name, the new-named copy goes, so there is never more than one copy.)
    /// A failure here does not fail the install; it is said in the report, and the old copy stays
    /// listed (with its recorded version) so the next update tries again.
    fn remove_old_copy(&mut self, plugin: &Plugin, format: Format) {
        let Some(old_name) = other_name(&plugin.slug, &plugin.name) else { return };
        let what = if plugin.name.starts_with(NAME_PREFIX) { "old copy" } else { "copy under the new name" };
        let dir = self.dirs.dir(format).to_path_buf();
        let old = dir.join(format!("{old_name}.{}", format.ext()));
        if !exists(&old) {
            return;
        }
        match check_not_in_use(&old, &dir).and_then(|()| remove_any(&old, &dir)) {
            Ok(()) => {
                self.log.push(format!("Removed the {what} {}", old.display()));
                if let Some(rec) = self.state.plugins.get_mut(&plugin.slug) {
                    rec.items.retain(|item| !same_path(Path::new(&item.path), &old));
                }
                self.dirty = true;
            }
            Err(e) => {
                let why = match e {
                    Fail::Locked => "it is in use; close your DAW".to_string(),
                    Fail::Denied(_) => "no permission".to_string(),
                    Fail::Other(e) => e,
                };
                self.note(format!(
                    "{} is installed, but the {what} {} could not be removed ({why}). Update again, or delete it by hand.",
                    plugin.name,
                    old.display()
                ));
            }
        }
    }

    fn remove(&mut self, known: &Known) {
        // recorded by this launcher, or named exactly like this plugin's bundle in the format folder
        let mut targets: Vec<(PathBuf, PathBuf)> = Vec::new(); // (path, its folder)
        for (format, path, _) in found_on_disk(known, &self.dirs, &self.state) {
            if self.formats.contains(&format) {
                let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
                targets.push((path, dir));
            }
        }

        let mut result = Ok(());
        for (path, dir) in &targets {
            result = check_not_in_use(path, dir);
            if result.is_err() {
                break;
            }
        }
        let mut removed_any = false;
        if result.is_ok() {
            for (path, dir) in &targets {
                result = remove_any(path, dir);
                if result.is_err() {
                    break;
                }
                removed_any = true;
            }
        }
        // Record entries that are not this plugin's bundle in this run's folders are never acted
        // on (not deleted, not even looked at on disk); say so. The rest is forgotten once gone.
        let mut ignored = Vec::new();
        if let Some(rec) = self.state.plugins.get_mut(&known.slug) {
            let before = rec.items.len();
            let dirs = &self.dirs;
            let formats = &self.formats;
            rec.items.retain(|item| {
                if honoured(known, dirs, item) {
                    return exists(Path::new(&item.path));
                }
                if formats.contains(&item.format) {
                    ignored.push(format!("Ignored a recorded path that is not in the plugin folders of this run: {}", item.path));
                }
                true
            });
            self.dirty |= rec.items.len() != before;
            if rec.items.is_empty() {
                self.state.plugins.remove(&known.slug);
                self.dirty = true;
            }
        }
        match result {
            Err(e) => {
                let locked = matches!(e, Fail::Locked);
                self.fail(&known.slug, &known.name, e.text(&known.name), locked);
            }
            Ok(()) if removed_any => {
                self.log.push(format!("Removed {}", known.name));
                self.removed.push(known.slug.clone());
            }
            Ok(()) => self.log.push(format!("{} is not installed", known.name)),
        }
        for text in ignored {
            self.note(text);
        }
    }
}

/// Paths a remove plan would delete (used to decide whether elevation is needed at all).
pub fn remove_targets(payload: &Payload, plan: &Plan) -> Vec<PathBuf> {
    let dirs = plan.dirs();
    let state = State::load(&dirs.state);
    let known = known_plugins(payload, &state);
    let mut out = Vec::new();
    for slug in &plan.slugs {
        let Some(known) = known.iter().find(|k| k.slug == *slug) else { continue };
        for (format, path, _) in found_on_disk(known, &dirs, &state) {
            if plan.formats.contains(&format) {
                out.push(path);
            }
        }
    }
    out
}

/// true when the plan touches a folder this process cannot write to.
pub fn needs_elevation(payload: &Payload, plan: &Plan) -> bool {
    match plan.op {
        Op::List | Op::Check => false,
        Op::Install => plan.formats.iter().any(|f| !writable(plan.dirs().dir(*f))) || !writable(&plan.state_file),
        Op::Update => Format::ALL.iter().any(|f| !writable(plan.dirs().dir(*f))) || !writable(&plan.state_file),
        Op::Remove => {
            let targets = remove_targets(payload, plan);
            !targets.is_empty()
                && (targets.iter().any(|p| !writable(p.parent().unwrap_or(p))) || !writable(&plan.state_file))
        }
    }
}

/// Download (into the cache, with progress) whatever the plan will take from the release, so the
/// elevated step finds it there. Purely a head start: that step checks every file again and
/// downloads what is missing itself, so failures here are not reported.
pub fn prefetch(payload: &Payload, plan: &Plan, net: &mut Net) {
    if plan.source == SourceMode::Embedded || !matches!(plan.op, Op::Install | Op::Update) {
        return;
    }
    for slug in &plan.slugs {
        if let Ok(Chosen::Release(r)) = choose(payload, plan.source, slug, net) {
            let _ = net.zip_for(&r);
        }
    }
}

/// Run a plan the way the elevated step does: GitHub is asked directly for anything that comes
/// from the release, the cache is read (and checked) but never written.
pub fn apply(payload: &Payload, plan: &Plan) -> Report {
    let mut net = Net::new(release::Endpoint::resolve(), plan.cache_dir.clone(), false);
    apply_with(payload, plan, &mut net)
}

/// Run a plan against its folders and describe the outcome.
pub fn apply_with(payload: &Payload, plan: &Plan, net: &mut Net) -> Report {
    let dirs = plan.dirs();
    let mut formats = plan.formats.clone();
    formats.dedup();
    let (state, unreadable) = State::read(&dirs.state);
    let mut work = Work {
        state,
        dirs: dirs.clone(),
        formats,
        update: plan.op == Op::Update,
        dirty: false,
        installed: vec![],
        removed: vec![],
        failed: vec![],
        notes: vec![],
        log: vec![],
    };
    let mut fell_back = false;
    if unreadable {
        work.note(RECORD_UNREADABLE.to_string());
        if matches!(plan.op, Op::Install | Op::Update | Op::Remove) {
            State::keep_unreadable_copy(&dirs.state); // the record is about to be rewritten
        }
    }

    let mut done: Vec<&str> = Vec::new();
    for slug in &plan.slugs {
        if done.contains(&slug.as_str()) || !matches!(plan.op, Op::Install | Op::Update | Op::Remove) {
            continue;
        }
        done.push(slug);
        if plan.op == Op::Remove {
            match known_plugins(payload, &work.state).into_iter().find(|k| k.slug == *slug) {
                Some(known) => work.remove(&known),
                None => work.fail(slug, slug, format!("Unknown plugin \"{slug}\"."), false),
            }
            continue;
        }
        match choose(payload, plan.source, slug, net) {
            Ok(Chosen::Embedded(plugin)) => {
                if let Some(formats) = work.formats_for(&plugin.slug, &plugin.name, &plugin.version) {
                    work.install(payload, plugin, &formats);
                }
            }
            Ok(Chosen::Fallback(plugin)) => {
                if !fell_back {
                    fell_back = true;
                    work.note("Could not reach GitHub to look for newer versions. Used the copies inside this launcher.".to_string());
                }
                if let Some(formats) = work.formats_for(&plugin.slug, &plugin.name, &plugin.version) {
                    work.install(payload, plugin, &formats);
                }
            }
            Ok(Chosen::Release(r)) => {
                // decide first, so nothing is downloaded for a plugin that will be left alone
                // said with this launcher's name for it (a list from before the rename has the old one)
                let shown = payload.plugin(&r.slug).map_or(r.name.as_str(), |p| p.name.as_str());
                let Some(formats) = work.formats_for(&r.slug, shown, &r.version) else { continue };
                let unpacked = net
                    .zip_for(&r)
                    .and_then(|zip| Payload::from_plugin_zip(zip, &r.slug, &r.name, &r.kind, &r.version));
                match unpacked {
                    Ok(source) => {
                        let plugin = source.manifest.plugins[0].clone();
                        work.install(&source, &plugin, &formats);
                    }
                    Err(e) => work.fail(&r.slug, shown, e, false),
                }
            }
            Err(e) => {
                let name = payload.plugin(slug).map(|p| p.name.as_str()).unwrap_or(slug);
                work.fail(slug, name, e, false);
            }
        }
    }
    if work.dirty {
        if let Err(e) = work.state.save(&dirs.state) {
            work.fail("", "installed.json", format!("Could not write {} ({e}).", dirs.state.display()), false);
        }
    }

    let message = summary(plan.op, payload, &work);
    Report {
        ok: work.failed.is_empty(),
        op: plan.op,
        message,
        installed: work.installed,
        removed: work.removed,
        failed: work.failed,
        notes: work.notes,
        log: work.log,
        version: payload.manifest.version.clone(),
        launcher_version: env!("CARGO_PKG_VERSION").to_string(),
        vst3_dir: dirs.vst3.to_string_lossy().into_owned(),
        clap_dir: dirs.clap.to_string_lossy().into_owned(),
        state_file: dirs.state.to_string_lossy().into_owned(),
        plugins: status(payload, &dirs),
        check: None,
        devtools: cfg!(feature = "devtools"),
    }
}

fn summary(op: Op, payload: &Payload, work: &Work) -> String {
    let (done, verb, tail) = match op {
        Op::List | Op::Check => return format!("{} in this launcher.", plural(payload.manifest.plugins.len())),
        Op::Install => (work.installed.len(), "Installed", " Rescan plugins in your host."),
        Op::Update => (work.installed.len(), "Updated", " Rescan plugins in your host."),
        Op::Remove => (work.removed.len(), "Removed", ""),
    };
    let Some(first) = work.failed.first() else {
        return match (op, done) {
            (Op::Update, 0) => "Everything is already up to date.".to_string(),
            // one plugin asked for and left alone: say why
            (Op::Install, 0) if work.notes.len() == 1 => work.notes[0].clone(),
            (Op::Install, 0) => "Nothing to install.".to_string(),
            (_, 0) => "Nothing to remove.".to_string(),
            _ => format!("{verb} {}.{tail}", plural(done)),
        };
    };
    let locked: Vec<&str> = work.failed.iter().filter(|f| f.locked).map(|f| f.name.as_str()).collect();
    let problem = if locked.len() > 1 && locked.len() == work.failed.len() {
        format!("{} plugins are in use. Close your DAW and try again.", locked.len())
    } else if work.failed.len() > 1 {
        format!("{} (and {} more)", first.error, work.failed.len() - 1)
    } else {
        first.error.clone()
    };
    if done == 0 {
        problem
    } else {
        format!("{verb} {} of {}. {problem}", done, done + work.failed.len())
    }
}

// ---------- tests ----------

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::release::tests::{plugin_zip, zip_with, Server};
    use std::{borrow::Cow, io::Write, sync::atomic::{AtomicU32, Ordering}};

    /// A temp folder that is deleted when the test ends.
    pub struct Tmp(pub PathBuf);
    impl Tmp {
        pub fn new() -> Tmp {
            static N: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!(
                "ij-launcher-test-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::SeqCst)
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Tmp(dir)
        }
        pub fn dirs(&self) -> Dirs {
            Dirs {
                vst3: self.0.join("VST3"),
                clap: self.0.join("CLAP"),
                state: self.0.join("state").join("installed.json"),
                cache: self.0.join("cache"),
            }
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Build a payload zip from (entry name, bytes) pairs and a manifest.
    pub fn zip_of(entries: &[(&str, &[u8])], manifest: &serde_json::Value) -> Vec<u8> {
        let mut zw = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        for (name, data) in entries {
            zw.start_file(name.to_string(), opts).unwrap();
            zw.write_all(data).unwrap();
        }
        zw.start_file("manifest.json", opts).unwrap();
        zw.write_all(manifest.to_string().as_bytes()).unwrap();
        zw.finish().unwrap().into_inner()
    }

    fn plugin_json(name: &str, slug: &str, version: &str, body: &[u8]) -> serde_json::Value {
        serde_json::json!({
            "name": name, "slug": slug, "type": "Test", "version": version,
            "bundles": [
                { "format": "vst3", "root": format!("{name}.vst3"), "files": [
                    { "path": format!("{name}.vst3/Contents/x86_64-win/{name}.vst3"), "entry": format!("bin/{slug}"), "size": body.len() },
                    { "path": format!("{name}.vst3/Contents/Resources/info.txt"), "entry": "bin/info", "size": 4 },
                ]},
                { "format": "clap", "root": format!("{name}.clap"), "files": [
                    { "path": format!("{name}.clap"), "entry": format!("bin/{slug}"), "size": body.len() },
                ]},
            ],
        })
    }

    /// Two small plugins, "Topology Alpha" (alpha) and "Topology Beta" (beta).
    pub fn payload(version: &str) -> Payload {
        let a = format!("alpha binary {version}");
        let b = format!("beta binary {version}, a little longer");
        let manifest = serde_json::json!({ "schema": 1, "version": version, "plugins": [
            plugin_json("Topology Alpha", "alpha", version, a.as_bytes()),
            plugin_json("Topology Beta", "beta", version, b.as_bytes()),
        ]});
        let zip = zip_of(&[("bin/alpha", a.as_bytes()), ("bin/beta", b.as_bytes()), ("bin/info", b"info")], &manifest);
        Payload::from_bytes(Cow::Owned(zip)).unwrap()
    }

    fn plan(op: Op, slugs: &[&str], formats: &[Format], dirs: &Dirs) -> Plan {
        Plan::new(op, slugs.iter().map(|s| s.to_string()).collect(), formats.to_vec(), dirs)
    }

    fn all(op: Op, dirs: &Dirs) -> Plan {
        plan(op, &["alpha", "beta"], &Format::ALL, dirs)
    }

    /// A network side that cannot reach anything: proves a code path stays offline, or fails as it should.
    fn offline(dirs: &Dirs) -> Net {
        let nowhere = release::Endpoint {
            list_url: "http://127.0.0.1:9/manifest.json".into(),
            download_prefixes: vec!["http://127.0.0.1:9/dl/".into()],
        };
        Net::new(nowhere, Some(dirs.cache.clone()), true)
    }

    fn online(server: &Server, dirs: &Dirs) -> Net {
        Net::new(server.endpoint(), Some(dirs.cache.clone()), true)
    }

    #[test]
    fn install_writes_bundles_and_marker() {
        let tmp = Tmp::new();
        let dirs = tmp.dirs();
        let p = payload("0.2.0");
        let report = apply(&p, &all(Op::Install, &dirs));
        assert!(report.ok, "{:?}", report.log);
        assert_eq!(report.message, "Installed 2 plugins. Rescan plugins in your host.");
        assert_eq!(report.installed, ["alpha", "beta"]);

        let vst3 = dirs.vst3.join("Topology Alpha.vst3/Contents/x86_64-win/Topology Alpha.vst3");
        assert_eq!(fs::read(&vst3).unwrap(), b"alpha binary 0.2.0");
        assert_eq!(fs::read(dirs.vst3.join("Topology Alpha.vst3/Contents/Resources/info.txt")).unwrap(), b"info");
        assert_eq!(fs::read(dirs.clap.join("Topology Beta.clap")).unwrap(), b"beta binary 0.2.0, a little longer");
        // no temp names left behind
        for dir in [&dirs.vst3, &dirs.clap] {
            for entry in fs::read_dir(dir).unwrap() {
                let name = entry.unwrap().file_name().to_string_lossy().into_owned();
                assert!(name.ends_with(".vst3") || name.ends_with(".clap"), "left over: {name}");
            }
        }

        let state = State::load(&dirs.state);
        let alpha = &state.plugins["alpha"];
        assert_eq!(alpha.version, "0.2.0");
        assert_eq!(alpha.kind, "Test");
        assert_eq!(alpha.items.len(), 2);
        assert_eq!(PathBuf::from(&alpha.items[0].path), dirs.vst3.join("Topology Alpha.vst3"));
        assert_eq!(PathBuf::from(&alpha.items[1].path), dirs.clap.join("Topology Alpha.clap"));
        // an embedded install never creates the download cache
        assert!(!dirs.cache.exists());
    }

    #[test]
    fn statuses_follow_install_and_remove() {
        let tmp = Tmp::new();
        let dirs = tmp.dirs();
        let p = payload("0.2.0");
        let before = status(&p, &dirs);
        assert!(before.iter().all(|s| s.status == Status::NotInstalled && s.status_text == "Not installed"));

        apply(&p, &plan(Op::Install, &["beta"], &Format::ALL, &dirs));
        let after = status(&p, &dirs);
        assert_eq!(after[0].status, Status::NotInstalled);
        assert_eq!(after[1].status, Status::Installed);
        assert_eq!(after[1].status_text, "Installed 0.2.0");
        assert_eq!(after[1].installed_version.as_deref(), Some("0.2.0"));
        assert_eq!(after[1].formats, [Format::Vst3, Format::Clap]);

        let report = apply(&p, &all(Op::Remove, &dirs));
        assert!(report.ok);
        assert_eq!(report.message, "Removed 1 plugin.");
        assert!(report.plugins.iter().all(|s| s.status == Status::NotInstalled));
        assert!(State::load(&dirs.state).plugins.is_empty());
        assert_eq!(apply(&p, &all(Op::Remove, &dirs)).message, "Nothing to remove.");
    }

    #[test]
    fn older_marker_shows_update_available() {
        let tmp = Tmp::new();
        let dirs = tmp.dirs();
        apply(&payload("0.1.0"), &all(Op::Install, &dirs));
        let new = payload("0.2.0");
        let st = status(&new, &dirs);
        assert_eq!(st[0].status, Status::UpdateAvailable);
        assert_eq!(st[0].status_text, "Update available");
        assert_eq!(st[0].installed_version.as_deref(), Some("0.1.0"));
        assert_eq!(st[0].available_version, "0.2.0");

        // updating one format only is still an update for the other
        apply(&new, &plan(Op::Install, &["alpha"], &[Format::Vst3], &dirs));
        assert_eq!(status(&new, &dirs)[0].status, Status::UpdateAvailable);
        apply(&new, &all(Op::Install, &dirs));
        let st = status(&new, &dirs);
        assert!(st.iter().all(|s| s.status == Status::Installed && s.status_text == "Installed 0.2.0"));
        assert_eq!(fs::read(dirs.clap.join("Topology Alpha.clap")).unwrap(), b"alpha binary 0.2.0");
    }

    #[test]
    fn version_order() {
        use std::cmp::Ordering::{Equal, Greater, Less};
        assert_eq!(compare_versions("0.1.9", "0.2.0"), Some(Less));
        assert_eq!(compare_versions("0.2", "0.2.1"), Some(Less));
        assert_eq!(compare_versions("0.9.0", "0.10.0"), Some(Less));
        assert_eq!(compare_versions("0.2.0", "0.2.0"), Some(Equal));
        assert_eq!(compare_versions("0.2", "0.2.0"), Some(Equal));
        assert_eq!(compare_versions("0.3.0", "0.2.0"), Some(Greater));
        // a version that cannot be read is unknown: neither older nor newer, in either position
        for odd in ["banana", "", "0.2.0-beta", "1..2", "0.2.x"] {
            assert_eq!(compare_versions(odd, "0.2.0"), None, "{odd}");
            assert_eq!(compare_versions("0.2.0", odd), None, "{odd}");
            assert_eq!(compare_versions(odd, odd), None, "{odd}");
            assert!(!is_newer(odd, "0.0.1") && !is_newer("9.9.9", odd) && !is_newer(odd, odd), "{odd}");
        }
        assert!(is_newer("0.2.1", "0.2") && !is_newer("0.2.0", "0.2.0") && !is_newer("0.1.9", "0.2.0"));

        let v = |s: &str| s.to_string();
        let (a, b, odd) = (v("0.3.0"), v("0.2.0"), v("banana"));
        assert_eq!(OnDisk::of(std::iter::empty()), OnDisk::Nothing);
        assert_eq!(OnDisk::of([Some(&a), Some(&b)].into_iter()), OnDisk::Version(v("0.2.0")));
        assert_eq!(OnDisk::of([Some(&b), Some(&a)].into_iter()), OnDisk::Version(v("0.2.0")));
        assert_eq!(OnDisk::of([Some(&a), None].into_iter()), OnDisk::Unknown);
        assert_eq!(OnDisk::of([Some(&odd), Some(&a)].into_iter()), OnDisk::Unknown);
        // unknown on disk is offered a readable candidate; an unreadable candidate is never an update
        assert!(OnDisk::Unknown.would_update_to("0.2.0") && !OnDisk::Unknown.would_update_to("banana"));
        assert!(OnDisk::Version(v("0.2.0")).would_update_to("0.2.1"));
        assert!(!OnDisk::Version(v("0.2.0")).would_update_to("0.2.0") && !OnDisk::Version(v("0.2.0")).would_update_to("banana"));
        assert!(!OnDisk::Nothing.would_update_to("0.2.0"));
    }

    #[test]
    fn unknown_versions_never_block_and_are_offered_an_update() {
        let tmp = Tmp::new();
        let dirs = tmp.dirs();
        let p = payload("0.2.0");
        let clap = dirs.clap.join("Topology Alpha.clap");

        // 1. on disk with no record: offered as an update, and the update goes ahead (that format only)
        fs::create_dir_all(&dirs.clap).unwrap();
        fs::write(&clap, b"copied by hand").unwrap();
        assert_eq!(rows(&p, &dirs, None)[0].action, Action::Update);
        let report = apply(&p, &plan(Op::Update, &["alpha", "beta"], &Format::ALL, &dirs));
        assert!(report.ok, "{:?}", report.log);
        assert_eq!(report.installed, ["alpha"]);
        assert_eq!(fs::read(&clap).unwrap(), b"alpha binary 0.2.0");
        assert!(!dirs.vst3.exists());
        assert_eq!(rows(&p, &dirs, None)[0].action, Action::Current);

        // 2. a recorded version that is not a version: not "newer installed", so an install is
        //    not blocked, and it is offered an update
        let scramble = |to: &str| {
            let mut state = State::load(&dirs.state);
            state.plugins.get_mut("alpha").unwrap().items.iter_mut().for_each(|i| i.version = to.to_string());
            state.save(&dirs.state).unwrap();
        };
        scramble("banana");
        let st = &status(&p, &dirs)[0];
        assert_eq!((st.status, st.installed_version.clone()), (Status::UpdateAvailable, None));
        fs::write(&clap, b"x").unwrap();
        let report = apply(&p, &plan(Op::Install, &["alpha"], &[Format::Clap], &dirs));
        assert_eq!(report.installed, ["alpha"], "{:?}", report.log);
        assert_eq!(fs::read(&clap).unwrap(), b"alpha binary 0.2.0");
        scramble("9.9.9-rc1");
        fs::write(&clap, b"x").unwrap();
        assert_eq!(apply(&p, &plan(Op::Update, &["alpha"], &Format::ALL, &dirs)).installed, ["alpha"]);
        assert_eq!(fs::read(&clap).unwrap(), b"alpha binary 0.2.0");
        // the same against a release: unknown installed is an update there too
        scramble("banana");
        let server = Server::start();
        server.publish_list("0.2.1", vec![server.publish("alpha", "Topology Alpha", "0.3.0", &plugin_zip("Topology Alpha", b"alpha 0.3.0"))]);
        let mut net = online(&server, &dirs);
        let list = net.list().unwrap().clone();
        assert_eq!(rows(&p, &dirs, Some(&list))[0].action, Action::Update);
        let update = plan(Op::Update, &["alpha"], &Format::ALL, &dirs).from_source(SourceMode::Release);
        assert_eq!(apply_with(&p, &update, &mut net).installed, ["alpha"]);
        assert_eq!(fs::read(&clap).unwrap(), b"alpha 0.3.0");

        // 3. a candidate whose version cannot be read is never treated as newer than anything
        let weird = payload("weird");
        let st = &status(&weird, &dirs)[0];
        assert_eq!((st.status, st.installed_version.as_deref()), (Status::Installed, Some("0.3.0")));
        assert_eq!(rows(&weird, &dirs, None)[0].action, Action::Current);
        let report = apply(&weird, &plan(Op::Update, &["alpha"], &Format::ALL, &dirs));
        assert!(report.installed.is_empty());
        assert_eq!(report.message, "Everything is already up to date.");
        assert_eq!(fs::read(&clap).unwrap(), b"alpha 0.3.0");
        // ... also not when what is on disk is unknown too
        scramble("banana");
        assert_eq!(status(&weird, &dirs)[0].status, Status::Installed);
        assert!(apply(&weird, &plan(Op::Update, &["alpha"], &Format::ALL, &dirs)).installed.is_empty());
        assert_eq!(fs::read(&clap).unwrap(), b"alpha 0.3.0");
        // and in auto mode a release with a real version is not "older" than it either: it wins
        // only when it is known to be newer, so the launcher's own copy stays the choice
        assert!(matches!(choose(&weird, SourceMode::Auto, "alpha", &mut net), Ok(Chosen::Embedded(_))));
    }

    #[test]
    fn an_unreadable_record_is_reported_and_kept_aside() {
        let tmp = Tmp::new();
        let dirs = tmp.dirs();
        let p = payload("0.2.0");
        let bad = dirs.state.with_file_name("installed.json.bad");
        assert!(matches!(State::read(&dirs.state), (_, false)), "a missing record is not an unreadable one");
        apply(&p, &all(Op::Install, &dirs));
        assert!(apply(&p, &plan(Op::List, &[], &Format::ALL, &dirs)).notes.is_empty());

        fs::write(&dirs.state, b"{ \"schema\": 1, \"plugins\": { broken").unwrap();
        assert!(matches!(State::read(&dirs.state), (_, true)));
        // what is on disk is still found by name, version unknown, offered an update
        let st = status(&p, &dirs);
        assert!(st.iter().all(|s| s.status == Status::UpdateAvailable && s.installed_version.is_none()));

        // a command that only reads says so and changes nothing
        let report = apply(&p, &plan(Op::List, &[], &Format::ALL, &dirs));
        assert!(report.ok);
        assert_eq!(report.notes, [RECORD_UNREADABLE]);
        assert!(!bad.exists());
        assert_eq!(fs::read(&dirs.state).unwrap(), b"{ \"schema\": 1, \"plugins\": { broken");

        // a command that rewrites the record keeps the old file as installed.json.bad first
        let report = apply(&p, &plan(Op::Update, &["alpha"], &Format::ALL, &dirs));
        assert!(report.ok, "{:?}", report.log);
        assert_eq!(report.installed, ["alpha"]);
        assert_eq!(report.notes, [RECORD_UNREADABLE]);
        assert_eq!(fs::read(&bad).unwrap(), b"{ \"schema\": 1, \"plugins\": { broken");
        let (state, unreadable) = State::read(&dirs.state);
        assert!(!unreadable && state.plugins.contains_key("alpha"));

        // an earlier .bad copy is never overwritten, and failing to make one stops nothing
        fs::write(&dirs.state, b"second mess").unwrap();
        let report = apply(&p, &plan(Op::Remove, &["beta"], &Format::ALL, &dirs));
        assert_eq!(report.removed, ["beta"]);
        assert_eq!(report.notes, [RECORD_UNREADABLE]);
        assert_eq!(fs::read(&bad).unwrap(), b"{ \"schema\": 1, \"plugins\": { broken");
    }

    #[test]
    fn recorded_paths_outside_this_runs_folders_are_never_touched() {
        let tmp = Tmp::new();
        let dirs = tmp.dirs();
        let p = payload("0.2.0");
        apply(&p, &all(Op::Install, &dirs));

        // bundles with exactly alpha's names, but not directly in this run's folder for that format
        let elsewhere = tmp.0.join("elsewhere").join("Topology Alpha.vst3");
        let nested = dirs.vst3.join("sub").join("Topology Alpha.vst3");
        let wrong_folder = dirs.clap.join("Topology Alpha.vst3");
        let elsewhere_clap = tmp.0.join("elsewhere").join("Topology Alpha.clap");
        for d in [&elsewhere, &nested, &wrong_folder] {
            fs::create_dir_all(d.join("Contents")).unwrap();
            fs::write(d.join("Contents").join("keep.bin"), b"keep").unwrap();
        }
        fs::write(&elsewhere_clap, b"keep").unwrap();
        let mut state = State::load(&dirs.state);
        let rec = state.plugins.get_mut("alpha").unwrap();
        for (format, path) in [(Format::Vst3, &elsewhere), (Format::Vst3, &nested), (Format::Vst3, &wrong_folder), (Format::Clap, &elsewhere_clap)] {
            rec.items.push(Item { format, path: path.to_string_lossy().into_owned(), version: "9.9.9".into() });
        }
        state.save(&dirs.state).unwrap();

        // they do not count as installed copies and their versions mean nothing
        let st = &status(&p, &dirs)[0];
        assert_eq!((st.status, st.installed_version.as_deref(), st.paths.len()), (Status::Installed, Some("0.2.0"), 2));
        let plan_all = plan(Op::Remove, &["alpha"], &Format::ALL, &dirs);
        assert_eq!(remove_targets(&p, &plan_all).len(), 2);

        let report = apply(&p, &plan_all);
        assert!(report.ok, "{:?}", report.log);
        assert_eq!(report.removed, ["alpha"]);
        assert!(!dirs.vst3.join("Topology Alpha.vst3").exists() && !dirs.clap.join("Topology Alpha.clap").exists());
        for kept in [&elsewhere, &nested, &wrong_folder] {
            assert_eq!(fs::read(kept.join("Contents").join("keep.bin")).unwrap(), b"keep", "{}", kept.display());
        }
        assert_eq!(fs::read(&elsewhere_clap).unwrap(), b"keep");
        // each one is named in the report
        assert_eq!(report.notes.len(), 4, "{:?}", report.notes);
        for kept in [&elsewhere, &nested, &wrong_folder, &elsewhere_clap] {
            let path = kept.to_string_lossy();
            assert!(report.notes.iter().any(|n| n.starts_with("Ignored a recorded path") && n.ends_with(path.as_ref())), "{path}");
        }
        // asking again changes nothing either
        let report = apply(&p, &plan_all);
        assert_eq!((report.message.as_str(), report.notes.len()), ("Nothing to remove.", 4));
        assert!(elsewhere.exists() && nested.exists() && wrong_folder.exists() && elsewhere_clap.exists());
        // an install is not held back by the "9.9.9" recorded for those paths
        assert_eq!(apply(&p, &plan(Op::Install, &["alpha"], &Format::ALL, &dirs)).installed, ["alpha"]);
    }

    #[test]
    fn remove_leaves_everything_else_alone() {
        let tmp = Tmp::new();
        let dirs = tmp.dirs();
        let p = payload("0.2.0");
        apply(&p, &all(Op::Install, &dirs));

        // things that are not ours: the older "IJ" builds, another vendor, an Topology plugin this
        // launcher does not know, loose files
        let keep_dirs = [
            dirs.vst3.join("IJ Alpha.vst3/Contents/x86_64-win"),
            dirs.vst3.join("Other Vendor.vst3"),
            dirs.vst3.join("Topology Gamma.vst3"),
            dirs.vst3.join("Topology Alpha.vst3.backup"),
        ];
        for d in &keep_dirs {
            fs::create_dir_all(d).unwrap();
        }
        let keep_files = [
            dirs.vst3.join("IJ Alpha.vst3/Contents/x86_64-win/IJ Alpha.vst3"),
            dirs.vst3.join("dummy.txt"),
            dirs.clap.join("IJ Alpha.clap"),
            dirs.clap.join("IJ Beta.clap"),
            dirs.clap.join("dummy.txt"),
            dirs.clap.join("Topology Alpha.clap.bak"),
        ];
        for f in &keep_files {
            fs::write(f, b"keep me").unwrap();
        }

        // installing again over the top does not disturb them either
        assert!(apply(&p, &all(Op::Install, &dirs)).ok);
        let report = apply(&p, &all(Op::Remove, &dirs));
        assert!(report.ok, "{:?}", report.log);
        assert_eq!(report.removed, ["alpha", "beta"]);

        assert!(!dirs.vst3.join("Topology Alpha.vst3").exists());
        assert!(!dirs.vst3.join("Topology Beta.vst3").exists());
        assert!(!dirs.clap.join("Topology Alpha.clap").exists());
        assert!(!dirs.clap.join("Topology Beta.clap").exists());
        for d in &keep_dirs {
            assert!(d.is_dir(), "deleted {}", d.display());
        }
        for f in &keep_files {
            assert_eq!(fs::read(f).unwrap(), b"keep me", "touched {}", f.display());
        }
    }

    #[test]
    fn edited_marker_cannot_delete_other_paths() {
        let tmp = Tmp::new();
        let dirs = tmp.dirs();
        let p = payload("0.2.0");
        apply(&p, &all(Op::Install, &dirs));
        let victim = tmp.0.join("victim.txt");
        let victim_dir = tmp.0.join("IJ Alpha.vst3");
        // a bundle with a valid Topology name, but outside this run's folders
        let elsewhere = tmp.0.join("elsewhere").join("Topology Ghost.vst3");
        fs::write(&victim, b"x").unwrap();
        fs::create_dir_all(&victim_dir).unwrap();
        fs::create_dir_all(&elsewhere).unwrap();
        fs::create_dir_all(dirs.vst3.join("Other Vendor.vst3")).unwrap();

        let item = |format, path: &Path| Item { format, path: path.to_string_lossy().into_owned(), version: "0.2.0".into() };
        let mut state = State::load(&dirs.state);
        let rec = state.plugins.get_mut("alpha").unwrap();
        for path in [&victim, &victim_dir, &dirs.clap.join("Topology Beta.clap")] {
            rec.items.push(item(Format::Vst3, path));
        }
        // made-up plugins this launcher does not carry: a good name pointing elsewhere, and names
        // that are not Topology names at all
        let fake = |name: &str, items: Vec<Item>| Installed { name: name.into(), kind: "x".into(), version: "1".into(), items };
        state.plugins.insert("ghost".into(), fake("Topology Ghost", vec![item(Format::Vst3, &elsewhere), item(Format::Clap, &victim)]));
        state.plugins.insert("other".into(), fake("Other Vendor", vec![item(Format::Vst3, &dirs.vst3.join("Other Vendor.vst3"))]));
        state.plugins.insert("up".into(), fake("Topology ../victim", vec![item(Format::Clap, &victim)]));
        state.plugins.insert("BAD SLUG".into(), fake("Topology Ghost", vec![item(Format::Vst3, &elsewhere)]));
        state.save(&dirs.state).unwrap();

        let report = apply(&p, &plan(Op::Remove, &["alpha", "ghost", "other", "up", "BAD SLUG"], &Format::ALL, &dirs));
        assert_eq!(report.removed, ["alpha"]);
        assert!(victim.exists() && victim_dir.exists() && elsewhere.exists());
        assert!(dirs.vst3.join("Other Vendor.vst3").exists());
        let ignored = |path: &Path| report.notes.iter().any(|n| n.starts_with("Ignored a recorded path") && n.ends_with(path.to_string_lossy().as_ref()));
        assert!(ignored(&victim) && ignored(&victim_dir) && ignored(&elsewhere), "{:?}", report.notes);
        // beta's bundle was listed under alpha with the wrong name for alpha: untouched
        assert!(dirs.clap.join("Topology Beta.clap").exists());
        assert!(!dirs.vst3.join("Topology Alpha.vst3").exists());
        // and none of the made-up records shows up as a plugin
        assert_eq!(status(&p, &dirs).len(), 2);
    }

    #[test]
    fn reinstall_replaces_the_whole_bundle() {
        let tmp = Tmp::new();
        let dirs = tmp.dirs();
        let p = payload("0.2.0");
        apply(&p, &all(Op::Install, &dirs));
        let bin = dirs.vst3.join("Topology Alpha.vst3/Contents/x86_64-win/Topology Alpha.vst3");
        let stray = dirs.vst3.join("Topology Alpha.vst3/Contents/stale.bin");
        fs::write(&bin, b"corrupted").unwrap();
        fs::write(&stray, b"old").unwrap();
        fs::write(dirs.clap.join("Topology Alpha.clap"), b"corrupted").unwrap();

        assert!(apply(&p, &plan(Op::Install, &["alpha"], &Format::ALL, &dirs)).ok);
        assert_eq!(fs::read(&bin).unwrap(), b"alpha binary 0.2.0");
        assert_eq!(fs::read(dirs.clap.join("Topology Alpha.clap")).unwrap(), b"alpha binary 0.2.0");
        assert!(!stray.exists());
        assert!(!dirs.vst3.join("Topology Alpha.vst3.ijold").exists());
        assert_eq!(State::load(&dirs.state).plugins["alpha"].items.len(), 2);
    }

    #[test]
    fn formats_are_respected() {
        let tmp = Tmp::new();
        let dirs = tmp.dirs();
        let p = payload("0.2.0");
        apply(&p, &plan(Op::Install, &["alpha"], &[Format::Clap], &dirs));
        assert!(dirs.clap.join("Topology Alpha.clap").exists());
        assert!(!dirs.vst3.exists());
        assert_eq!(status(&p, &dirs)[0].formats, [Format::Clap]);

        apply(&p, &plan(Op::Install, &["alpha"], &Format::ALL, &dirs));
        apply(&p, &plan(Op::Remove, &["alpha"], &[Format::Clap], &dirs));
        assert!(!dirs.clap.join("Topology Alpha.clap").exists());
        assert!(dirs.vst3.join("Topology Alpha.vst3").exists());
        let st = status(&p, &dirs);
        assert_eq!((st[0].status, st[0].formats.as_slice()), (Status::Installed, &[Format::Vst3][..]));
        assert_eq!(State::load(&dirs.state).plugins["alpha"].items.len(), 1);
    }

    #[test]
    fn bundle_without_marker_is_seen_and_removable() {
        let tmp = Tmp::new();
        let dirs = tmp.dirs();
        let p = payload("0.2.0");
        fs::create_dir_all(&dirs.clap).unwrap();
        fs::write(dirs.clap.join("Topology Alpha.clap"), b"copied by hand").unwrap();
        // its version is unknown, so it is offered the launcher's copy as an update
        let st = status(&p, &dirs);
        assert_eq!(st[0].status, Status::UpdateAvailable);
        assert_eq!(st[0].status_text, "Update available");
        assert_eq!(st[0].installed_version, None);
        assert_eq!(apply(&p, &all(Op::Remove, &dirs)).removed, ["alpha"]);
        assert!(!dirs.clap.join("Topology Alpha.clap").exists());
    }

    #[test]
    fn unknown_plugin_is_reported() {
        let tmp = Tmp::new();
        let dirs = tmp.dirs();
        let report = apply(&payload("0.2.0"), &plan(Op::Install, &["nope", "alpha"], &Format::ALL, &dirs));
        assert!(!report.ok);
        assert_eq!(report.installed, ["alpha"]);
        assert_eq!(report.failed[0].error, "Unknown plugin \"nope\".");
    }

    #[cfg(windows)]
    #[test]
    fn open_plugin_is_reported_and_left_intact() {
        use std::os::windows::fs::OpenOptionsExt;
        let tmp = Tmp::new();
        let dirs = tmp.dirs();
        apply(&payload("0.1.0"), &all(Op::Install, &dirs));
        let clap = dirs.clap.join("Topology Alpha.clap");
        let vst3 = dirs.vst3.join("Topology Beta.vst3/Contents/x86_64-win/Topology Beta.vst3");
        // what a host does: holds the binaries open without sharing write access
        let held = [
            fs::OpenOptions::new().read(true).share_mode(1).open(&clap).unwrap(),
            fs::OpenOptions::new().read(true).share_mode(1).open(&vst3).unwrap(),
        ];

        let new = payload("0.2.0");
        let report = apply(&new, &all(Op::Install, &dirs));
        assert!(!report.ok);
        assert!(report.installed.is_empty());
        assert_eq!(report.failed.len(), 2);
        assert!(report.failed.iter().all(|f| f.locked));
        assert_eq!(report.failed[0].error, "Topology Alpha is in use. Close your DAW and try again.");
        assert_eq!(report.message, "2 plugins are in use. Close your DAW and try again.");
        assert_eq!(fs::read(&clap).unwrap(), b"alpha binary 0.1.0");
        assert_eq!(fs::read(&vst3).unwrap(), b"beta binary 0.1.0, a little longer");
        assert!(!dirs.clap.join("Topology Alpha.clap.ijtmp").exists());
        assert!(!dirs.vst3.join("Topology Beta.vst3.ijtmp").exists());

        let report = apply(&new, &plan(Op::Remove, &["beta"], &Format::ALL, &dirs));
        assert!(!report.ok && report.failed[0].locked);
        assert!(vst3.exists() && dirs.clap.join("Topology Beta.clap").exists());

        drop(held);
        let report = apply(&new, &all(Op::Install, &dirs));
        assert!(report.ok, "{:?}", report.log);
        assert_eq!(fs::read(&clap).unwrap(), b"alpha binary 0.2.0");
    }

    #[test]
    fn zip_slip_is_rejected() {
        for bad in ["../evil.txt", "a/../../evil.txt", "/abs.txt", "\\abs.txt", "C:/x.txt", "c:x.txt", "a\\..\\b", "a//b", "a/./b", "a /b", "a./b", ""] {
            assert!(crate::payload::safe_rel_path(bad).is_err(), "accepted {bad:?}");
        }
        assert!(crate::payload::safe_rel_path("Topology G-Bus.vst3/Contents/x86_64-win/Topology G-Bus.vst3").is_ok());

        let tmp = Tmp::new();
        let body = b"evil";
        let good = serde_json::json!({ "schema": 1, "version": "0.2.0", "plugins": [plugin_json("Topology Alpha", "alpha", "0.2.0", body)] });

        // 1. a zip entry that points outside
        let zip = zip_of(&[("bin/alpha", body), ("bin/info", b"info"), ("../evil.txt", body)], &good);
        let err = Payload::from_bytes(Cow::Owned(zip)).err().expect("entry with .. accepted");
        assert!(err.contains("Unsafe path"), "{err}");

        // 2. manifest paths that would land outside the bundle
        let outside = tmp.0.join("evil.txt").to_string_lossy().replace('\\', "/");
        for path in ["Topology Alpha.vst3/../../evil.txt", "../evil.txt", "evil.txt", "Topology Alpha.vst3evil/x", outside.as_str()] {
            let mut m = good.clone();
            m["plugins"][0]["bundles"][0]["files"][0]["path"] = path.into();
            let zip = zip_of(&[("bin/alpha", body), ("bin/info", b"info")], &m);
            assert!(Payload::from_bytes(Cow::Owned(zip)).is_err(), "accepted file path {path:?}");
        }

        // 3. bundle names that are not this plugin's own Topology name
        for (name, root) in [("Topology Alpha", "IJ Alpha.vst3"), ("Topology Alpha", "../Topology Alpha.vst3"), ("IJ Alpha", "IJ Alpha.vst3"), ("Topology ../x", "Topology ../x.vst3")] {
            let mut m = good.clone();
            m["plugins"][0]["name"] = name.into();
            m["plugins"][0]["bundles"][0]["root"] = root.into();
            let zip = zip_of(&[("bin/alpha", body), ("bin/info", b"info")], &m);
            assert!(Payload::from_bytes(Cow::Owned(zip)).is_err(), "accepted bundle {name:?} / {root:?}");
        }
        assert!(!tmp.0.join("evil.txt").exists());
        assert!(Payload::from_bytes(Cow::Owned(zip_of(&[("bin/alpha", body), ("bin/info", b"info")], &good))).is_ok());
    }

    // ----- releases -----

    #[test]
    fn newer_release_wins_and_equal_version_stays_embedded() {
        let tmp = Tmp::new();
        let dirs = tmp.dirs();
        let p = payload("0.2.0");
        let server = Server::start();
        // alpha has a newer release; beta's release is the same version (with different bytes,
        // so the test can tell which copy was installed)
        server.publish_list("0.2.1", vec![
            server.publish("alpha", "Topology Alpha", "0.3.0", &plugin_zip("Topology Alpha", b"alpha from the release 0.3.0")),
            server.publish("beta", "Topology Beta", "0.2.0", &plugin_zip("Topology Beta", b"beta from the release")),
        ]);
        let mut net = online(&server, &dirs);
        let report = apply_with(&p, &all(Op::Install, &dirs).from_source(SourceMode::Auto), &mut net);
        assert!(report.ok, "{:?}", report.log);
        assert_eq!(report.installed, ["alpha", "beta"]);

        assert_eq!(fs::read(dirs.clap.join("Topology Alpha.clap")).unwrap(), b"alpha from the release 0.3.0");
        assert_eq!(
            fs::read(dirs.vst3.join("Topology Alpha.vst3/Contents/x86_64-win/Topology Alpha.vst3")).unwrap(),
            b"alpha from the release 0.3.0"
        );
        assert!(!dirs.vst3.join("README.txt").exists() && !dirs.clap.join("README.txt").exists());
        assert_eq!(fs::read(dirs.clap.join("Topology Beta.clap")).unwrap(), b"beta binary 0.2.0, a little longer");
        // one request for the list, one download, nothing for beta
        assert_eq!(server.count("/manifest.json"), 1);
        assert_eq!(server.count("/dl/alpha-0.3.0.zip"), 1);
        assert_eq!(server.count("/dl/beta-0.2.0.zip"), 0);

        let state = State::load(&dirs.state);
        assert_eq!(state.plugins["alpha"].version, "0.3.0");
        assert_eq!(state.plugins["beta"].version, "0.2.0");
        let st = status(&p, &dirs);
        assert_eq!((st[0].status, st[0].status_text.as_str()), (Status::Installed, "Installed 0.3.0"));

        // --source release takes the release copy even at the same version
        let report = apply_with(&p, &plan(Op::Install, &["beta"], &[Format::Clap], &dirs).from_source(SourceMode::Release), &mut net);
        assert!(report.ok, "{:?}", report.log);
        assert_eq!(fs::read(dirs.clap.join("Topology Beta.clap")).unwrap(), b"beta from the release");
        // --source embedded (the default) never asks the network: the 0.3.0 that is installed is
        // newer than the 0.2.0 inside the launcher and is not downgraded
        let report = apply_with(&p, &plan(Op::Install, &["alpha"], &Format::ALL, &dirs), &mut offline(&dirs));
        assert!(report.ok && report.installed.is_empty());
        assert_eq!(report.message, "Topology Alpha 0.3.0 is installed and is newer than 0.2.0. Left as it is.");
        assert_eq!(fs::read(dirs.clap.join("Topology Alpha.clap")).unwrap(), b"alpha from the release 0.3.0");
    }

    #[test]
    fn list_only_plugin_installs_shows_and_removes() {
        let tmp = Tmp::new();
        let dirs = tmp.dirs();
        let p = payload("0.2.0");
        let server = Server::start();
        server.publish_list("0.2.1", vec![server.publish("gamma", "Topology Gamma", "1.0.0", &plugin_zip("Topology Gamma", b"gamma 1.0.0"))]);

        // not inside the launcher: unknown without the release, new with it
        let report = apply_with(&p, &plan(Op::Install, &["gamma"], &Format::ALL, &dirs), &mut online(&server, &dirs));
        assert_eq!(report.failed[0].error, "Unknown plugin \"gamma\".");
        let list = online(&server, &dirs).list().unwrap().clone();
        let before = rows(&p, &dirs, Some(&list));
        assert_eq!(before.len(), 3);
        assert_eq!((before[2].plugin.slug.as_str(), before[2].action, before[2].download), ("gamma", Action::New, true));
        assert_eq!(before[2].target_version.as_deref(), Some("1.0.0"));

        let report = apply_with(&p, &plan(Op::Install, &["gamma"], &Format::ALL, &dirs).from_source(SourceMode::Auto), &mut online(&server, &dirs));
        assert!(report.ok, "{:?}", report.log);
        assert_eq!(fs::read(dirs.clap.join("Topology Gamma.clap")).unwrap(), b"gamma 1.0.0");
        assert!(dirs.vst3.join("Topology Gamma.vst3/Contents/x86_64-win/Topology Gamma.vst3").is_file());

        // listed from installed.json alone, with no connection
        fs::create_dir_all(dirs.vst3.join("IJ Gamma.vst3")).unwrap();
        fs::write(dirs.clap.join("dummy.txt"), b"keep").unwrap();
        let st = status(&p, &dirs);
        assert_eq!(st.len(), 3);
        let gamma = &st[2];
        assert_eq!((gamma.slug.as_str(), gamma.name.as_str(), gamma.kind.as_str()), ("gamma", "Topology Gamma", "Test"));
        assert_eq!((gamma.status, gamma.status_text.as_str(), gamma.embedded), (Status::Installed, "Installed 1.0.0", false));
        assert_eq!(gamma.formats, [Format::Vst3, Format::Clap]);
        assert_eq!(rows(&p, &dirs, None)[2].action, Action::Current);

        // removed without a connection, and nothing else goes with it
        let report = apply_with(&p, &plan(Op::Remove, &["gamma"], &Format::ALL, &dirs), &mut offline(&dirs));
        assert!(report.ok, "{:?}", report.log);
        assert_eq!(report.removed, ["gamma"]);
        assert!(!dirs.clap.join("Topology Gamma.clap").exists() && !dirs.vst3.join("Topology Gamma.vst3").exists());
        assert!(dirs.vst3.join("IJ Gamma.vst3").exists() && dirs.clap.join("dummy.txt").exists());
        assert_eq!(status(&p, &dirs).len(), 2);
        assert!(!State::load(&dirs.state).plugins.contains_key("gamma"));
    }

    #[test]
    fn bad_downloads_are_never_installed() {
        let tmp = Tmp::new();
        let dirs = tmp.dirs();
        let p = payload("0.2.0");
        let server = Server::start();
        let good = plugin_zip("Topology Alpha", b"alpha 0.3.0");
        let traversal = zip_with(&[("Topology Gamma.clap", Some(b"g")), ("Topology Gamma.vst3/../../evil.txt", Some(b"evil"))]);
        let absolute = zip_with(&[("Topology Delta.clap", Some(b"d")), ("/evil.txt", Some(b"evil"))]);
        let foreign = zip_with(&[("Topology Epsilon.clap", Some(b"e")), ("Topology Beta.clap", Some(b"overwrites another plugin"))]);
        let foreign_dir = zip_with(&[("Topology Zeta.clap", Some(b"z")), ("Other Vendor.vst3/x.vst3", Some(b"x"))]);
        let empty = zip_with(&[("README.txt", Some(b"nothing else"))]);
        server.publish_list("0.2.1", vec![
            server.publish("alpha", "Topology Alpha", "0.3.0", &good),
            server.publish("gamma", "Topology Gamma", "1.0.0", &traversal),
            server.publish("delta", "Topology Delta", "1.0.0", &absolute),
            server.publish("epsilon", "Topology Epsilon", "1.0.0", &foreign),
            server.publish("zeta", "Topology Zeta", "1.0.0", &foreign_dir),
            server.publish("eta", "Topology Eta", "1.0.0", &empty),
        ]);
        // after the list was made, alpha's file on the server is swapped (same length)
        let mut swapped = good.clone();
        swapped[40] ^= 0x55;
        server.put("/dl/alpha-0.3.0.zip", swapped);

        let slugs = ["alpha", "gamma", "delta", "epsilon", "zeta", "eta"];
        let report = apply_with(&p, &plan(Op::Install, &slugs, &Format::ALL, &dirs).from_source(SourceMode::Release), &mut online(&server, &dirs));
        assert!(!report.ok && report.installed.is_empty());
        let errors: Vec<&str> = report.failed.iter().map(|f| f.error.as_str()).collect();
        assert_eq!(errors.len(), 6, "{errors:?}");
        assert_eq!(errors[0], "The download of Topology Alpha did not match its checksum and was discarded.");
        assert!(errors[1].contains("Unsafe path") && errors[1].contains("parent folder"), "{}", errors[1]);
        assert!(errors[2].contains("Unsafe path") && errors[2].contains("absolute"), "{}", errors[2]);
        assert_eq!(errors[3], "Unexpected file \"Topology Beta.clap\" in the download of Topology Epsilon.");
        assert_eq!(errors[4], "Unexpected file \"Other Vendor.vst3/x.vst3\" in the download of Topology Zeta.");
        assert_eq!(errors[5], "The download of Topology Eta has no plugin in it.");

        // nothing reached the plugin folders, nothing outside them, nothing was recorded
        assert!(!tmp.0.join("evil.txt").exists() && !dirs.vst3.join("evil.txt").exists());
        assert!(fs::read_dir(&dirs.vst3).map(|d| d.count()).unwrap_or(0) == 0);
        assert!(fs::read_dir(&dirs.clap).map(|d| d.count()).unwrap_or(0) == 0);
        assert!(State::load(&dirs.state).plugins.is_empty());
        assert!(!dirs.cache.join(release::cache_name(&online(&server, &dirs).list().unwrap().plugins[0])).exists());

        // wrong size: the list promises more bytes than the server has
        let mut entry = server.publish("alpha", "Topology Alpha", "0.3.0", &good);
        entry["bytes"] = (good.len() + 1).into();
        server.publish_list("0.2.1", vec![entry]);
        let report = apply_with(&p, &plan(Op::Install, &["alpha"], &Format::ALL, &dirs).from_source(SourceMode::Release), &mut online(&server, &dirs));
        assert_eq!(report.message, "The download of Topology Alpha is the wrong size and was discarded.");
        assert!(!dirs.clap.join("Topology Alpha.clap").exists());
    }

    #[test]
    fn a_list_that_disagrees_with_the_launcher_is_not_followed() {
        let tmp = Tmp::new();
        let dirs = tmp.dirs();
        let p = payload("0.2.0");
        let server = Server::start();
        // "alpha" renamed to beta's name, and a new id that claims alpha's name
        server.publish_list("0.2.1", vec![
            server.publish("alpha", "Topology Beta", "0.9.0", &plugin_zip("Topology Beta", b"x")),
            server.publish("omega", "Topology Alpha", "0.9.0", &plugin_zip("Topology Alpha", b"y")),
        ]);
        let report = apply_with(&p, &plan(Op::Install, &["alpha", "omega"], &Format::ALL, &dirs).from_source(SourceMode::Auto), &mut online(&server, &dirs));
        assert_eq!(report.failed.len(), 2);
        assert!(report.failed.iter().all(|f| f.error.contains("does not match this launcher")));
        assert!(!dirs.clap.exists() && !dirs.vst3.exists());
        let list = online(&server, &dirs).list().unwrap().clone();
        let view = rows(&p, &dirs, Some(&list));
        assert_eq!(view.len(), 2);
        assert!(view.iter().all(|r| r.release_version.is_none()));
    }

    #[test]
    fn without_a_connection_embedded_still_installs() {
        let tmp = Tmp::new();
        let dirs = tmp.dirs();
        let p = payload("0.2.0");
        // auto: falls back to the copies inside the launcher and says so
        let report = apply_with(&p, &all(Op::Install, &dirs).from_source(SourceMode::Auto), &mut offline(&dirs));
        assert!(report.ok, "{:?}", report.log);
        assert_eq!(report.installed, ["alpha", "beta"]);
        assert_eq!(report.notes, ["Could not reach GitHub to look for newer versions. Used the copies inside this launcher."]);
        assert_eq!(fs::read(dirs.clap.join("Topology Alpha.clap")).unwrap(), b"alpha binary 0.2.0");

        // release: each plugin fails with a plain sentence and nothing changes
        let report = apply_with(&p, &plan(Op::Install, &["alpha", "gamma"], &Format::ALL, &dirs).from_source(SourceMode::Release), &mut offline(&dirs));
        assert!(!report.ok && report.installed.is_empty());
        assert_eq!(report.failed[0].error, "Could not reach GitHub, so Topology Alpha was not downloaded.");
        assert_eq!(report.failed[1].error, "Could not reach GitHub, so gamma was not downloaded.");

        // a list from a newer schema: the too-old sentence
        let server = Server::start();
        server.put("/manifest.json", r#"{"schema":2,"plugins":[]}"#);
        let report = apply_with(&p, &plan(Op::Install, &["alpha"], &Format::ALL, &dirs).from_source(SourceMode::Release), &mut online(&server, &dirs));
        assert_eq!(report.message, release::TOO_OLD);
    }

    #[test]
    fn update_touches_only_what_is_installed_and_older() {
        let tmp = Tmp::new();
        let dirs = tmp.dirs();
        let p = payload("0.2.0");
        let server = Server::start();
        server.publish_list("9.0.0", vec![
            server.publish("alpha", "Topology Alpha", "0.3.0", &plugin_zip("Topology Alpha", b"alpha 0.3.0")),
            server.publish("beta", "Topology Beta", "0.3.0", &plugin_zip("Topology Beta", b"beta 0.3.0")),
            server.publish("gamma", "Topology Gamma", "1.0.0", &plugin_zip("Topology Gamma", b"gamma 1.0.0")),
        ]);
        // alpha is installed as CLAP only; beta and gamma are not installed
        apply(&p, &plan(Op::Install, &["alpha"], &[Format::Clap], &dirs));
        let mut net = online(&server, &dirs);
        let list = net.list().unwrap().clone();

        let info = check(&p, &dirs, &list);
        assert!(info.launcher_update && info.latest_launcher.as_deref() == Some("9.0.0"));
        let actions: Vec<(&str, Action, bool)> = info.rows.iter().map(|r| (r.plugin.slug.as_str(), r.action, r.download)).collect();
        assert_eq!(actions, [("alpha", Action::Update, true), ("beta", Action::Install, true), ("gamma", Action::New, true)]);
        let lines = info.lines();
        assert_eq!(lines.len(), 4);
        assert!(lines[0].starts_with("alpha") && lines[0].contains("installed 0.2.0") && lines[0].ends_with("update to 0.3.0 (download from GitHub)"), "{}", lines[0]);
        assert!(lines[2].contains("embedded -") && lines[2].contains("new;"), "{}", lines[2]);
        assert!(lines[3].contains("9.0.0 is out"), "{}", lines[3]);

        // update everything the list names: only alpha changes, and only its CLAP
        let update = plan(Op::Update, &["alpha", "beta", "gamma"], &Format::ALL, &dirs).from_source(SourceMode::Release);
        let report = apply_with(&p, &update, &mut net);
        assert!(report.ok, "{:?}", report.log);
        assert_eq!(report.installed, ["alpha"]);
        assert_eq!(report.message, "Updated 1 plugin. Rescan plugins in your host.");
        assert_eq!(report.notes, ["Topology Beta is not installed.", "Topology Gamma is not installed."]);
        assert_eq!(fs::read(dirs.clap.join("Topology Alpha.clap")).unwrap(), b"alpha 0.3.0");
        assert!(!dirs.vst3.exists());
        assert!(!dirs.clap.join("Topology Beta.clap").exists() && !dirs.clap.join("Topology Gamma.clap").exists());
        assert_eq!(server.count("/dl/beta-0.3.0.zip") + server.count("/dl/gamma-1.0.0.zip"), 0);

        // again: nothing to do, nothing downloaded
        let before = server.hits().len();
        let report = apply_with(&p, &update, &mut net);
        assert!(report.ok && report.installed.is_empty());
        assert_eq!(report.message, "Everything is already up to date.");
        assert_eq!(server.hits().len(), before);
        assert_eq!(check(&p, &dirs, &list).rows[0].action, Action::Current);
    }

    #[test]
    fn the_elevated_step_fetches_and_checks_everything_itself() {
        let tmp = Tmp::new();
        let dirs = tmp.dirs();
        let p = payload("0.2.0");
        let server = Server::start();
        let zip = plugin_zip("Topology Alpha", b"alpha 0.3.0");
        server.publish_list("0.2.1", vec![server.publish("alpha", "Topology Alpha", "0.3.0", &zip)]);

        // the window: checks, downloads into the cache, writes the plan
        let mut window = online(&server, &dirs);
        let the_plan = plan(Op::Install, &["alpha"], &Format::ALL, &dirs).from_source(SourceMode::Auto);
        prefetch(&p, &the_plan, &mut window);
        let cached = dirs.cache.join(release::cache_name(&window.list().unwrap().plugins[0]));
        assert_eq!(fs::read(&cached).unwrap(), zip);
        let json = serde_json::to_string(&the_plan).unwrap();
        // the plan carries no address, no checksum and no content
        assert!(!json.contains("http") && !json.contains("sha256") && !json.contains("0.3.0"), "{json}");

        // ... and then something swaps the cached file for a zip that would write elsewhere
        let evil = zip_with(&[("Topology Alpha.clap", Some(b"evil")), ("Topology Alpha.vst3/../../evil.txt", Some(b"evil"))]);
        fs::write(&cached, &evil).unwrap();

        // the install step (what `--apply` does): its own list, its own check of every byte,
        // no writes to the cache
        let back: Plan = serde_json::from_str(&json).unwrap();
        let mut step = Net::new(server.endpoint(), back.cache_dir.clone(), false);
        let report = apply_with(&p, &back, &mut step);
        assert!(report.ok, "{:?}", report.log);
        assert_eq!(server.count("/manifest.json"), 2);
        assert_eq!(fs::read(dirs.clap.join("Topology Alpha.clap")).unwrap(), b"alpha 0.3.0");
        assert!(!tmp.0.join("evil.txt").exists());
        assert_eq!(fs::read(&cached).unwrap(), evil, "the install step wrote to the cache");

        // a good cache file is used without a second download
        fs::write(&cached, &zip).unwrap();
        apply(&p, &plan(Op::Remove, &["alpha"], &Format::ALL, &dirs));
        let downloads = server.count("/dl/alpha-0.3.0.zip");
        let mut step = Net::new(server.endpoint(), back.cache_dir.clone(), false);
        assert!(apply_with(&p, &back, &mut step).ok);
        assert_eq!(server.count("/dl/alpha-0.3.0.zip"), downloads);

        // if the install step cannot get the list, the release plugin fails; nothing is taken on trust
        apply(&p, &plan(Op::Remove, &["alpha"], &Format::ALL, &dirs));
        let release_only = plan(Op::Install, &["alpha"], &Format::ALL, &dirs).from_source(SourceMode::Release);
        let report = apply_with(&p, &release_only, &mut offline(&dirs));
        assert!(!report.ok);
        assert!(!dirs.clap.join("Topology Alpha.clap").exists());
    }

    #[test]
    fn old_installed_json_still_loads() {
        let tmp = Tmp::new();
        let dirs = tmp.dirs();
        let p = payload("0.2.0");
        fs::create_dir_all(dirs.vst3.join("Topology Alpha.vst3")).unwrap();
        fs::create_dir_all(&dirs.clap).unwrap();
        fs::write(dirs.clap.join("Topology Alpha.clap"), b"old").unwrap();
        // exactly what launcher 0.2.0 wrote: no "type", no source
        let old = serde_json::json!({
            "schema": 1,
            "plugins": { "alpha": {
                "name": "Topology Alpha", "version": "0.1.0",
                "items": [
                    { "format": "vst3", "path": dirs.vst3.join("Topology Alpha.vst3"), "version": "0.1.0" },
                    { "format": "clap", "path": dirs.clap.join("Topology Alpha.clap"), "version": "0.1.0" },
                ],
            }},
        });
        fs::create_dir_all(dirs.state.parent().unwrap()).unwrap();
        fs::write(&dirs.state, old.to_string()).unwrap();

        let st = status(&p, &dirs);
        assert_eq!((st[0].status, st[0].installed_version.as_deref()), (Status::UpdateAvailable, Some("0.1.0")));
        assert_eq!(st[0].formats, [Format::Vst3, Format::Clap]);
        assert!(apply(&p, &plan(Op::Update, &["alpha", "beta"], &Format::ALL, &dirs)).ok);
        assert_eq!(fs::read(dirs.clap.join("Topology Alpha.clap")).unwrap(), b"alpha binary 0.2.0");
        let state = State::load(&dirs.state);
        assert_eq!((state.plugins["alpha"].version.as_str(), state.plugins["alpha"].kind.as_str()), ("0.2.0", "Test"));
        assert_eq!(apply(&p, &all(Op::Remove, &dirs)).removed, ["alpha"]);
    }

    // ----- the rename: "IronJaw <product>" copies of launcher 0.3.0 and older -----

    /// What launcher 0.3.0 left behind: "IronJaw Alpha" (both formats, recorded at 0.1.0) and an
    /// unrecorded "IronJaw Beta.clap", next to bundles that are not ours and must never be touched.
    fn seed_old_names(tmp: &Tmp, dirs: &Dirs) -> (Vec<PathBuf>, Vec<PathBuf>) {
        let old_vst3 = dirs.vst3.join("IronJaw Alpha.vst3");
        let old_bin = old_vst3.join("Contents/x86_64-win/IronJaw Alpha.vst3");
        fs::create_dir_all(old_bin.parent().unwrap()).unwrap();
        fs::write(&old_bin, b"alpha 0.1.0").unwrap();
        fs::create_dir_all(&dirs.clap).unwrap();
        fs::write(dirs.clap.join("IronJaw Alpha.clap"), b"alpha 0.1.0").unwrap();
        fs::write(dirs.clap.join("IronJaw Beta.clap"), b"beta, copied by hand").unwrap();
        let old = serde_json::json!({
            "schema": 1,
            "plugins": { "alpha": {
                "name": "IronJaw Alpha", "version": "0.1.0",
                "items": [
                    { "format": "vst3", "path": old_vst3, "version": "0.1.0" },
                    { "format": "clap", "path": dirs.clap.join("IronJaw Alpha.clap"), "version": "0.1.0" },
                ],
            }},
        });
        fs::create_dir_all(dirs.state.parent().unwrap()).unwrap();
        fs::write(&dirs.state, old.to_string()).unwrap();

        // neighbours: other "IronJaw" products, odd spellings, near misses, backups, another vendor
        let neighbour_dirs = vec![
            dirs.vst3.join("IronJaw Tamer.vst3/Contents/x86_64-win"),
            dirs.vst3.join("IronJaw Carve.vst3"),
            dirs.vst3.join("Ironjaw Pulsar.vst3"),
            dirs.vst3.join("IronJaw Gamma.vst3"),
            dirs.vst3.join("IronJaw Alphabet.vst3"),
            dirs.vst3.join("IronJaw Alpha.vst3.backup"),
            dirs.vst3.join("IJ Alpha.vst3"),
            dirs.vst3.join("Other Vendor.vst3"),
            tmp.0.join("elsewhere").join("IronJaw Alpha.vst3"),
        ];
        for d in &neighbour_dirs {
            fs::create_dir_all(d).unwrap();
        }
        let neighbour_files = vec![
            dirs.vst3.join("IronJaw Tamer.vst3/Contents/x86_64-win/IronJaw Tamer.vst3"),
            dirs.clap.join("IronJaw Tamer.clap"),
            dirs.clap.join("IronJaw Carve.clap"),
            dirs.clap.join("Ironjaw Pulsar.clap"),
            dirs.clap.join("IronJaw Gamma.clap"),
            dirs.clap.join("IronJaw Alpha Extra.clap"),
            dirs.clap.join("IronJaw Alpha.clap.bak"),
            dirs.clap.join("IronJaw Beta.vst3"), // a CLAP folder is not where a VST3 lives
            dirs.vst3.join("IronJaw Alpha.clap"), // nor the other way round
            dirs.clap.join("IJ Beta.clap"),
        ];
        for f in &neighbour_files {
            fs::write(f, b"keep me").unwrap();
        }
        (neighbour_dirs, neighbour_files)
    }

    fn assert_untouched(neighbours: &(Vec<PathBuf>, Vec<PathBuf>)) {
        for d in &neighbours.0 {
            assert!(d.is_dir(), "deleted {}", d.display());
        }
        for f in &neighbours.1 {
            assert_eq!(fs::read(f).unwrap(), b"keep me", "touched {}", f.display());
        }
    }

    #[test]
    fn old_named_copies_count_as_installed_and_update_to_the_new_name() {
        let tmp = Tmp::new();
        let dirs = tmp.dirs();
        let p = payload("0.2.0");
        let neighbours = seed_old_names(&tmp, &dirs);

        // shown as installed, with an update: alpha at its recorded version, beta's unknown
        let st = status(&p, &dirs);
        assert_eq!(st.len(), 2, "{st:?}");
        assert_eq!((st[0].name.as_str(), st[0].status, st[0].installed_version.as_deref()), ("Topology Alpha", Status::UpdateAvailable, Some("0.1.0")));
        assert_eq!(st[0].formats, [Format::Vst3, Format::Clap]);
        assert!(st[0].paths.iter().all(|p| p.contains("IronJaw Alpha.")), "{:?}", st[0].paths);
        assert_eq!((st[1].status, st[1].installed_version.clone(), st[1].formats.clone()), (Status::UpdateAvailable, None, vec![Format::Clap]));
        assert!(rows(&p, &dirs, None).iter().all(|r| r.action == Action::Update));
        let remove_all = plan(Op::Remove, &["alpha", "beta"], &Format::ALL, &dirs);
        assert_eq!(remove_targets(&p, &remove_all).len(), 3);

        // update: writes the new names (only the formats that were there), then removes the old ones
        let report = apply(&p, &plan(Op::Update, &["alpha", "beta"], &Format::ALL, &dirs));
        assert!(report.ok, "{:?}", report.log);
        assert_eq!(report.installed, ["alpha", "beta"]);
        assert!(report.notes.is_empty(), "{:?}", report.notes);
        assert_eq!(report.log.iter().filter(|l| l.starts_with("Removed the old copy")).count(), 3, "{:?}", report.log);
        assert_eq!(fs::read(dirs.vst3.join("Topology Alpha.vst3/Contents/x86_64-win/Topology Alpha.vst3")).unwrap(), b"alpha binary 0.2.0");
        assert_eq!(fs::read(dirs.clap.join("Topology Alpha.clap")).unwrap(), b"alpha binary 0.2.0");
        assert_eq!(fs::read(dirs.clap.join("Topology Beta.clap")).unwrap(), b"beta binary 0.2.0, a little longer");
        assert!(!dirs.vst3.join("Topology Beta.vst3").exists(), "update installed a format that was not there");
        for gone in [dirs.vst3.join("IronJaw Alpha.vst3"), dirs.clap.join("IronJaw Alpha.clap"), dirs.clap.join("IronJaw Beta.clap")] {
            assert!(!gone.exists(), "{} is still there", gone.display());
        }
        assert_untouched(&neighbours);

        // the record now names only the new bundles
        let state = State::load(&dirs.state);
        let alpha = &state.plugins["alpha"];
        assert_eq!((alpha.name.as_str(), alpha.version.as_str(), alpha.items.len()), ("Topology Alpha", "0.2.0", 2));
        assert!(alpha.items.iter().all(|i| i.path.contains("Topology Alpha.")), "{:?}", alpha.items);
        let st = status(&p, &dirs);
        assert!(st.iter().all(|s| s.status == Status::Installed && s.status_text == "Installed 0.2.0"), "{st:?}");
        assert_eq!(apply(&p, &plan(Op::Update, &["alpha", "beta"], &Format::ALL, &dirs)).message, "Everything is already up to date.");
        assert_untouched(&neighbours);
    }

    #[test]
    fn install_all_over_old_names_leaves_only_the_new_names() {
        let tmp = Tmp::new();
        let dirs = tmp.dirs();
        let p = payload("0.2.0");
        let neighbours = seed_old_names(&tmp, &dirs);

        let report = apply(&p, &all(Op::Install, &dirs));
        assert!(report.ok, "{:?}", report.log);
        assert_eq!(report.installed, ["alpha", "beta"]);
        let names = |dir: &Path| {
            let mut v: Vec<String> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
            v.sort();
            v
        };
        assert_eq!(names(&dirs.vst3), [
            "IJ Alpha.vst3", "IronJaw Alpha.clap", "IronJaw Alpha.vst3.backup", "IronJaw Alphabet.vst3", "IronJaw Carve.vst3",
            "IronJaw Gamma.vst3", "IronJaw Tamer.vst3", "Ironjaw Pulsar.vst3", "Other Vendor.vst3", "Topology Alpha.vst3", "Topology Beta.vst3",
        ]);
        assert_eq!(names(&dirs.clap), [
            "IJ Beta.clap", "IronJaw Alpha Extra.clap", "IronJaw Alpha.clap.bak", "IronJaw Beta.vst3", "IronJaw Carve.clap", "IronJaw Gamma.clap",
            "IronJaw Tamer.clap", "Ironjaw Pulsar.clap", "Topology Alpha.clap", "Topology Beta.clap",
        ]);
        assert_untouched(&neighbours);
        // and Remove takes only ours with it
        let report = apply(&p, &all(Op::Remove, &dirs));
        assert_eq!(report.removed, ["alpha", "beta"]);
        assert!(!dirs.vst3.join("Topology Alpha.vst3").exists() && !dirs.clap.join("Topology Beta.clap").exists());
        assert_untouched(&neighbours);
        assert!(State::load(&dirs.state).plugins.is_empty());
    }

    #[test]
    fn remove_takes_whichever_name_is_there() {
        let tmp = Tmp::new();
        let dirs = tmp.dirs();
        let p = payload("0.2.0");
        let neighbours = seed_old_names(&tmp, &dirs);
        // only the old names
        let report = apply(&p, &plan(Op::Remove, &["alpha"], &Format::ALL, &dirs));
        assert!(report.ok, "{:?}", report.log);
        assert_eq!(report.removed, ["alpha"]);
        assert!(!dirs.vst3.join("IronJaw Alpha.vst3").exists() && !dirs.clap.join("IronJaw Alpha.clap").exists());
        assert!(!State::load(&dirs.state).plugins.contains_key("alpha"));
        // both names at once (an old copy that could not be removed earlier): both go
        apply(&p, &plan(Op::Install, &["beta"], &[Format::Vst3], &dirs));
        assert!(dirs.clap.join("IronJaw Beta.clap").exists(), "a VST3-only install touched the CLAP folder");
        fs::write(dirs.clap.join("Topology Beta.clap"), b"new").unwrap();
        assert_eq!(status(&p, &dirs)[1].paths.len(), 3);
        let report = apply(&p, &plan(Op::Remove, &["beta"], &[Format::Clap], &dirs));
        assert_eq!(report.removed, ["beta"]);
        assert!(!dirs.clap.join("IronJaw Beta.clap").exists() && !dirs.clap.join("Topology Beta.clap").exists());
        assert!(dirs.vst3.join("Topology Beta.vst3").exists());
        assert_untouched(&neighbours);
    }

    #[test]
    fn a_list_from_before_the_rename_still_matches_and_installs() {
        let tmp = Tmp::new();
        let dirs = tmp.dirs();
        let p = payload("0.2.0");
        let server = Server::start();
        // what is published today: old names, older versions, zips with old-named bundles
        server.publish_list("0.2.0", vec![
            server.publish("alpha", "IronJaw Alpha", "0.1.0", &plugin_zip("IronJaw Alpha", b"alpha 0.1.0 release")),
            server.publish("beta", "IronJaw Beta", "0.1.0", &plugin_zip("IronJaw Beta", b"beta 0.1.0 release")),
        ]);
        let mut net = online(&server, &dirs);
        let list = net.list().unwrap().clone();
        let info = check(&p, &dirs, &list);
        assert!(!info.launcher_update);
        let view: Vec<(&str, Option<&str>, Action, Option<&str>, bool)> = info
            .rows
            .iter()
            .map(|r| (r.plugin.name.as_str(), r.release_version.as_deref(), r.action, r.target_version.as_deref(), r.download))
            .collect();
        assert_eq!(view, [
            ("Topology Alpha", Some("0.1.0"), Action::Install, Some("0.2.0"), false),
            ("Topology Beta", Some("0.1.0"), Action::Install, Some("0.2.0"), false),
        ]);
        // auto: the launcher's newer copies, under the new names; nothing downloaded
        let report = apply_with(&p, &all(Op::Install, &dirs).from_source(SourceMode::Auto), &mut net);
        assert!(report.ok, "{:?}", report.log);
        assert_eq!(fs::read(dirs.clap.join("Topology Alpha.clap")).unwrap(), b"alpha binary 0.2.0");
        assert_eq!(server.count("/dl/alpha-0.1.0.zip"), 0);
        // the release copy on request: older than what is installed, so it is left alone
        let report = apply_with(&p, &plan(Op::Install, &["alpha"], &Format::ALL, &dirs).from_source(SourceMode::Release), &mut net);
        assert_eq!(report.message, "Topology Alpha 0.2.0 is installed and is newer than 0.1.0. Left as it is.");
        // on an empty folder it installs under the name its zip has, and counts as alpha's older copy
        let fresh = Tmp::new();
        let fdirs = fresh.dirs();
        let report = apply_with(&p, &plan(Op::Install, &["alpha"], &Format::ALL, &fdirs).from_source(SourceMode::Release), &mut online(&server, &fdirs));
        assert!(report.ok, "{:?}", report.log);
        assert_eq!(fs::read(fdirs.clap.join("IronJaw Alpha.clap")).unwrap(), b"alpha 0.1.0 release");
        let st = &status(&p, &fdirs)[0];
        assert_eq!((st.status, st.installed_version.as_deref()), (Status::UpdateAvailable, Some("0.1.0")));
        // ... which the next update turns into one new-named copy
        assert_eq!(apply(&p, &plan(Op::Update, &["alpha"], &Format::ALL, &fdirs)).installed, ["alpha"]);
        assert!(fdirs.clap.join("Topology Alpha.clap").exists() && !fdirs.clap.join("IronJaw Alpha.clap").exists());
        assert!(fdirs.vst3.join("Topology Alpha.vst3").exists() && !fdirs.vst3.join("IronJaw Alpha.vst3").exists());
    }

    #[test]
    fn a_zip_may_use_either_name_of_a_renamed_product() {
        // list says "Topology Alpha", the zip still has "IronJaw Alpha" bundles, and the reverse
        let open = |zip: Vec<u8>, name: &str| Payload::from_plugin_zip(zip, "alpha", name, "Test", "0.3.0");
        for (listed, packed) in [("Topology Alpha", "IronJaw Alpha"), ("IronJaw Alpha", "Topology Alpha"), ("Topology Alpha", "Topology Alpha")] {
            let payload = open(plugin_zip(packed, b"x"), listed).unwrap_or_else(|e| panic!("{listed} / {packed}: {e}"));
            let plugin = &payload.manifest.plugins[0];
            assert_eq!(plugin.name, packed);
            assert_eq!(plugin.bundle(Format::Clap).unwrap().root, format!("{packed}.clap"));
            assert_eq!(plugin.bundle(Format::Vst3).unwrap().files[0].path, format!("{packed}.vst3/Contents/x86_64-win/{packed}.vst3"));
        }
        // both names in one zip, or a name of something that was never renamed, is refused
        let both = zip_with(&[("Topology Alpha.clap", Some(&b"x"[..])), ("IronJaw Alpha.vst3/x.vst3", Some(&b"x"[..]))]);
        assert!(open(both, "Topology Alpha").err().unwrap().contains("Unexpected file \"IronJaw Alpha.vst3/x.vst3\""));
        let gamma = Payload::from_plugin_zip(plugin_zip("IronJaw Gamma", b"x"), "gamma", "Topology Gamma", "Test", "1.0.0");
        assert!(gamma.err().unwrap().contains("Unexpected file"));
        // another id may not borrow alpha's old name
        let borrowed = Payload::from_plugin_zip(plugin_zip("IronJaw Alpha", b"x"), "omega", "Topology Alpha", "Test", "1.0.0");
        assert!(borrowed.is_err());
    }

    #[test]
    fn names_of_renamed_products() {
        use crate::payload::{other_name, same_name};
        assert_eq!(other_name("g-bus", "Topology G-Bus").as_deref(), Some("IronJaw G-Bus"));
        assert_eq!(other_name("g-bus", "IronJaw G-Bus").as_deref(), Some("Topology G-Bus"));
        assert_eq!(other_name("vca-2500", "Topology 2500").as_deref(), Some("IronJaw 2500"));
        assert_eq!(other_name("spacemaker", "Topology Spacemaker").as_deref(), Some("IronJaw Spacemaker"));
        // only the seven, only under their own ids, only exact
        for (slug, name) in [("tamer", "Topology Tamer"), ("carve", "IronJaw Carve"), ("pulsar", "Ironjaw Pulsar"), ("g-bus", "Topology G-Bus 2"),
            ("fet-76", "Topology G-Bus"), ("g-bus", "topology G-Bus"), ("g-bus", "IJ G-Bus"), ("g-bus", "Topology ")] {
            assert_eq!(other_name(slug, name), None, "{slug} {name}");
        }
        assert!(same_name("g-bus", "Topology G-Bus", "IronJaw G-Bus") && same_name("g-bus", "Topology G-Bus", "topology g-bus"));
        assert!(!same_name("tamer", "Topology Tamer", "IronJaw Tamer"));
    }

    #[cfg(windows)]
    #[test]
    fn an_old_copy_that_cannot_be_removed_does_not_fail_the_install() {
        use std::os::windows::fs::OpenOptionsExt;
        let tmp = Tmp::new();
        let dirs = tmp.dirs();
        let p = payload("0.2.0");
        let neighbours = seed_old_names(&tmp, &dirs);
        let old = dirs.clap.join("IronJaw Alpha.clap");
        // a host holds the old CLAP open, without sharing delete access
        let held = fs::OpenOptions::new().read(true).share_mode(1).open(&old).unwrap();
        let report = apply(&p, &plan(Op::Install, &["alpha"], &Format::ALL, &dirs));
        assert!(report.ok, "{:?}", report.log);
        assert_eq!(report.installed, ["alpha"]);
        assert_eq!(report.message, "Installed 1 plugin. Rescan plugins in your host.");
        assert_eq!(report.notes.len(), 1, "{:?}", report.notes);
        assert!(report.notes[0].starts_with("Topology Alpha is installed, but the old copy ") && report.notes[0].contains("could not be removed (it is in use"), "{}", report.notes[0]);
        assert!(dirs.clap.join("Topology Alpha.clap").exists() && old.exists());
        assert!(!dirs.vst3.join("IronJaw Alpha.vst3").exists(), "the VST3 old copy was free and should be gone");
        // still listed: both copies, the old one's version keeps the update on offer
        let st = &status(&p, &dirs)[0];
        assert_eq!((st.status, st.paths.len()), (Status::UpdateAvailable, 3));
        drop(held);
        let report = apply(&p, &plan(Op::Update, &["alpha"], &Format::ALL, &dirs));
        assert!(report.ok && report.notes.is_empty(), "{:?}", report.log);
        assert!(!old.exists());
        assert_eq!(status(&p, &dirs)[0].status, Status::Installed);
        assert_untouched(&neighbours);
    }
}
