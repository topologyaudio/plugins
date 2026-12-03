//! Command line. With an action flag the launcher runs headless (no window, no elevation prompt)
//! and writes a JSON report; without one it opens the window. Unknown flags are ignored.
//!
//!   --install-all | --install <slug,...> | --remove <slug,...> | --remove-all | --list
//!   --check                      read the release list from GitHub; one line per plugin
//!   --update-all                 check, then update every installed plugin the release has newer
//!   --source auto|embedded|release   for --install-all / --install (default embedded: no network)
//!   --apply <plan.json>          run a plan written by the window (the elevated step)
//!   --vst3-dir <dir>  --clap-dir <dir>  --state-file <path>  --cache-dir <dir>  --formats vst3,clap
//!   --result <path>              where the JSON report goes (the release exe has no console)
//!   --license-status             what this computer knows about the account and licence (no network)
//!   --sign-out                   remove the per-user session and licence files
//!   --license-file <path>  --session-file <path>   point those two files elsewhere (tests)
//!
//! A `devtools` build (never released) also has --sign-in and --renew, which run the account
//! flow against a local test server with a stand-in for the browser.
//!
//! Nothing here can change where the release list or the downloads come from.
use crate::{
    account, elevate,
    ops::{self, Dirs, Op, Overrides, Plan, Report, SourceMode},
    payload::{Format, Payload},
    release::{self, Endpoint, Net},
};
use std::path::PathBuf;

#[derive(Debug, PartialEq)]
pub enum Action {
    InstallAll,
    Install(Vec<String>),
    Remove(Vec<String>),
    RemoveAll,
    List,
    Check,
    UpdateAll,
    Apply(PathBuf),
    LicenseStatus,
    SignOut,
    #[cfg(feature = "devtools")]
    SignIn,
    #[cfg(feature = "devtools")]
    Renew,
}

#[derive(Debug, PartialEq)]
pub struct Cmd {
    pub action: Action,
    pub over: Overrides,
    pub formats: Vec<Format>,
    pub source: SourceMode,
    pub result: Option<PathBuf>,
}

#[derive(Debug, PartialEq)]
pub enum Mode {
    /// open the window (folder overrides still apply)
    Gui(Overrides),
    Headless(Cmd),
    /// an action was asked for but the arguments make no sense
    Usage { error: String, result: Option<PathBuf> },
}

fn list(value: &str) -> Vec<String> {
    value.split(',').map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()).collect()
}

pub fn parse(args: &[String]) -> Mode {
    let mut actions: Vec<Action> = Vec::new();
    let mut over = Overrides::default();
    let mut formats: Option<Vec<Format>> = None;
    let mut source: Option<SourceMode> = None;
    let mut result = None;
    let mut errors: Vec<String> = Vec::new();
    let mut action_seen = false;

    let mut i = 0;
    while i < args.len() {
        // both "--flag value" and "--flag=value"
        let (flag, inline) = match args[i].split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_string(), Some(v.to_string())),
            _ => (args[i].clone(), None),
        };
        i += 1;
        let takes_value = matches!(
            flag.as_str(),
            "--install"
                | "--remove"
                | "--apply"
                | "--vst3-dir"
                | "--clap-dir"
                | "--state-file"
                | "--cache-dir"
                | "--license-file"
                | "--session-file"
                | "--formats"
                | "--source"
                | "--result"
        );
        action_seen |= matches!(
            flag.as_str(),
            "--install-all"
                | "--remove-all"
                | "--list"
                | "--check"
                | "--update-all"
                | "--install"
                | "--remove"
                | "--apply"
                | "--license-status"
                | "--sign-out"
        ) || (cfg!(feature = "devtools") && matches!(flag.as_str(), "--sign-in" | "--renew"));
        let value = if !takes_value {
            None
        } else if inline.is_some() {
            inline
        } else if i < args.len() && !args[i].starts_with("--") {
            i += 1;
            Some(args[i - 1].clone())
        } else {
            errors.push(format!("{flag} needs a value"));
            continue;
        };
        match (flag.as_str(), value) {
            ("--install-all", _) => actions.push(Action::InstallAll),
            ("--remove-all", _) => actions.push(Action::RemoveAll),
            ("--list", _) => actions.push(Action::List),
            ("--check", _) => actions.push(Action::Check),
            ("--update-all", _) => actions.push(Action::UpdateAll),
            ("--license-status", _) => actions.push(Action::LicenseStatus),
            ("--sign-out", _) => actions.push(Action::SignOut),
            #[cfg(feature = "devtools")]
            ("--sign-in", _) => actions.push(Action::SignIn),
            #[cfg(feature = "devtools")]
            ("--renew", _) => actions.push(Action::Renew),
            ("--license-file", Some(v)) => over.license = Some(PathBuf::from(v)),
            ("--session-file", Some(v)) => over.session = Some(PathBuf::from(v)),
            ("--install", Some(v)) => actions.push(Action::Install(list(&v))),
            ("--remove", Some(v)) => actions.push(Action::Remove(list(&v))),
            ("--apply", Some(v)) => actions.push(Action::Apply(PathBuf::from(v))),
            ("--vst3-dir", Some(v)) => over.vst3 = Some(PathBuf::from(v)),
            ("--clap-dir", Some(v)) => over.clap = Some(PathBuf::from(v)),
            ("--state-file", Some(v)) => over.state = Some(PathBuf::from(v)),
            ("--cache-dir", Some(v)) => over.cache = Some(PathBuf::from(v)),
            ("--result", Some(v)) => result = Some(PathBuf::from(v)),
            ("--source", Some(v)) => match SourceMode::parse(&v) {
                Some(mode) => source = Some(mode),
                None => errors.push(format!("unknown source \"{v}\" (use auto, embedded, release)")),
            },
            ("--formats", Some(v)) => {
                let mut parsed = Vec::new();
                for name in list(&v) {
                    match Format::parse(&name) {
                        Some(f) if !parsed.contains(&f) => parsed.push(f),
                        Some(_) => {}
                        None => errors.push(format!("unknown format \"{name}\" (use vst3, clap)")),
                    }
                }
                if parsed.is_empty() {
                    errors.push("--formats needs vst3, clap or both".into());
                }
                formats = Some(parsed);
            }
            _ => {} // unknown flags and stray words are ignored
        }
    }

    if !action_seen {
        // nothing to do headless: open the window whatever else was on the command line
        return Mode::Gui(over);
    }
    if actions.len() > 1 {
        errors.push(
            "use one of --install-all, --install, --remove, --remove-all, --list, --check, --update-all, --apply, --license-status, --sign-out"
                .into(),
        );
    }
    if let Some(Action::Install(slugs) | Action::Remove(slugs)) = actions.first() {
        if slugs.is_empty() {
            errors.push("no plugins named".into());
        }
    }
    match actions.pop() {
        Some(action) if errors.is_empty() => Mode::Headless(Cmd {
            action,
            over,
            formats: formats.unwrap_or(Format::ALL.to_vec()),
            source: source.unwrap_or_default(),
            result,
        }),
        _ => Mode::Usage { error: errors.join("; "), result },
    }
}

/// Write the report to `--result` and print it: as JSON, or as plain lines for `--check`.
/// `new_only` is how `--apply` writes: the file is created, never written over (and no folders
/// are made for it), so a step that may be running elevated cannot be aimed at an existing file.
fn emit(report: &Report, result: Option<&PathBuf>, lines: bool, new_only: bool) -> i32 {
    use std::io::Write;
    let json = serde_json::to_string_pretty(report).unwrap_or_else(|_| "{}".into());
    let mut code = if report.ok { 0 } else { 1 };
    if let Some(path) = result {
        let written = if new_only {
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
                .and_then(|mut file| file.write_all(json.as_bytes()))
        } else {
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                let _ = std::fs::create_dir_all(parent);
            }
            std::fs::write(path, &json)
        };
        if written.is_err() {
            code = 1;
        }
    }
    // reaches a pipe or a debug console; a release build started from Explorer has neither
    let text = if lines { format!("{}\n{}", report.log.join("\n"), report.message) } else { json };
    let _ = writeln!(std::io::stdout(), "{}", text.trim_start());
    code
}

pub fn usage(error: &str, result: Option<&PathBuf>) -> i32 {
    emit(&Report::error(Op::List, format!("Bad arguments: {error}.")), result, false, false);
    2
}

/// Run one headless command; the return value is the process exit code (0 ok, 1 failed).
pub fn run(cmd: Cmd) -> i32 {
    // `--apply` is the step that may be running elevated. Elevated, it writes its report only to
    // a file name of the launcher's own kind; there is nowhere safe to say so if it is not.
    let applying = matches!(cmd.action, Action::Apply(_));
    if applying && cmd.result.as_ref().is_some_and(|path| !elevate::result_path_allowed(elevate::is_elevated(), path)) {
        return 3;
    }
    if let Some(code) = account_command(&cmd) {
        return code;
    }
    let payload = match Payload::embedded() {
        Ok(p) => p,
        Err(e) => return emit(&Report::error(Op::List, e), cmd.result.as_ref(), false, applying),
    };
    // (a plan carries its own folders; `--apply` takes none from the command line or environment)
    let dirs = if applying { elevate::system_dirs() } else { Dirs::resolve(&cmd.over) };
    // direct commands run as the user who started them and may fill the per-user cache
    let mut net = Net::new(Endpoint::resolve(), Some(dirs.cache.clone()), true);
    let report = execute(payload, cmd.action, cmd.formats, cmd.source, &dirs, &mut net);
    let lines = report.check.is_some() || report.op == Op::Check;
    emit(&report, cmd.result.as_ref(), lines, applying)
}

/// What `--license-status` and `--sign-out` answer: one sentence, and the details as data.
#[derive(Debug, serde::Serialize)]
pub struct AccountReport {
    pub ok: bool,
    pub message: String,
    pub account: account::Account,
}

/// `--license-status`: read the two per-user files and say what they mean. Nothing is sent anywhere.
pub fn license_status(files: &account::Files, keys: &ij_license::KeySet, now: u64) -> AccountReport {
    let account = account::Account::read(files, keys, now);
    AccountReport { ok: true, message: account.sentence(), account }
}

/// The account commands. None of them needs the payload or the plugin folders.
fn account_command(cmd: &Cmd) -> Option<i32> {
    let files = account::Files::resolve(&cmd.over);
    let keys = account::keys();
    let mut problem: Option<String> = None;
    match &cmd.action {
        Action::LicenseStatus => {}
        Action::SignOut => {
            problem = account::sign_out(&files, &keys, account::LOCK_WAIT).err().map(|p| p.text());
        }
        #[cfg(feature = "devtools")]
        Action::SignIn => {
            // test builds only: the "browser" is a stand-in that follows the redirects by itself
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let result = account::sign_in(&account::Server::resolve(), &files, &keys, &account::fake_browser, &cancel, std::time::Duration::from_secs(60));
            problem = result.err().map(|p| p.text());
        }
        #[cfg(feature = "devtools")]
        Action::Renew => problem = account::renew(&account::Server::resolve(), &files, &keys).err().map(|p| p.text()),
        _ => return None,
    }
    let mut report = license_status(&files, &keys, ij_license::now());
    if let Some(problem) = problem {
        report.ok = false;
        report.message = problem;
    }
    let json = serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".into());
    if let Some(path) = &cmd.result {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(path, &json);
    }
    use std::io::Write;
    let a = &report.account;
    let licence = match (a.license, a.until) {
        ("licensed", Some(until)) => format!("licensed until {} ({} days left)", ij_license::date_text(until), a.days_left.unwrap_or(0)),
        ("expired", Some(since)) => format!("expired on {}", ij_license::date_text(since)),
        ("invalid", _) => "a file is there, but this launcher cannot use it".to_string(),
        ("clock", _) => "issued after the time this computer shows (the clock is behind)".to_string(),
        _ => "none on this computer".to_string(),
    };
    let who = if a.signed_in { format!("signed in{}", if a.name.is_empty() { String::new() } else { format!(" as {}", a.name) }) } else { "not signed in".to_string() };
    let unlocked = if a.products.is_empty() { "none".to_string() } else { a.products.join(", ") };
    let _ = writeln!(std::io::stdout(), "licence: {licence}\nunlocked: {unlocked}\naccount: {who}\n{}", report.message);
    Some(if report.ok { 0 } else { 1 })
}

/// One command against the given folders and network side (the tests pass a local server).
pub fn execute(
    payload: &Payload,
    action: Action,
    formats: Vec<Format>,
    source: SourceMode,
    dirs: &Dirs,
    net: &mut Net,
) -> Report {
    let embedded = || payload.manifest.plugins.iter().map(|p| p.slug.clone()).collect::<Vec<_>>();
    match action {
        Action::Install(slugs) => {
            ops::apply_with(payload, &Plan::new(Op::Install, slugs, formats, dirs).from_source(source), net)
        }
        Action::InstallAll => {
            // with a release source, "all" includes plugins only the release has
            let mut slugs = embedded();
            if source != SourceMode::Embedded {
                match net.list() {
                    Ok(list) => {
                        for p in &list.plugins {
                            if !slugs.contains(&p.slug) {
                                slugs.push(p.slug.clone());
                            }
                        }
                    }
                    Err(e) if source == SourceMode::Release => return Report::error(Op::Install, e.message),
                    Err(_) => {}
                }
            }
            ops::apply_with(payload, &Plan::new(Op::Install, slugs, formats, dirs).from_source(source), net)
        }
        Action::RemoveAll => {
            // everything installed that the launcher knows: its own plugins and recorded release ones
            let slugs = ops::status(payload, dirs).into_iter().map(|p| p.slug).collect();
            ops::apply_with(payload, &Plan::new(Op::Remove, slugs, formats, dirs), net)
        }
        Action::Remove(slugs) => ops::apply_with(payload, &Plan::new(Op::Remove, slugs, formats, dirs), net),
        Action::List => ops::apply_with(payload, &Plan::new(Op::List, vec![], formats, dirs), net),
        Action::Check | Action::UpdateAll => {
            let list = match net.list() {
                Ok(list) => list.clone(),
                Err(e) => {
                    let mut report = Report::error(Op::Check, e.message.clone());
                    report.log.push(e.full());
                    return report;
                }
            };
            release::clean_cache(&dirs.cache, &list);
            let info = ops::check(payload, dirs, &list);
            if action == Action::Check {
                let mut report = ops::apply_with(payload, &Plan::new(Op::Check, vec![], formats, dirs), net);
                let updates = info.rows.iter().filter(|r| r.action == ops::Action::Update).count();
                let new = info.rows.iter().filter(|r| r.action == ops::Action::New).count();
                report.message = match (updates, new) {
                    (0, 0) => "Everything is up to date.".to_string(),
                    (u, 0) => format!("{u} update{} available.", if u == 1 { "" } else { "s" }),
                    (0, n) => format!("{n} new plugin{} available.", if n == 1 { "" } else { "s" }),
                    (u, n) => format!("{u} update{} and {n} new plugin{} available.", if u == 1 { "" } else { "s" }, if n == 1 { "" } else { "s" }),
                };
                report.log = info.lines();
                report.check = Some(info);
                return report;
            }
            // installed, and the release (not just this launcher) has something newer
            let slugs: Vec<String> = info
                .rows
                .iter()
                .filter(|r| r.action == ops::Action::Update && r.download)
                .map(|r| r.plugin.slug.clone())
                .collect();
            let plan = Plan::new(Op::Update, slugs, Format::ALL.to_vec(), dirs).from_source(SourceMode::Release);
            ops::apply_with(payload, &plan, net)
        }
        // the account commands are answered before this point (account_command)
        Action::LicenseStatus | Action::SignOut => Report::error(Op::List, "Not a plugin command."),
        #[cfg(feature = "devtools")]
        Action::SignIn | Action::Renew => Report::error(Op::List, "Not a plugin command."),
        Action::Apply(path) => {
            let plan = std::fs::read(&path)
                .map_err(|e| e.to_string())
                .and_then(|bytes| serde_json::from_slice::<Plan>(&bytes).map_err(|e| e.to_string()))
                .map_err(|e| format!("Cannot read the plan {} ({e}).", path.display()))
                // elevated: only the built-in folders, whatever the plan (or whoever edited it) says
                .and_then(|plan| elevate::vet_plan(elevate::is_elevated(), plan, &elevate::system_dirs()));
            match plan {
                // the install step: its own request to GitHub, the cache read but never written
                Ok(plan) => ops::apply(payload, &plan),
                Err(e) => Report::error(Op::List, e),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ops::tests::{payload, Tmp},
        release::tests::{plugin_zip, Server},
    };

    fn args(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn the_account_commands_parse_and_answer_without_a_network() {
        use crate::account::tests::{files, license, test_keys};
        let Mode::Headless(cmd) = parse(&args(&["--license-status", "--license-file", "l.json", "--session-file=s.json"])) else { panic!() };
        assert_eq!(cmd.action, Action::LicenseStatus);
        assert_eq!((cmd.over.license.clone(), cmd.over.session.clone()), (Some("l.json".into()), Some("s.json".into())));
        assert!(matches!(parse(&args(&["--sign-out"])), Mode::Headless(Cmd { action: Action::SignOut, .. })));
        assert!(matches!(parse(&args(&["--sign-out", "--license-status"])), Mode::Usage { .. }));
        // the file overrides alone open the window, like the folder overrides
        assert!(matches!(parse(&args(&["--license-file", "l.json"])), Mode::Gui(_)));
        // signing in from the command line exists only in test builds; elsewhere the flag means nothing
        #[cfg(not(feature = "devtools"))]
        assert!(matches!(parse(&args(&["--sign-in"])), Mode::Gui(_)));

        let tmp = Tmp::new();
        let files = files(&tmp);
        let now = ij_license::now();
        let status = license_status(&files, &test_keys(), now);
        assert_eq!((status.ok, status.account.signed_in, status.account.license), (true, false, "missing"));
        std::fs::create_dir_all(files.license.parent().unwrap()).unwrap();
        std::fs::write(&files.license, serde_json::json!({ "v": 2, "tokens": [license(now - 86_400, now + 20 * 86_400)] }).to_string()).unwrap();
        crate::account::tests::put_session(&files, "opaque", "Robin", true);
        let status = license_status(&files, &test_keys(), now);
        assert_eq!((status.account.signed_in, status.account.license, status.account.days_left), (true, "licensed", Some(20)));
        assert!(status.message.starts_with("Signed in as Robin. KeySlice and Pulsar unlocked until "), "{}", status.message);
        let json = serde_json::to_value(&status).unwrap();
        assert_eq!(json["account"]["license"], "licensed");
        assert_eq!(json["account"]["products"], serde_json::json!(["keyslice", "pulsar"]));
        assert!(!json.to_string().contains("opaque"), "the session itself is never printed");

        // the real entry point: --sign-out removes both files; status afterwards says so
        let over = Overrides { license: Some(files.license.clone()), session: Some(files.session.clone()), ..Default::default() };
        let cmd = |action| Cmd { action, over: over.clone(), formats: vec![], source: SourceMode::Embedded, result: Some(tmp.0.join("out.json")) };
        assert_eq!(account_command(&cmd(Action::SignOut)), Some(0));
        assert!(!files.any_exists());
        assert_eq!(account_command(&cmd(Action::LicenseStatus)), Some(0));
        let out: serde_json::Value = serde_json::from_slice(&std::fs::read(tmp.0.join("out.json")).unwrap()).unwrap();
        assert_eq!((out["account"]["signed_in"].as_bool(), out["account"]["license"].as_str()), (Some(false), Some("missing")));
        assert_eq!(account_command(&cmd(Action::List)), None, "plugin commands are not account commands");
    }

    #[test]
    fn no_action_opens_the_window() {
        assert_eq!(parse(&[]), Mode::Gui(Overrides::default()));
        // unknown flags, stray words and half-typed options must not stop the window opening
        assert_eq!(parse(&args(&["--bogus", "what", "-x", "--=", "--install-everything"])), Mode::Gui(Overrides::default()));
        assert_eq!(parse(&args(&["--vst3-dir"])), Mode::Gui(Overrides::default()));
        assert_eq!(parse(&args(&["--source", "release"])), Mode::Gui(Overrides::default()));
        let Mode::Gui(over) = parse(&args(&["--vst3-dir", "C:\\t\\v", "--clap-dir=C:\\t\\c", "--nope", "--cache-dir", "C:\\t\\k"])) else { panic!() };
        assert_eq!(over.vst3, Some(PathBuf::from("C:\\t\\v")));
        assert_eq!(over.clap, Some(PathBuf::from("C:\\t\\c")));
        assert_eq!(over.cache, Some(PathBuf::from("C:\\t\\k")));
    }

    #[test]
    fn actions_and_options() {
        let Mode::Headless(cmd) = parse(&args(&[
            "--install", "G-Bus, fet-76", "--formats", "clap", "--vst3-dir", "v", "--clap-dir", "c", "--state-file", "s.json",
            "--cache-dir", "k", "--result", "r.json", "--unknown-flag",
        ])) else { panic!() };
        assert_eq!(cmd.action, Action::Install(vec!["g-bus".into(), "fet-76".into()]));
        assert_eq!(cmd.formats, [Format::Clap]);
        // existing commands stay offline unless asked otherwise
        assert_eq!(cmd.source, SourceMode::Embedded);
        assert_eq!(
            cmd.over,
            Overrides { vst3: Some("v".into()), clap: Some("c".into()), state: Some("s.json".into()), cache: Some("k".into()), ..Default::default() }
        );
        assert_eq!(cmd.result, Some(PathBuf::from("r.json")));

        let Mode::Headless(cmd) = parse(&args(&["--remove-all"])) else { panic!() };
        assert_eq!((cmd.action, cmd.formats), (Action::RemoveAll, Format::ALL.to_vec()));
        assert!(matches!(parse(&args(&["--list", "--result=x.json"])), Mode::Headless(Cmd { action: Action::List, .. })));
        assert!(matches!(parse(&args(&["--apply", "p.json"])), Mode::Headless(Cmd { action: Action::Apply(_), .. })));
        assert!(matches!(parse(&args(&["--check"])), Mode::Headless(Cmd { action: Action::Check, source: SourceMode::Embedded, .. })));
        assert!(matches!(parse(&args(&["--update-all"])), Mode::Headless(Cmd { action: Action::UpdateAll, .. })));
        let Mode::Headless(cmd) = parse(&args(&["--install-all", "--source", "auto"])) else { panic!() };
        assert_eq!((cmd.action, cmd.source), (Action::InstallAll, SourceMode::Auto));
        let Mode::Headless(cmd) = parse(&args(&["--install", "spacemaker", "--source=release"])) else { panic!() };
        assert_eq!(cmd.source, SourceMode::Release);
    }

    #[test]
    fn bad_arguments_are_usage_errors_not_crashes() {
        for bad in [
            &["--install"][..],
            &["--install", "--result", "r.json"],
            &["--install", ","],
            &["--install-all", "--formats", "aax"],
            &["--install-all", "--remove-all"],
            &["--install-all", "--source", "torrent"],
            &["--check", "--update-all"],
            &["--list", "--vst3-dir"],
        ] {
            assert!(matches!(parse(&args(bad)), Mode::Usage { .. }), "{bad:?}");
        }
        let Mode::Usage { result, .. } = parse(&args(&["--install", "--result", "r.json"])) else { panic!() };
        assert_eq!(result, Some(PathBuf::from("r.json")));
    }

    #[test]
    fn plan_file_round_trip() {
        // what the window hands to the elevated copy
        let tmp = Tmp::new();
        let dirs = tmp.dirs();
        let p = payload("0.2.0");
        let plan = Plan::new(Op::Install, vec!["beta".into()], vec![Format::Vst3], &dirs);
        let file = tmp.0.join("plan.json");
        std::fs::write(&file, serde_json::to_vec(&plan).unwrap()).unwrap();
        let back: Plan = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        let report = ops::apply(&p, &back);
        assert!(report.ok);
        assert!(dirs.vst3.join("Topology Beta.vst3").is_dir());

        let text = serde_json::to_string(&report).unwrap();
        let parsed: Report = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed.installed, ["beta"]);
        assert_eq!(parsed.plugins[1].status_text, "Installed 0.2.0");
        assert!(text.contains("\"status\":\"installed\"") && text.contains("\"op\":\"install\""));

        // a plan written by launcher 0.2.0 (no source, no cache folder) still reads, as embedded
        let old = serde_json::json!({
            "op": "remove", "slugs": ["beta"], "formats": ["vst3", "clap"],
            "vst3_dir": dirs.vst3, "clap_dir": dirs.clap, "state_file": dirs.state,
        });
        let old: Plan = serde_json::from_value(old).unwrap();
        assert_eq!((old.source, old.cache_dir.clone()), (SourceMode::Embedded, None));
        assert_eq!(ops::apply(&p, &old).removed, ["beta"]);
    }

    #[test]
    fn an_apply_report_is_created_never_written_over() {
        let tmp = Tmp::new();
        let file = tmp.0.join("ironjaw-launcher-result-0123456789abcdef.json");
        let report = Report::error(Op::Install, "first");
        // exit code 1 here only says the report itself is a failure report; the file is written
        assert_eq!(emit(&report, Some(&file), false, true), 1);
        let first = std::fs::read(&file).unwrap();
        assert!(String::from_utf8_lossy(&first).contains("first"));
        // a second run aimed at the same file (or at any file that exists) leaves it alone
        emit(&Report::error(Op::Install, "second"), Some(&file), false, true);
        assert_eq!(std::fs::read(&file).unwrap(), first);
        let precious = tmp.0.join("precious.txt");
        std::fs::write(&precious, b"do not touch").unwrap();
        emit(&report, Some(&precious), false, true);
        assert_eq!(std::fs::read(&precious).unwrap(), b"do not touch");
        // and no folders are made on the way to a new file
        let deep = tmp.0.join("made").join("up").join("ironjaw-launcher-result-0123456789abcdef.json");
        emit(&report, Some(&deep), false, true);
        assert!(!tmp.0.join("made").exists());
        // the ordinary commands keep replacing their result file, as before
        emit(&Report::error(Op::List, "third"), Some(&file), false, false);
        assert!(String::from_utf8_lossy(&std::fs::read(&file).unwrap()).contains("third"));

        // run through the real entry point, not elevated: a custom-folder plan is applied as before
        let dirs = tmp.dirs();
        let plan_file = tmp.0.join("plan.json");
        let plan = Plan::new(Op::Install, vec!["nothing-here".into()], vec![Format::Clap], &dirs);
        std::fs::write(&plan_file, serde_json::to_vec(&plan).unwrap()).unwrap();
        let p = payload("0.2.0");
        let mut net = Net::new(Endpoint::official(), None, false);
        let report = execute(&p, Action::Apply(plan_file), Format::ALL.to_vec(), SourceMode::Embedded, &dirs, &mut net);
        assert_eq!(report.message, "Unknown plugin \"nothing-here\".");
        assert_eq!(report.clap_dir, dirs.clap.to_string_lossy());
    }

    #[test]
    fn check_and_update_all_against_a_local_release() {
        let tmp = Tmp::new();
        let dirs = tmp.dirs();
        let p = payload("0.2.0");
        let server = Server::start();
        server.publish_list("0.2.0", vec![
            server.publish("alpha", "Topology Alpha", "0.3.0", &plugin_zip("Topology Alpha", b"alpha 0.3.0")),
            server.publish("beta", "Topology Beta", "0.3.0", &plugin_zip("Topology Beta", b"beta 0.3.0")),
            server.publish("gamma", "Topology Gamma", "1.0.0", &plugin_zip("Topology Gamma", b"gamma 1.0.0")),
        ]);
        let net = || Net::new(server.endpoint(), Some(dirs.cache.clone()), true);
        let run = |action| execute(&p, action, Format::ALL.to_vec(), SourceMode::Embedded, &dirs, &mut net());

        // only alpha is installed
        assert!(run(Action::Install(vec!["alpha".into()])).ok);
        std::fs::create_dir_all(&dirs.cache).unwrap();
        std::fs::write(dirs.cache.join("ironjaw-cache-alpha-0.1.0-0000000000000000.zip"), b"stale").unwrap();

        let report = run(Action::Check);
        assert!(report.ok);
        assert_eq!(report.op, Op::Check);
        assert_eq!(report.message, "1 update and 1 new plugin available.");
        assert_eq!(report.log.len(), 4);
        assert!(report.log[3].contains("up to date"), "{}", report.log[3]);
        let info = report.check.unwrap();
        assert!(!info.launcher_update);
        assert_eq!(info.rows.len(), 3);
        // the check changed nothing on disk, and cleaned the cache of files that are not in the list
        assert_eq!(std::fs::read(dirs.clap.join("Topology Alpha.clap")).unwrap(), b"alpha binary 0.2.0");
        assert_eq!(std::fs::read_dir(&dirs.cache).unwrap().count(), 0);

        // update-all: the installed one, nothing else
        let report = run(Action::UpdateAll);
        assert!(report.ok, "{:?}", report.log);
        assert_eq!(report.installed, ["alpha"]);
        assert_eq!(std::fs::read(dirs.clap.join("Topology Alpha.clap")).unwrap(), b"alpha 0.3.0");
        assert!(!dirs.clap.join("Topology Beta.clap").exists() && !dirs.clap.join("Topology Gamma.clap").exists());
        assert_eq!(run(Action::UpdateAll).message, "Everything is already up to date.");
        assert_eq!(run(Action::Check).message, "1 new plugin available.");

        // install-all with a release source also brings the plugin only the release has
        let report = execute(&p, Action::InstallAll, Format::ALL.to_vec(), SourceMode::Auto, &dirs, &mut net());
        assert!(report.ok, "{:?}", report.log);
        assert_eq!(report.installed, ["alpha", "beta", "gamma"]);
        assert_eq!(std::fs::read(dirs.clap.join("Topology Beta.clap")).unwrap(), b"beta 0.3.0");
        assert_eq!(run(Action::Check).message, "Everything is up to date.");
        // remove-all takes the release-only plugin too, with no connection needed
        let report = run(Action::RemoveAll);
        assert_eq!(report.removed, ["alpha", "beta", "gamma"]);
        assert_eq!(std::fs::read_dir(&dirs.clap).unwrap().count(), 0);

        // no connection: a plain failure for --check and --update-all, exit code non-zero (ok = false)
        let nowhere = Endpoint { list_url: "http://127.0.0.1:9/manifest.json".into(), download_prefixes: vec!["http://127.0.0.1:9/dl/".into()] };
        let report = execute(&p, Action::Check, Format::ALL.to_vec(), SourceMode::Embedded, &dirs, &mut Net::new(nowhere, None, true));
        assert!(!report.ok);
        assert_eq!(report.message, release::UNREACHABLE);
    }
}
