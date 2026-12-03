//! Install, remove and status. No UI and no elevation in here: everything works on the folders it
//! is given, so the tests and the headless CLI can run it against temp folders.
//!
//! Safety rules (see the tests at the bottom):
//! - only names from the payload manifest are ever created, replaced or deleted
//!   ("IronJaw <name>.vst3" / ".clap", plus this launcher's own "<bundle>.ijtmp" / ".ijold");
//! - a path recorded in installed.json is deleted only if its file name is that plugin's bundle
//!   name, so a damaged or edited marker cannot point the launcher at anything else;
//! - a bundle that is open in a host is detected before anything is changed.
use crate::payload::{Bundle, Format, Payload, Plugin};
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
}

/// Folder overrides from the command line (`--vst3-dir` ...); each wins over the environment.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Overrides {
    pub vst3: Option<PathBuf>,
    pub clap: Option<PathBuf>,
    pub state: Option<PathBuf>,
}

impl Dirs {
    /// The real system folders, unless `IJ_LAUNCHER_VST3_DIR` / `IJ_LAUNCHER_CLAP_DIR` /
    /// `IJ_LAUNCHER_STATE` or the command line point somewhere else (tests, screenshots).
    pub fn resolve(over: &Overrides) -> Dirs {
        let env_path = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
        // CommonProgramW6432 is the 64-bit folder even when asked from a 32-bit process
        let common = env_path("CommonProgramW6432")
            .or_else(|| env_path("CommonProgramFiles"))
            .unwrap_or_else(|| PathBuf::from(r"C:\Program Files\Common Files"));
        let program_data = env_path("ProgramData").unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
        Dirs {
            vst3: over.vst3.clone().or_else(|| env_path("IJ_LAUNCHER_VST3_DIR")).unwrap_or_else(|| common.join("VST3")),
            clap: over.clap.clone().or_else(|| env_path("IJ_LAUNCHER_CLAP_DIR")).unwrap_or_else(|| common.join("CLAP")),
            state: over
                .state
                .clone()
                .or_else(|| env_path("IJ_LAUNCHER_STATE"))
                .unwrap_or_else(|| program_data.join("IronJaw").join("installed.json")),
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

impl State {
    /// A missing or unreadable marker is the same as "nothing recorded".
    pub fn load(path: &Path) -> State {
        fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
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
    Remove,
    List,
}

/// One unit of work. This is also the file handed to the elevated copy (`--apply plan.json`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Plan {
    pub op: Op,
    pub slugs: Vec<String>,
    pub formats: Vec<Format>,
    pub vst3_dir: PathBuf,
    pub clap_dir: PathBuf,
    pub state_file: PathBuf,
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
        }
    }
    pub fn dirs(&self) -> Dirs {
        Dirs { vst3: self.vst3_dir.clone(), clap: self.clap_dir.clone(), state: self.state_file.clone() }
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
    pub installed: Vec<String>,
    pub removed: Vec<String>,
    pub failed: Vec<Failure>,
    pub log: Vec<String>,
    pub version: String,
    pub vst3_dir: String,
    pub clap_dir: String,
    pub state_file: String,
    pub plugins: Vec<PluginStatus>,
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
            log: vec![],
            version: env!("CARGO_PKG_VERSION").into(),
            vst3_dir: String::new(),
            clap_dir: String::new(),
            state_file: String::new(),
            plugins: vec![],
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
    pub status: Status,
    /// "Not installed" / "Installed 0.2.0" / "Update available"
    pub status_text: String,
    /// version in this launcher
    pub available_version: String,
    /// lowest version found on disk; none when the bundle is there but was not installed by this launcher
    pub installed_version: Option<String>,
    pub formats: Vec<Format>,
    pub paths: Vec<String>,
}

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn same_path(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().replace('/', "\\").eq_ignore_ascii_case(&b.to_string_lossy().replace('/', "\\"))
}

/// true when `a` is an older version than `b` ("0.1.9" < "0.2.0"); unparsable versions differ = older.
pub fn version_lt(a: &str, b: &str) -> bool {
    fn nums(v: &str) -> Option<Vec<u64>> {
        v.trim().trim_start_matches('v').split('.').map(|p| p.parse().ok()).collect()
    }
    match (nums(a), nums(b)) {
        (Some(mut x), Some(mut y)) => {
            let n = x.len().max(y.len());
            x.resize(n, 0);
            y.resize(n, 0);
            x < y
        }
        _ => a != b,
    }
}

/// Recorded paths of this plugin that are safe to act on: the file name must be the plugin's own
/// bundle name for that format. Anything else in the marker is ignored.
fn recorded_items<'a>(plugin: &Plugin, state: &'a State) -> Vec<&'a Item> {
    let Some(rec) = state.plugins.get(&plugin.slug) else { return vec![] };
    rec.items
        .iter()
        .filter(|item| {
            let name = Path::new(&item.path).file_name().map(|n| n.to_string_lossy().into_owned());
            match (plugin.bundle(item.format), name) {
                (Some(bundle), Some(name)) => name.eq_ignore_ascii_case(&bundle.root),
                _ => false,
            }
        })
        .collect()
}

/// What is on disk for one plugin: (format, path, recorded version).
fn found_on_disk(plugin: &Plugin, dirs: &Dirs, state: &State) -> Vec<(Format, PathBuf, Option<String>)> {
    let mut found: Vec<(Format, PathBuf, Option<String>)> = Vec::new();
    for item in recorded_items(plugin, state) {
        let path = PathBuf::from(&item.path);
        if exists(&path) && !found.iter().any(|(_, p, _)| same_path(p, &path)) {
            found.push((item.format, path, Some(item.version.clone())));
        }
    }
    for bundle in &plugin.bundles {
        let path = dirs.dir(bundle.format).join(&bundle.root);
        if exists(&path) && !found.iter().any(|(_, p, _)| same_path(p, &path)) {
            found.push((bundle.format, path, None));
        }
    }
    found
}

pub fn status(payload: &Payload, dirs: &Dirs) -> Vec<PluginStatus> {
    let state = State::load(&dirs.state);
    payload
        .manifest
        .plugins
        .iter()
        .map(|plugin| {
            let found = found_on_disk(plugin, dirs, &state);
            let mut lowest: Option<String> = None;
            for version in found.iter().filter_map(|(_, _, v)| v.as_ref()) {
                if lowest.as_ref().is_none_or(|low| version_lt(version, low)) {
                    lowest = Some(version.clone());
                }
            }
            let status = if found.is_empty() {
                Status::NotInstalled
            } else if lowest.as_ref().is_some_and(|v| version_lt(v, &plugin.version)) {
                Status::UpdateAvailable
            } else {
                Status::Installed
            };
            let status_text = match (status, &lowest) {
                (Status::NotInstalled, _) => "Not installed".to_string(),
                (Status::UpdateAvailable, _) => "Update available".to_string(),
                (Status::Installed, Some(v)) => format!("Installed {v}"),
                (Status::Installed, None) => "Installed".to_string(),
            };
            let mut formats: Vec<Format> = Vec::new();
            for format in Format::ALL {
                if found.iter().any(|(f, _, _)| *f == format) {
                    formats.push(format);
                }
            }
            PluginStatus {
                slug: plugin.slug.clone(),
                name: plugin.name.clone(),
                kind: plugin.kind.clone(),
                status,
                status_text,
                available_version: plugin.version.clone(),
                installed_version: lowest,
                formats,
                paths: found.iter().map(|(_, p, _)| p.to_string_lossy().into_owned()).collect(),
            }
        })
        .collect()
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
/// extracted next to the target under a temp name and renamed into place.
fn install_bundle(payload: &Payload, bundle: &Bundle, dir: &Path) -> Result<PathBuf, Fail> {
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
            let written = payload.extract(&file.entry, &mut out).map_err(|e| classify(e, dir, &out_path))?;
            if written != file.size {
                return Err(Fail::Other(format!("{} is {written} bytes, expected {}", file.path, file.size)));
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

struct Work<'a> {
    payload: &'a Payload,
    dirs: Dirs,
    state: State,
    formats: Vec<Format>,
    /// installed.json needs writing
    dirty: bool,
    installed: Vec<String>,
    removed: Vec<String>,
    failed: Vec<Failure>,
    log: Vec<String>,
}

impl Work<'_> {
    fn fail(&mut self, plugin: &Plugin, fail: Fail) {
        let error = fail.text(&plugin.name);
        self.log.push(error.clone());
        self.failed.push(Failure {
            slug: plugin.slug.clone(),
            name: plugin.name.clone(),
            error,
            locked: matches!(fail, Fail::Locked),
        });
    }

    fn install(&mut self, plugin: &Plugin) {
        let mut done: Vec<(Format, PathBuf)> = Vec::new();
        // look at every format first, so a plugin that is open in a host is not half updated
        let mut failure = self.formats.iter().find_map(|format| {
            let dir = self.dirs.dir(*format);
            check_not_in_use(&dir.join(&plugin.bundle(*format)?.root), dir).err()
        });
        for format in self.formats.clone() {
            if failure.is_some() {
                break;
            }
            let Some(bundle) = plugin.bundle(format) else { continue };
            match install_bundle(self.payload, bundle, self.dirs.dir(format)) {
                Ok(path) => done.push((format, path)),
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
            Some(e) => self.fail(plugin, e),
            None if done.is_empty() => {
                self.log.push(format!("{}: nothing to install for {}", plugin.name, format_names(&self.formats)))
            }
            None => {
                let formats: Vec<Format> = done.iter().map(|(f, _)| *f).collect();
                self.log.push(format!("Installed {} {} ({})", plugin.name, plugin.version, format_names(&formats)));
                self.installed.push(plugin.slug.clone());
            }
        }
    }

    fn remove(&mut self, plugin: &Plugin) {
        // recorded by this launcher, or named exactly like this plugin's bundle in the format folder
        let mut targets: Vec<(PathBuf, PathBuf)> = Vec::new(); // (path, its folder)
        let mut add = |path: PathBuf| {
            if exists(&path) && !targets.iter().any(|(p, _)| same_path(p, &path)) {
                let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
                targets.push((path, dir));
            }
        };
        for item in recorded_items(plugin, &self.state) {
            if self.formats.contains(&item.format) {
                add(PathBuf::from(&item.path));
            }
        }
        for bundle in &plugin.bundles {
            if self.formats.contains(&bundle.format) {
                add(self.dirs.dir(bundle.format).join(&bundle.root));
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
        // forget whatever is no longer on disk
        if let Some(rec) = self.state.plugins.get_mut(&plugin.slug) {
            let before = rec.items.len();
            rec.items.retain(|item| exists(Path::new(&item.path)));
            self.dirty |= rec.items.len() != before;
            if rec.items.is_empty() {
                self.state.plugins.remove(&plugin.slug);
            }
        }
        match result {
            Err(e) => self.fail(plugin, e),
            Ok(()) if removed_any => {
                self.log.push(format!("Removed {}", plugin.name));
                self.removed.push(plugin.slug.clone());
            }
            Ok(()) => self.log.push(format!("{} is not installed", plugin.name)),
        }
    }
}

/// Paths a remove plan would delete (used to decide whether elevation is needed at all).
pub fn remove_targets(payload: &Payload, plan: &Plan) -> Vec<PathBuf> {
    let dirs = plan.dirs();
    let state = State::load(&dirs.state);
    let mut out = Vec::new();
    for slug in &plan.slugs {
        let Some(plugin) = payload.plugin(slug) else { continue };
        for (format, path, _) in found_on_disk(plugin, &dirs, &state) {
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
        Op::List => false,
        Op::Install => {
            plan.formats.iter().any(|f| !writable(plan.dirs().dir(*f))) || !writable(&plan.state_file)
        }
        Op::Remove => {
            let targets = remove_targets(payload, plan);
            !targets.is_empty()
                && (targets.iter().any(|p| !writable(p.parent().unwrap_or(p))) || !writable(&plan.state_file))
        }
    }
}

/// Run a plan against its folders and describe the outcome.
pub fn apply(payload: &Payload, plan: &Plan) -> Report {
    let dirs = plan.dirs();
    let mut formats = plan.formats.clone();
    formats.dedup();
    let mut work = Work {
        payload,
        state: State::load(&dirs.state),
        dirs: dirs.clone(),
        formats,
        dirty: false,
        installed: vec![],
        removed: vec![],
        failed: vec![],
        log: vec![],
    };

    if plan.op != Op::List {
        let mut done: Vec<&str> = Vec::new();
        for slug in &plan.slugs {
            if done.contains(&slug.as_str()) {
                continue;
            }
            done.push(slug);
            match payload.plugin(slug) {
                Some(plugin) if plan.op == Op::Install => work.install(plugin),
                Some(plugin) => work.remove(plugin),
                None => {
                    let error = format!("Unknown plugin \"{slug}\".");
                    work.log.push(error.clone());
                    work.failed.push(Failure { slug: slug.clone(), name: slug.clone(), error, locked: false });
                }
            }
        }
        if work.dirty {
            if let Err(e) = work.state.save(&dirs.state) {
                let error = format!("Could not write {} ({e}).", dirs.state.display());
                work.log.push(error.clone());
                work.failed.push(Failure { slug: String::new(), name: "installed.json".into(), error, locked: false });
            }
        }
    }

    let message = summary(plan.op, &work);
    Report {
        ok: work.failed.is_empty(),
        op: plan.op,
        message,
        installed: work.installed,
        removed: work.removed,
        failed: work.failed,
        log: work.log,
        version: payload.manifest.version.clone(),
        vst3_dir: dirs.vst3.to_string_lossy().into_owned(),
        clap_dir: dirs.clap.to_string_lossy().into_owned(),
        state_file: dirs.state.to_string_lossy().into_owned(),
        plugins: status(payload, &dirs),
    }
}

fn summary(op: Op, work: &Work) -> String {
    let (done, verb, tail) = match op {
        Op::List => return format!("{} in this launcher.", plural(work.payload.manifest.plugins.len())),
        Op::Install => (work.installed.len(), "Installed", " Rescan plugins in your host."),
        Op::Remove => (work.removed.len(), "Removed", ""),
    };
    let Some(first) = work.failed.first() else {
        return match (op, done) {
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
            Dirs { vst3: self.0.join("VST3"), clap: self.0.join("CLAP"), state: self.0.join("state").join("installed.json") }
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

    /// Two small plugins, "IronJaw Alpha" (alpha) and "IronJaw Beta" (beta).
    pub fn payload(version: &str) -> Payload {
        let a = format!("alpha binary {version}");
        let b = format!("beta binary {version}, a little longer");
        let manifest = serde_json::json!({ "schema": 1, "version": version, "plugins": [
            plugin_json("IronJaw Alpha", "alpha", version, a.as_bytes()),
            plugin_json("IronJaw Beta", "beta", version, b.as_bytes()),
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

    #[test]
    fn install_writes_bundles_and_marker() {
        let tmp = Tmp::new();
        let dirs = tmp.dirs();
        let p = payload("0.2.0");
        let report = apply(&p, &all(Op::Install, &dirs));
        assert!(report.ok, "{:?}", report.log);
        assert_eq!(report.message, "Installed 2 plugins. Rescan plugins in your host.");
        assert_eq!(report.installed, ["alpha", "beta"]);

        let vst3 = dirs.vst3.join("IronJaw Alpha.vst3/Contents/x86_64-win/IronJaw Alpha.vst3");
        assert_eq!(fs::read(&vst3).unwrap(), b"alpha binary 0.2.0");
        assert_eq!(fs::read(dirs.vst3.join("IronJaw Alpha.vst3/Contents/Resources/info.txt")).unwrap(), b"info");
        assert_eq!(fs::read(dirs.clap.join("IronJaw Beta.clap")).unwrap(), b"beta binary 0.2.0, a little longer");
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
        assert_eq!(alpha.items.len(), 2);
        assert_eq!(PathBuf::from(&alpha.items[0].path), dirs.vst3.join("IronJaw Alpha.vst3"));
        assert_eq!(PathBuf::from(&alpha.items[1].path), dirs.clap.join("IronJaw Alpha.clap"));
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
        assert_eq!(fs::read(dirs.clap.join("IronJaw Alpha.clap")).unwrap(), b"alpha binary 0.2.0");
    }

    #[test]
    fn version_order() {
        assert!(version_lt("0.1.9", "0.2.0"));
        assert!(version_lt("0.2", "0.2.1"));
        assert!(version_lt("0.9.0", "0.10.0"));
        assert!(!version_lt("0.2.0", "0.2.0"));
        assert!(!version_lt("0.3.0", "0.2.0"));
        assert!(version_lt("unknown", "0.2.0"));
    }

    #[test]
    fn remove_leaves_everything_else_alone() {
        let tmp = Tmp::new();
        let dirs = tmp.dirs();
        let p = payload("0.2.0");
        apply(&p, &all(Op::Install, &dirs));

        // things that are not ours: the older "IJ" builds, another vendor, an IronJaw plugin this
        // launcher does not know, loose files
        let keep_dirs = [
            dirs.vst3.join("IJ Alpha.vst3/Contents/x86_64-win"),
            dirs.vst3.join("Other Vendor.vst3"),
            dirs.vst3.join("IronJaw Gamma.vst3"),
            dirs.vst3.join("IronJaw Alpha.vst3.backup"),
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
            dirs.clap.join("IronJaw Alpha.clap.bak"),
        ];
        for f in &keep_files {
            fs::write(f, b"keep me").unwrap();
        }

        // installing again over the top does not disturb them either
        assert!(apply(&p, &all(Op::Install, &dirs)).ok);
        let report = apply(&p, &all(Op::Remove, &dirs));
        assert!(report.ok, "{:?}", report.log);
        assert_eq!(report.removed, ["alpha", "beta"]);

        assert!(!dirs.vst3.join("IronJaw Alpha.vst3").exists());
        assert!(!dirs.vst3.join("IronJaw Beta.vst3").exists());
        assert!(!dirs.clap.join("IronJaw Alpha.clap").exists());
        assert!(!dirs.clap.join("IronJaw Beta.clap").exists());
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
        fs::write(&victim, b"x").unwrap();
        fs::create_dir_all(&victim_dir).unwrap();

        let mut state = State::load(&dirs.state);
        let rec = state.plugins.get_mut("alpha").unwrap();
        for path in [&victim, &victim_dir, &dirs.clap.join("IronJaw Beta.clap")] {
            rec.items.push(Item { format: Format::Vst3, path: path.to_string_lossy().into_owned(), version: "0.2.0".into() });
        }
        state.plugins.insert(
            "ghost".into(),
            Installed { name: "x".into(), version: "1".into(), items: vec![Item { format: Format::Clap, path: victim.to_string_lossy().into_owned(), version: "1".into() }] },
        );
        state.save(&dirs.state).unwrap();

        let report = apply(&p, &plan(Op::Remove, &["alpha", "ghost"], &Format::ALL, &dirs));
        assert_eq!(report.removed, ["alpha"]);
        assert!(victim.exists() && victim_dir.exists());
        // beta's bundle was listed under alpha with the wrong name for alpha: untouched
        assert!(dirs.clap.join("IronJaw Beta.clap").exists());
        assert!(!dirs.vst3.join("IronJaw Alpha.vst3").exists());
    }

    #[test]
    fn reinstall_replaces_the_whole_bundle() {
        let tmp = Tmp::new();
        let dirs = tmp.dirs();
        let p = payload("0.2.0");
        apply(&p, &all(Op::Install, &dirs));
        let bin = dirs.vst3.join("IronJaw Alpha.vst3/Contents/x86_64-win/IronJaw Alpha.vst3");
        let stray = dirs.vst3.join("IronJaw Alpha.vst3/Contents/stale.bin");
        fs::write(&bin, b"corrupted").unwrap();
        fs::write(&stray, b"old").unwrap();
        fs::write(dirs.clap.join("IronJaw Alpha.clap"), b"corrupted").unwrap();

        assert!(apply(&p, &plan(Op::Install, &["alpha"], &Format::ALL, &dirs)).ok);
        assert_eq!(fs::read(&bin).unwrap(), b"alpha binary 0.2.0");
        assert_eq!(fs::read(dirs.clap.join("IronJaw Alpha.clap")).unwrap(), b"alpha binary 0.2.0");
        assert!(!stray.exists());
        assert!(!dirs.vst3.join("IronJaw Alpha.vst3.ijold").exists());
        assert_eq!(State::load(&dirs.state).plugins["alpha"].items.len(), 2);
    }

    #[test]
    fn formats_are_respected() {
        let tmp = Tmp::new();
        let dirs = tmp.dirs();
        let p = payload("0.2.0");
        apply(&p, &plan(Op::Install, &["alpha"], &[Format::Clap], &dirs));
        assert!(dirs.clap.join("IronJaw Alpha.clap").exists());
        assert!(!dirs.vst3.exists());
        assert_eq!(status(&p, &dirs)[0].formats, [Format::Clap]);

        apply(&p, &plan(Op::Install, &["alpha"], &Format::ALL, &dirs));
        apply(&p, &plan(Op::Remove, &["alpha"], &[Format::Clap], &dirs));
        assert!(!dirs.clap.join("IronJaw Alpha.clap").exists());
        assert!(dirs.vst3.join("IronJaw Alpha.vst3").exists());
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
        fs::write(dirs.clap.join("IronJaw Alpha.clap"), b"copied by hand").unwrap();
        let st = status(&p, &dirs);
        assert_eq!(st[0].status, Status::Installed);
        assert_eq!(st[0].status_text, "Installed");
        assert_eq!(st[0].installed_version, None);
        assert_eq!(apply(&p, &all(Op::Remove, &dirs)).removed, ["alpha"]);
        assert!(!dirs.clap.join("IronJaw Alpha.clap").exists());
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
        let clap = dirs.clap.join("IronJaw Alpha.clap");
        let vst3 = dirs.vst3.join("IronJaw Beta.vst3/Contents/x86_64-win/IronJaw Beta.vst3");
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
        assert_eq!(report.failed[0].error, "IronJaw Alpha is in use. Close your DAW and try again.");
        assert_eq!(report.message, "2 plugins are in use. Close your DAW and try again.");
        assert_eq!(fs::read(&clap).unwrap(), b"alpha binary 0.1.0");
        assert_eq!(fs::read(&vst3).unwrap(), b"beta binary 0.1.0, a little longer");
        assert!(!dirs.clap.join("IronJaw Alpha.clap.ijtmp").exists());
        assert!(!dirs.vst3.join("IronJaw Beta.vst3.ijtmp").exists());

        let report = apply(&new, &plan(Op::Remove, &["beta"], &Format::ALL, &dirs));
        assert!(!report.ok && report.failed[0].locked);
        assert!(vst3.exists() && dirs.clap.join("IronJaw Beta.clap").exists());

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
        assert!(crate::payload::safe_rel_path("IronJaw G-Bus.vst3/Contents/x86_64-win/IronJaw G-Bus.vst3").is_ok());

        let tmp = Tmp::new();
        let body = b"evil";
        let good = serde_json::json!({ "schema": 1, "version": "0.2.0", "plugins": [plugin_json("IronJaw Alpha", "alpha", "0.2.0", body)] });

        // 1. a zip entry that points outside
        let zip = zip_of(&[("bin/alpha", body), ("bin/info", b"info"), ("../evil.txt", body)], &good);
        let err = Payload::from_bytes(Cow::Owned(zip)).err().expect("entry with .. accepted");
        assert!(err.contains("Unsafe path"), "{err}");

        // 2. manifest paths that would land outside the bundle
        let outside = tmp.0.join("evil.txt").to_string_lossy().replace('\\', "/");
        for path in ["IronJaw Alpha.vst3/../../evil.txt", "../evil.txt", "evil.txt", "IronJaw Alpha.vst3evil/x", outside.as_str()] {
            let mut m = good.clone();
            m["plugins"][0]["bundles"][0]["files"][0]["path"] = path.into();
            let zip = zip_of(&[("bin/alpha", body), ("bin/info", b"info")], &m);
            assert!(Payload::from_bytes(Cow::Owned(zip)).is_err(), "accepted file path {path:?}");
        }

        // 3. bundle names that are not this plugin's own IronJaw name
        for (name, root) in [("IronJaw Alpha", "IJ Alpha.vst3"), ("IronJaw Alpha", "../IronJaw Alpha.vst3"), ("IJ Alpha", "IJ Alpha.vst3"), ("IronJaw ../x", "IronJaw ../x.vst3")] {
            let mut m = good.clone();
            m["plugins"][0]["name"] = name.into();
            m["plugins"][0]["bundles"][0]["root"] = root.into();
            let zip = zip_of(&[("bin/alpha", body), ("bin/info", b"info")], &m);
            assert!(Payload::from_bytes(Cow::Owned(zip)).is_err(), "accepted bundle {name:?} / {root:?}");
        }
        assert!(!tmp.0.join("evil.txt").exists());
        assert!(Payload::from_bytes(Cow::Owned(zip_of(&[("bin/alpha", body), ("bin/info", b"info")], &good))).is_ok());
    }
}
