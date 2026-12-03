//! Command line. With an action flag the launcher runs headless (no window, no elevation prompt)
//! and writes a JSON report; without one it opens the window. Unknown flags are ignored.
//!
//!   --install-all | --install <slug,...> | --remove <slug,...> | --remove-all | --list
//!   --apply <plan.json>          run a plan written by the window (the elevated step)
//!   --vst3-dir <dir>  --clap-dir <dir>  --state-file <path>  --formats vst3,clap
//!   --result <path>              where the JSON report goes (the release exe has no console)
use crate::{
    ops::{self, Dirs, Op, Overrides, Plan, Report},
    payload::{Format, Payload},
};
use std::path::PathBuf;

#[derive(Debug, PartialEq)]
pub enum Action {
    InstallAll,
    Install(Vec<String>),
    Remove(Vec<String>),
    RemoveAll,
    List,
    Apply(PathBuf),
}

#[derive(Debug, PartialEq)]
pub struct Cmd {
    pub action: Action,
    pub over: Overrides,
    pub formats: Vec<Format>,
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
            "--install" | "--remove" | "--apply" | "--vst3-dir" | "--clap-dir" | "--state-file" | "--formats" | "--result"
        );
        action_seen |= matches!(
            flag.as_str(),
            "--install-all" | "--remove-all" | "--list" | "--install" | "--remove" | "--apply"
        );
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
            ("--install", Some(v)) => actions.push(Action::Install(list(&v))),
            ("--remove", Some(v)) => actions.push(Action::Remove(list(&v))),
            ("--apply", Some(v)) => actions.push(Action::Apply(PathBuf::from(v))),
            ("--vst3-dir", Some(v)) => over.vst3 = Some(PathBuf::from(v)),
            ("--clap-dir", Some(v)) => over.clap = Some(PathBuf::from(v)),
            ("--state-file", Some(v)) => over.state = Some(PathBuf::from(v)),
            ("--result", Some(v)) => result = Some(PathBuf::from(v)),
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
        errors.push("use one of --install-all, --install, --remove, --remove-all, --list, --apply".into());
    }
    if let Some(Action::Install(slugs) | Action::Remove(slugs)) = actions.first() {
        if slugs.is_empty() {
            errors.push("no plugins named".into());
        }
    }
    match actions.pop() {
        Some(action) if errors.is_empty() => {
            Mode::Headless(Cmd { action, over, formats: formats.unwrap_or(Format::ALL.to_vec()), result })
        }
        _ => Mode::Usage { error: errors.join("; "), result },
    }
}

fn emit(report: &Report, result: Option<&PathBuf>) -> i32 {
    let json = serde_json::to_string_pretty(report).unwrap_or_else(|_| "{}".into());
    let mut code = if report.ok { 0 } else { 1 };
    if let Some(path) = result {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            let _ = std::fs::create_dir_all(parent);
        }
        if std::fs::write(path, &json).is_err() {
            code = 1;
        }
    }
    // reaches a pipe or a debug console; a release build started from Explorer has neither
    use std::io::Write;
    let _ = writeln!(std::io::stdout(), "{json}");
    code
}

pub fn usage(error: &str, result: Option<&PathBuf>) -> i32 {
    emit(&Report::error(Op::List, format!("Bad arguments: {error}.")), result);
    2
}

/// Run one headless command; the return value is the process exit code (0 ok, 1 failed).
pub fn run(cmd: Cmd) -> i32 {
    let payload = match Payload::embedded() {
        Ok(p) => p,
        Err(e) => return emit(&Report::error(Op::List, e), cmd.result.as_ref()),
    };
    let everything = || payload.manifest.plugins.iter().map(|p| p.slug.clone()).collect::<Vec<_>>();
    let dirs = Dirs::resolve(&cmd.over);
    let plan = match cmd.action {
        Action::InstallAll => Plan::new(Op::Install, everything(), cmd.formats, &dirs),
        Action::Install(slugs) => Plan::new(Op::Install, slugs, cmd.formats, &dirs),
        Action::RemoveAll => Plan::new(Op::Remove, everything(), cmd.formats, &dirs),
        Action::Remove(slugs) => Plan::new(Op::Remove, slugs, cmd.formats, &dirs),
        Action::List => Plan::new(Op::List, vec![], cmd.formats, &dirs),
        Action::Apply(path) => {
            let plan = std::fs::read(&path).map_err(|e| e.to_string()).and_then(|bytes| {
                serde_json::from_slice::<Plan>(&bytes).map_err(|e| e.to_string())
            });
            match plan {
                Ok(plan) => plan,
                Err(e) => {
                    let report = Report::error(Op::List, format!("Cannot read the plan {} ({e}).", path.display()));
                    return emit(&report, cmd.result.as_ref());
                }
            }
        }
    };
    emit(&ops::apply(payload, &plan), cmd.result.as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::tests::{payload, Tmp};

    fn args(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn no_action_opens_the_window() {
        assert_eq!(parse(&[]), Mode::Gui(Overrides::default()));
        // unknown flags, stray words and half-typed options must not stop the window opening
        assert_eq!(parse(&args(&["--bogus", "what", "-x", "--=", "--install-everything"])), Mode::Gui(Overrides::default()));
        assert_eq!(parse(&args(&["--vst3-dir"])), Mode::Gui(Overrides::default()));
        let Mode::Gui(over) = parse(&args(&["--vst3-dir", "C:\\t\\v", "--clap-dir=C:\\t\\c", "--nope"])) else { panic!() };
        assert_eq!(over.vst3, Some(PathBuf::from("C:\\t\\v")));
        assert_eq!(over.clap, Some(PathBuf::from("C:\\t\\c")));
    }

    #[test]
    fn actions_and_options() {
        let Mode::Headless(cmd) = parse(&args(&[
            "--install", "G-Bus, fet-76", "--formats", "clap", "--vst3-dir", "v", "--clap-dir", "c", "--state-file", "s.json",
            "--result", "r.json", "--unknown-flag",
        ])) else { panic!() };
        assert_eq!(cmd.action, Action::Install(vec!["g-bus".into(), "fet-76".into()]));
        assert_eq!(cmd.formats, [Format::Clap]);
        assert_eq!(cmd.over, Overrides { vst3: Some("v".into()), clap: Some("c".into()), state: Some("s.json".into()) });
        assert_eq!(cmd.result, Some(PathBuf::from("r.json")));

        let Mode::Headless(cmd) = parse(&args(&["--remove-all"])) else { panic!() };
        assert_eq!((cmd.action, cmd.formats), (Action::RemoveAll, Format::ALL.to_vec()));
        assert!(matches!(parse(&args(&["--list", "--result=x.json"])), Mode::Headless(Cmd { action: Action::List, .. })));
        assert!(matches!(parse(&args(&["--apply", "p.json"])), Mode::Headless(Cmd { action: Action::Apply(_), .. })));
    }

    #[test]
    fn bad_arguments_are_usage_errors_not_crashes() {
        for bad in [
            &["--install"][..],
            &["--install", "--result", "r.json"],
            &["--install", ","],
            &["--install-all", "--formats", "aax"],
            &["--install-all", "--remove-all"],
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
        assert!(dirs.vst3.join("IronJaw Beta.vst3").is_dir());

        let text = serde_json::to_string(&report).unwrap();
        let parsed: Report = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed.installed, ["beta"]);
        assert_eq!(parsed.plugins[1].status_text, "Installed 0.2.0");
        assert!(text.contains("\"status\":\"installed\"") && text.contains("\"op\":\"install\""));
    }
}
