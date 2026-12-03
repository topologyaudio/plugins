//! The window. Everything is painted by hand on a fixed layout (no stock egui widgets) so it
//! matches the plugin UIs: matte panels with a 1 px edge, pill buttons, orange for state only.
//!
//! The window never writes to the plugin folders itself: a click builds a `Plan`, a worker thread
//! applies it in-process when the folders are writable, or through the elevated copy when they
//! are not. The network is only touched from worker threads, and only after "Check for updates"
//! (or at start, when the user has switched that on).
use crate::{
    elevate,
    ops::{self, Action, Dirs, Op, Overrides, Plan, Report, Row, SourceMode, Status},
    payload::{Format, Payload, NAME_PREFIX},
    release::{self, Endpoint, Net, NetError, ReleaseList},
    settings::{self, Settings},
    theme::{self, *},
};
use eframe::egui::{self, pos2, vec2, CornerRadius, CursorIcon, Rect, Sense, StrokeKind, Ui};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{
        mpsc::{channel, Receiver},
        Arc,
    },
};

const WIDTH: f32 = 760.0;
const HEIGHT: f32 = 674.0;
const HEADER_H: f32 = 42.0;
const LIST_HEAD_H: f32 = 32.0;
const ROW_H: f32 = 44.0;
/// rows shown without scrolling (the seven plugins the launcher carries)
const VISIBLE_ROWS: f32 = 7.0;
const FOOTER_H: f32 = 20.0;
// list columns, measured from the panel's left edge
const COL_CHECK: f32 = 28.0;
const COL_NAME: f32 = 54.0;
const COL_TYPE: f32 = 222.0;
const COL_STATUS: f32 = 372.0;
const CHIP_W: f32 = 42.0;
const CHIP_H: f32 = 20.0;

pub fn run(over: Overrides) -> i32 {
    // IJ_LAUNCHER_SCALE=2 renders the whole window at 2x (screenshots)
    let scale = std::env::var("IJ_LAUNCHER_SCALE")
        .ok()
        .and_then(|v| v.parse::<f32>().ok())
        .filter(|s| (0.5..=3.0).contains(s))
        .unwrap_or(1.0);
    let icon = egui::IconData { rgba: include_bytes!("../assets/icon-64.rgba").to_vec(), width: 64, height: 64 };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("IronJaw Launcher")
            .with_inner_size([WIDTH * scale, HEIGHT * scale])
            .with_min_inner_size([WIDTH * scale, HEIGHT * scale])
            .with_icon(Arc::new(icon)),
        centered: true,
        ..Default::default()
    };
    let app = Box::new(move |cc: &eframe::CreationContext<'_>| {
        theme::install(&cc.egui_ctx);
        cc.egui_ctx.set_zoom_factor(scale);
        Ok(Box::new(App::new(over)) as Box<dyn eframe::App>)
    });
    match eframe::run_native("IronJaw Launcher", options, app) {
        Ok(()) => 0,
        Err(_) => 1,
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Tone {
    Neutral,
    Good,
    Bad,
    /// something is running, or something is waiting for the user (updates found)
    Notice,
}

/// The result area: one line that says what happened and a few detail lines under it.
struct Outcome {
    tone: Tone,
    line: String,
    details: Vec<String>,
}

enum Msg {
    /// the worker is about to show the Windows consent prompt
    Elevating,
    /// a plugin's zip is arriving: slug, bytes so far, bytes expected
    Progress(String, u64, u64),
    Checked(Result<ReleaseList, NetError>),
    Done(Report),
}

#[derive(Clone, Copy, PartialEq)]
enum Job {
    Check,
    Run,
}

struct App {
    payload: Result<&'static Payload, String>,
    dirs: Dirs,
    rows: Vec<Row>,
    /// slugs with their box ticked
    selected: HashSet<String>,
    /// VST3, CLAP
    formats: [bool; 2],
    outcome: Outcome,
    job: Option<(Job, Receiver<Msg>)>,
    /// the release list from the last successful check in this session
    release: Option<ReleaseList>,
    /// a newer launcher is out: its version ("" when the list could not say)
    newer_launcher: Option<String>,
    /// downloads in flight: slug -> (bytes so far, bytes expected)
    progress: HashMap<String, (u64, u64)>,
    settings: Settings,
    settings_path: PathBuf,
    /// the setting asked for a check and the first frame has not started it yet
    check_at_start: bool,
    scroll: f32,
    /// scroll the list so this plugin's row can be seen (the one that is downloading)
    reveal: Option<String>,
    was_focused: bool,
}

fn short(name: &str) -> &str {
    name.strip_prefix(NAME_PREFIX).unwrap_or(name)
}

fn count(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

impl App {
    fn new(over: Overrides) -> App {
        let settings_path = settings::path();
        let settings = Settings::load(&settings_path);
        let mut app = App {
            payload: Payload::embedded(),
            dirs: Dirs::resolve(&over),
            rows: vec![],
            selected: HashSet::new(),
            formats: [true, true],
            outcome: Outcome { tone: Tone::Neutral, line: String::new(), details: vec![] },
            job: None,
            release: None,
            newer_launcher: None,
            progress: HashMap::new(),
            settings,
            settings_path,
            check_at_start: settings.check_on_open,
            scroll: 0.0,
            reveal: None,
            was_focused: true,
        };
        app.refresh();
        // start with what an install would change ticked
        app.selected = app.rows.iter().filter(|r| r.action != Action::Current).map(|r| r.plugin.slug.clone()).collect();
        app.outcome = app.overview();
        app
    }

    fn refresh(&mut self) {
        if let Ok(payload) = self.payload {
            self.rows = ops::rows(payload, &self.dirs, self.release.as_ref());
        }
        let present: HashSet<&str> = self.rows.iter().map(|r| r.plugin.slug.as_str()).collect();
        self.selected.retain(|slug| present.contains(slug.as_str()));
    }

    fn busy(&self) -> bool {
        self.job.is_some()
    }

    /// What the result area says before anything has been done.
    fn overview(&self) -> Outcome {
        let total = self.rows.len();
        let installed = self.rows.iter().filter(|r| r.plugin.status != Status::NotInstalled).count();
        let updates = self.rows.iter().filter(|r| r.action == Action::Update).count();
        let line = match &self.payload {
            Err(e) => e.clone(),
            Ok(_) if total == 0 => "This build of the launcher has no plugins in it.".to_string(),
            Ok(_) if updates == 1 => "An update is available for 1 plugin.".to_string(),
            Ok(_) if updates > 1 => format!("Updates are available for {updates} plugins."),
            Ok(_) if installed == 0 => format!("Nothing installed yet. Install all adds all {total} plugins."),
            Ok(_) if installed == total => format!("All {total} plugins are installed and up to date."),
            Ok(_) => format!("{installed} of {total} plugins installed."),
        };
        let details = match &self.payload {
            // a damaged installed.json: say so instead of the usual hints
            Ok(_) if ops::State::read(&self.dirs.state).1 => vec![ops::RECORD_UNREADABLE.to_string()],
            Ok(_) if total > 0 => vec![
                "Windows asks for administrator permission when it is needed to write to the plugin folders."
                    .to_string(),
                "Close your DAW before installing, then rescan plugins when you open it again.".to_string(),
            ],
            _ => vec!["Build the plugins, then run tools/build_launcher.ps1.".to_string()],
        };
        Outcome { tone: if self.payload.is_err() { Tone::Bad } else { Tone::Neutral }, line, details }
    }

    fn chosen_formats(&self) -> Vec<Format> {
        Format::ALL.into_iter().zip(self.formats).filter(|(_, on)| *on).map(|(f, _)| f).collect()
    }

    // ----- check for updates -----

    fn start_check(&mut self, ctx: &egui::Context) {
        if self.busy() || self.payload.is_err() {
            return;
        }
        let (tx, rx) = channel();
        let ctx = ctx.clone();
        let cache = self.dirs.cache.clone();
        std::thread::spawn(move || {
            let mut net = Net::new(Endpoint::resolve(), Some(cache.clone()), true);
            let result = net.list().cloned();
            if let Ok(list) = &result {
                release::clean_cache(&cache, list);
            }
            let _ = tx.send(Msg::Checked(result));
            ctx.request_repaint();
        });
        self.job = Some((Job::Check, rx));
        self.outcome = Outcome { tone: Tone::Notice, line: "Checking for updates…".to_string(), details: vec![] };
    }

    fn checked(&mut self, result: Result<ReleaseList, NetError>) {
        match result {
            Ok(list) => {
                let own = env!("CARGO_PKG_VERSION");
                self.newer_launcher = list.launcher_version.clone().filter(|latest| ops::is_newer(latest, own));
                self.release = Some(list);
                self.refresh();
                let updates: Vec<&Row> = self.rows.iter().filter(|r| r.action == Action::Update).collect();
                let new: Vec<&Row> = self.rows.iter().filter(|r| r.action == Action::New).collect();
                let line = match (updates.len(), new.len()) {
                    (0, 0) => "Everything is up to date.".to_string(),
                    (u, 0) => format!("{} available.", count(u, "update", "updates")),
                    (0, n) => format!("{} available.", count(n, "new plugin", "new plugins")),
                    (u, n) => {
                        format!("{} and {} available.", count(u, "update", "updates"), count(n, "new plugin", "new plugins"))
                    }
                };
                let mut details = Vec::new();
                if !updates.is_empty() {
                    let list: Vec<String> = updates
                        .iter()
                        .map(|r| format!("{} {}", short(&r.plugin.name), r.target_version.clone().unwrap_or_default()))
                        .collect();
                    details.push(format!("Update all installs: {}", list.join(", ")));
                }
                if !new.is_empty() {
                    let list: Vec<&str> = new.iter().map(|r| short(&r.plugin.name)).collect();
                    details.push(format!("New: {}. Tick it and press Install selected.", list.join(", ")));
                }
                if !new.is_empty() {
                    // new plugins are added at the end of the list: bring them into view
                    self.scroll = f32::MAX;
                }
                let tone = if updates.is_empty() && new.is_empty() { Tone::Good } else { Tone::Notice };
                self.outcome = Outcome { tone, line, details };
            }
            Err(e) => {
                if e.message == release::TOO_OLD {
                    self.newer_launcher = Some(String::new());
                }
                self.outcome = Outcome { tone: Tone::Neutral, line: e.message, details: vec![] };
            }
        }
    }

    // ----- install, update, remove -----

    fn start(&mut self, op: Op, slugs: Vec<String>, ctx: &egui::Context) {
        let Ok(payload) = self.payload else { return };
        if self.busy() || slugs.is_empty() {
            return;
        }
        // The copies inside the launcher need no network. The release is only asked when a check
        // has found something there, or when a ticked plugin exists nowhere else.
        let only_release =
            slugs.iter().any(|s| self.rows.iter().any(|r| r.plugin.slug == *s && !r.plugin.embedded));
        let source = if op != Op::Remove && (self.release.is_some() || only_release) {
            SourceMode::Auto
        } else {
            SourceMode::Embedded
        };
        let plan = Plan::new(op, slugs, self.chosen_formats(), &self.dirs).from_source(source);
        let release = self.release.clone();
        let (tx, rx) = channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let mut net = Net::new(Endpoint::resolve(), plan.cache_dir.clone(), true);
            if let Some(list) = release {
                net = net.with_list(list);
            }
            let (progress_tx, progress_ctx) = (tx.clone(), ctx.clone());
            net.on_progress = Some(Box::new(move |slug, got, total| {
                let _ = progress_tx.send(Msg::Progress(slug.to_string(), got, total));
                progress_ctx.request_repaint();
            }));
            let report = if ops::needs_elevation(payload, &plan) {
                // Download here, as the user and with a progress bar; the elevated step then finds
                // the zips in the cache, checks each one against its own copy of the list, and
                // fetches anything that is missing or wrong itself.
                ops::prefetch(payload, &plan, &mut net);
                let _ = tx.send(Msg::Elevating);
                ctx.request_repaint();
                elevate::run_elevated(&plan).unwrap_or_else(|e| Report::error(op, e))
            } else {
                ops::apply_with(payload, &plan, &mut net)
            };
            let _ = tx.send(Msg::Done(report));
            ctx.request_repaint();
        });
        self.job = Some((Job::Run, rx));
        self.progress.clear();
        let line = match op {
            Op::Remove => "Removing…",
            Op::Update => "Updating…",
            _ => "Installing…",
        };
        self.outcome = Outcome { tone: Tone::Notice, line: line.to_string(), details: vec![] };
    }

    fn poll(&mut self, ctx: &egui::Context) {
        loop {
            let Some((_, rx)) = &self.job else { return };
            match rx.try_recv() {
                Ok(Msg::Elevating) => {
                    self.outcome = Outcome {
                        tone: Tone::Notice,
                        line: "Waiting for administrator permission…".to_string(),
                        details: vec!["Approve the Windows prompt to write to the plugin folders.".to_string()],
                    };
                }
                Ok(Msg::Progress(slug, got, total)) => {
                    if !self.progress.contains_key(&slug) {
                        self.reveal = Some(slug.clone());
                    }
                    self.progress.insert(slug, (got, total));
                }
                Ok(Msg::Checked(result)) => {
                    self.job = None;
                    self.checked(result);
                }
                Ok(Msg::Done(report)) => {
                    self.job = None;
                    self.progress.clear();
                    self.refresh();
                    self.outcome = self.describe(&report);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.job = None;
                    self.progress.clear();
                    self.refresh();
                    self.outcome =
                        Outcome { tone: Tone::Bad, line: "The step stopped unexpectedly.".to_string(), details: vec![] };
                }
            }
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(150));
    }

    fn describe(&self, report: &Report) -> Outcome {
        let name_of = |slug: &String| {
            self.rows
                .iter()
                .find(|r| &r.plugin.slug == slug)
                .map(|r| short(&r.plugin.name).to_string())
                .unwrap_or(slug.clone())
        };
        let mut details: Vec<String> = Vec::new();
        for failure in &report.failed {
            // the summary line already quotes the first (or only) problem
            if !report.message.contains(&failure.error) {
                details.push(failure.error.clone());
            }
        }
        for note in &report.notes {
            if !report.message.contains(note) {
                details.push(note.clone());
            }
        }
        let (done, verb) = match report.op {
            Op::Remove => (&report.removed, "Removed"),
            Op::Update => (&report.installed, "Updated"),
            _ => (&report.installed, "Installed"),
        };
        if !done.is_empty() {
            let names: Vec<String> = done.iter().map(name_of).collect();
            details.insert(0, format!("{verb}: {}", names.join(", ")));
        }
        let tone = if !report.ok {
            Tone::Bad
        } else if done.is_empty() {
            Tone::Neutral
        } else {
            Tone::Good
        };
        Outcome { tone, line: report.message.clone(), details }
    }

    // ----- painting -----

    fn draw(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let area = ui.max_rect().shrink(PAD);
        let p = ui.painter().clone();
        let busy = self.busy();
        let mut y = area.top();
        let mut check_now = false;

        // ----- header, laid out like the plugin headers: wordmark over the name, a tag, version right -----
        put_baseline(&p, area.left(), y + 10.5, text(ui, "IRONJAW", medium(10.5), ORANGE, 0.30), 10.5);
        let baseline = y + 36.0;
        let x = put_baseline(&p, area.left(), baseline, text(ui, "Launcher", medium(20.0), TEXT, 0.0), 20.0);
        let carried = self.rows.iter().filter(|r| r.plugin.embedded).count();
        if carried > 0 {
            let tag = count(carried, "PLUGIN", "PLUGINS");
            let w = text(ui, &tag, medium(9.5), MUTED, 0.06).size().x + 22.0;
            // centred on the capital letters of the name
            chip(ui, &p, Rect::from_min_size(pos2(x + 12.0, baseline - 7.0 - CHIP_H * 0.5), vec2(w, CHIP_H)), &tag, true);
        }
        if cfg!(feature = "devtools") {
            // a test build that can be pointed at a local server must never be mistaken for a release
            let g = text(ui, "DEV BUILD, NOT FOR RELEASE", label(), CLIP, LABEL_TRACKING);
            put_baseline(&p, area.right() - g.size().x, y + 10.5, g, 10.5);
        }
        // right to left: version, "Check for updates", and the quiet note about a newer launcher
        let v = text(ui, env!("CARGO_PKG_VERSION"), medium(12.0), MUTED, 0.0);
        let vx = area.right() - v.size().x;
        put_baseline(&p, vx, baseline, v, 12.0);
        let l = text(ui, "VERSION", label(), FAINT, LABEL_TRACKING);
        let mut right = vx - l.size().x - 6.0;
        put_baseline(&p, right, baseline, l, 10.5);
        let pill_cy = baseline - 5.0;
        let checking = matches!(self.job, Some((Job::Check, _)));
        let caption = if checking { "Checking…" } else { "Check for updates" };
        let w = small_pill_width(ui, "Check for updates");
        right -= 16.0 + w;
        let rect = Rect::from_min_size(pos2(right, pill_cy - SMALL_PILL_H * 0.5), vec2(w, SMALL_PILL_H));
        if small_pill(ui, rect, caption, Pill::Ghost, !busy && self.payload.is_ok()) {
            check_now = true;
        }
        if let Some(latest) = &self.newer_launcher {
            let w = small_pill_width(ui, "Get it");
            right -= 12.0 + w;
            let rect = Rect::from_min_size(pos2(right, pill_cy - SMALL_PILL_H * 0.5), vec2(w, SMALL_PILL_H));
            if small_pill(ui, rect, "Get it", Pill::Ghost, true) {
                // opens the releases page in the browser; the launcher never replaces itself
                ctx.open_url(egui::OpenUrl::new_tab(release::RELEASES_PAGE));
            }
            let note = if latest.is_empty() { "A newer launcher is out".to_string() } else { format!("Launcher {latest} is out") };
            let g = text(ui, &note, regular(12.0), MUTED, 0.0);
            right -= 10.0 + g.size().x;
            put_baseline(&p, right, baseline, g, 12.0);
        }
        y += HEADER_H + 14.0;

        // ----- plugin list -----
        let panel = Rect::from_min_size(pos2(area.left(), y), vec2(area.width(), LIST_HEAD_H + ROW_H * VISIBLE_ROWS));
        p.rect(panel, CornerRadius::same(R_PANEL), PANEL, line(1.0, EDGE), StrokeKind::Inside);
        self.draw_list(ui, &p, panel, busy);
        y = panel.bottom() + 14.0;

        // ----- formats and destinations -----
        let opts = Rect::from_min_size(pos2(area.left(), y), vec2(area.width(), 36.0));
        self.draw_options(ui, &p, opts, busy);
        y = opts.bottom() + 14.0;

        // ----- actions -----
        let any_format = self.formats.iter().any(|f| *f);
        let can_act = !busy && !self.rows.is_empty() && any_format;
        let chosen: Vec<String> =
            self.rows.iter().filter(|r| self.selected.contains(&r.plugin.slug)).map(|r| r.plugin.slug.clone()).collect();
        let updates: Vec<String> =
            self.rows.iter().filter(|r| r.action == Action::Update).map(|r| r.plugin.slug.clone()).collect();
        let mut todo: Option<(Op, Vec<String>)> = None;

        let w = pill_width(ui, "Remove selected");
        let rect = Rect::from_min_size(pos2(area.left(), y), vec2(w, PILL_H));
        if pill(ui, rect, "Remove selected", Pill::Ghost, can_act && !chosen.is_empty()) {
            todo = Some((Op::Remove, chosen.clone()));
        }
        // one orange button: "Update all" when there is something to update, otherwise "Install all"
        let w = pill_width(ui, "Install all");
        let mut left = area.right() - w;
        let kind = if updates.is_empty() { Pill::Primary } else { Pill::Secondary };
        if pill(ui, Rect::from_min_size(pos2(left, y), vec2(w, PILL_H)), "Install all", kind, can_act) {
            todo = Some((Op::Install, self.rows.iter().map(|r| r.plugin.slug.clone()).collect()));
        }
        let w = pill_width(ui, "Install selected");
        left -= 10.0 + w;
        let rect = Rect::from_min_size(pos2(left, y), vec2(w, PILL_H));
        if pill(ui, rect, "Install selected", Pill::Secondary, can_act && !chosen.is_empty()) {
            todo = Some((Op::Install, chosen.clone()));
        }
        if !updates.is_empty() {
            let w = pill_width(ui, "Update all");
            left -= 10.0 + w;
            if pill(ui, Rect::from_min_size(pos2(left, y), vec2(w, PILL_H)), "Update all", Pill::Primary, can_act) {
                todo = Some((Op::Update, updates));
            }
        }
        y += PILL_H + 16.0;

        // ----- result -----
        let footer_top = area.bottom() - FOOTER_H;
        let well = Rect::from_min_max(pos2(area.left(), y), pos2(area.right(), (footer_top - 10.0).max(y + 64.0)));
        self.draw_outcome(ui, &p, well);

        // ----- the update setting, and what checking does -----
        let cy = footer_top + FOOTER_H * 0.5;
        let caption = text(ui, "Check for updates when the launcher opens", regular(12.0), MUTED, 0.0);
        let hit = Rect::from_min_max(pos2(area.left(), footer_top), pos2(area.left() + 24.0 + caption.size().x, area.bottom()));
        let resp = ui.interact(hit, ui.id().with("check-on-open"), Sense::click());
        if resp.hovered() {
            ctx.set_cursor_icon(CursorIcon::PointingHand);
        }
        if resp.clicked() {
            self.settings.check_on_open = !self.settings.check_on_open;
            let _ = self.settings.save(&self.settings_path);
        }
        let state = if self.settings.check_on_open { Check::On } else { Check::Off };
        checkbox(&p, pos2(area.left() + 8.0, cy), state, resp.hovered(), true);
        let colour = if resp.hovered() { TEXT } else { MUTED };
        put(&p, area.left() + 24.0, cy, text(ui, "Check for updates when the launcher opens", regular(12.0), colour, 0.0));
        let honest = text(ui, "Checking for updates contacts github.com. Nothing else is sent.", regular(11.5), FAINT, 0.0);
        put(&p, area.right() - honest.size().x, cy, honest);

        if check_now {
            self.start_check(ctx);
        } else if let Some((op, slugs)) = todo {
            self.start(op, slugs, ctx);
        }
    }

    fn draw_list(&mut self, ui: &mut Ui, p: &egui::Painter, panel: Rect, busy: bool) {
        let left = panel.left();
        let head_cy = panel.top() + LIST_HEAD_H * 0.5;
        let edge = line(1.0, EDGE);

        if self.rows.is_empty() {
            let message = match &self.payload {
                Err(e) => e.clone(),
                Ok(_) => "No plugins are embedded in this build.".to_string(),
            };
            put_center(p, panel, text_fit(ui, &message, regular(13.0), MUTED, panel.width() - 48.0));
            return;
        }

        // column header with the select-all box
        let all = self.rows.iter().all(|r| self.selected.contains(&r.plugin.slug));
        let any = !self.selected.is_empty();
        let master = Rect::from_center_size(pos2(left + COL_CHECK, head_cy), vec2(32.0, LIST_HEAD_H - 2.0));
        let resp = ui.interact(master, ui.id().with("select-all"), Sense::click());
        if resp.clicked() && !busy {
            if all {
                self.selected.clear();
            } else {
                self.selected = self.rows.iter().map(|r| r.plugin.slug.clone()).collect();
            }
        }
        if resp.hovered() && !busy {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        let state = if all {
            Check::On
        } else if any {
            Check::Partial
        } else {
            Check::Off
        };
        checkbox(p, pos2(left + COL_CHECK, head_cy), state, resp.hovered() && !busy, !busy);
        for (x, name) in [(COL_NAME, "PLUGIN"), (COL_TYPE, "TYPE"), (COL_STATUS, "STATUS")] {
            put(p, left + x, head_cy, text(ui, name, label(), MUTED, LABEL_TRACKING));
        }
        p.hline(panel.left() + 1.0..=panel.right() - 1.0, panel.top() + LIST_HEAD_H, edge);

        // the rows scroll inside the panel when there are more than fit (a release can add plugins)
        let view = Rect::from_min_max(pos2(panel.left() + 1.0, panel.top() + LIST_HEAD_H + 1.0), panel.max - vec2(1.0, 1.0));
        let count = self.rows.len();
        let overflow = (ROW_H * count as f32 - (panel.bottom() - panel.top() - LIST_HEAD_H)).max(0.0);
        if ui.rect_contains_pointer(view) {
            self.scroll -= ui.input(|i| i.smooth_scroll_delta.y);
        }
        if let Some(index) = self.reveal.take().and_then(|slug| self.rows.iter().position(|r| r.plugin.slug == slug)) {
            let top = ROW_H * index as f32;
            self.scroll = self.scroll.min(top).max(top + ROW_H - view.height());
        }
        self.scroll = self.scroll.clamp(0.0, overflow);
        let clipped = p.with_clip_rect(view);
        let p = &clipped;

        for i in 0..count {
            let top = panel.top() + LIST_HEAD_H + ROW_H * i as f32 - self.scroll;
            let row = Rect::from_min_max(pos2(panel.left(), top), pos2(panel.right(), top + ROW_H));
            let visible = row.intersect(view);
            if visible.height() <= 0.0 {
                continue;
            }
            let cy = row.center().y;
            let slug = self.rows[i].plugin.slug.clone();
            let resp = ui.interact(visible, ui.id().with(("row", i)), Sense::click());
            let hot = resp.hovered() && !busy;
            if resp.clicked() && !busy && !self.selected.remove(&slug) {
                self.selected.insert(slug.clone());
            }
            if hot {
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                // stay inside the panel's edge and its rounded bottom corners
                let at_bottom = row.bottom() >= panel.bottom() - 0.5;
                let r = if at_bottom { R_PANEL - 1 } else { 0 };
                p.rect_filled(visible, CornerRadius { nw: 0, ne: 0, sw: r, se: r }, PANEL_HOVER);
            }
            if i > 0 {
                p.hline(panel.left() + 20.0..=panel.right() - 20.0, top, edge);
            }

            let row_data = &self.rows[i];
            let status = &row_data.plugin;
            let on = self.selected.contains(&slug);
            checkbox(p, pos2(left + COL_CHECK, cy), if on { Check::On } else { Check::Off }, hot, !busy);
            let name = text_fit(ui, &status.name, medium(14.0), TEXT, COL_TYPE - COL_NAME - 12.0);
            put(p, left + COL_NAME, cy, name);
            let kind = text_fit(ui, &status.kind, regular(12.5), MUTED, COL_STATUS - COL_TYPE - 12.0);
            put(p, left + COL_TYPE, cy, kind);

            // status: a small lamp and the words
            let lamp = pos2(left + COL_STATUS + 3.0, cy);
            let sx = left + COL_STATUS + 16.0;
            let chips_right = panel.right() - 20.0;
            let chips_left = chips_right - CHIP_W * 2.0 - 6.0;
            let target = row_data.target_version.as_deref().unwrap_or("?");
            if let Some((got, total)) = self.progress.get(&slug).copied() {
                // a download in flight: words, percent and a flat bar where the format tags sit
                let done = total > 0 && got >= total;
                let fraction = if total > 0 { (got as f32 / total as f32).clamp(0.0, 1.0) } else { 0.0 };
                p.circle_stroke(lamp, 2.5, line(1.5, ORANGE));
                let words = if done { "Downloaded" } else { "Downloading" };
                let x = put(p, sx, cy, text(ui, words, medium(13.0), TEXT, 0.0));
                put(p, x + 7.0, cy, text(ui, &format!("{:.0}%", fraction * 100.0), regular(13.0), MUTED, 0.0));
                let trough = Rect::from_min_max(pos2(chips_left, cy - 2.0), pos2(chips_right, cy + 2.0));
                p.rect_filled(trough, CornerRadius::same(2), BG_DEEP);
                let fill = Rect::from_min_max(trough.min, pos2(trough.left() + trough.width() * fraction, trough.bottom()));
                p.rect_filled(fill, CornerRadius::same(2), ORANGE);
                continue;
            }
            match row_data.action {
                Action::Install => {
                    p.circle_stroke(lamp, 2.5, line(1.0, FAINT));
                    put(p, sx, cy, text(ui, "Not installed", regular(13.0), MUTED, 0.0));
                }
                Action::New => {
                    p.circle_stroke(lamp, 2.5, line(1.5, ORANGE));
                    let x = put(p, sx, cy, text(ui, "New", medium(13.0), ORANGE, 0.0));
                    put(p, x + 7.0, cy, text(ui, &format!("{target}, not installed"), regular(12.0), MUTED, 0.0));
                }
                Action::Current => {
                    p.circle_filled(lamp, 3.0, ORANGE);
                    let x = put(p, sx, cy, text(ui, "Installed", medium(13.0), TEXT, 0.0));
                    let version = status.installed_version.as_deref().unwrap_or("version unknown");
                    put(p, x + 7.0, cy, text(ui, version, regular(13.0), MUTED, 0.0));
                }
                Action::Update => {
                    p.circle_stroke(lamp, 2.5, line(1.5, ORANGE));
                    let x = put(p, sx, cy, text(ui, "Update available", medium(13.0), ORANGE, 0.0));
                    // no version on record for what is on disk: "unknown", and offered the update
                    let from = status.installed_version.as_deref().unwrap_or("unknown");
                    put(p, x + 7.0, cy, text(ui, &format!("{from} → {target}"), regular(12.0), MUTED, 0.0));
                }
            }

            // which formats are on disk
            if status.status != Status::NotInstalled {
                let mut right = chips_right;
                for format in Format::ALL.into_iter().rev() {
                    let rect = Rect::from_min_size(pos2(right - CHIP_W, cy - CHIP_H * 0.5), vec2(CHIP_W, CHIP_H));
                    chip(ui, p, rect, format.label(), status.formats.contains(&format));
                    right -= CHIP_W + 6.0;
                }
            }
        }

        if overflow > 0.0 {
            // a thin flat thumb at the right edge
            let track = view.height() - 8.0;
            let size = (track * view.height() / (view.height() + overflow)).max(24.0);
            let top = view.top() + 4.0 + (track - size) * (self.scroll / overflow);
            let thumb = Rect::from_min_size(pos2(view.right() - 7.0, top), vec2(3.0, size));
            p.rect_filled(thumb, CornerRadius::same(2), RAISED_HI);
        }
    }

    fn draw_options(&mut self, ui: &mut Ui, p: &egui::Painter, area: Rect, busy: bool) {
        let cy = area.center().y;
        let x = put(p, area.left(), cy, text(ui, "FORMATS", label(), MUTED, LABEL_TRACKING)) + 10.0;

        // two independent switches in one recessed track
        let (seg_w, seg_h, gap) = (60.0, 28.0, 4.0);
        let track = Rect::from_min_size(pos2(x, cy - 18.0), vec2(gap * 3.0 + seg_w * 2.0, 36.0));
        p.rect_filled(track, CornerRadius::same(R_CONTROL), BG_DEEP);
        for (i, format) in Format::ALL.into_iter().enumerate() {
            let seg = Rect::from_min_size(
                pos2(track.left() + gap + (seg_w + gap) * i as f32, cy - seg_h * 0.5),
                vec2(seg_w, seg_h),
            );
            let resp = ui.interact(seg, ui.id().with(("format", i)), Sense::click());
            let hot = resp.hovered() && !busy;
            let on = self.formats[i];
            // at least one format stays on
            if resp.clicked() && !busy && (!on || self.formats.iter().filter(|f| **f).count() > 1) {
                self.formats[i] = !on;
            }
            if hot {
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            }
            let on = self.formats[i];
            if on {
                p.rect_filled(seg, CornerRadius::same(R_CONTROL - 3), if hot { RAISED_HI } else { RAISED });
            }
            let colour = match (on, hot) {
                (true, _) => ORANGE,
                (false, true) => TEXT,
                (false, false) => MUTED,
            };
            put_center(p, seg, text(ui, format.label(), medium(12.0), colour, 0.0));
        }

        // where each format goes
        let lx = track.right() + 28.0;
        let px = lx + 44.0;
        let font = regular(11.5);
        for (i, format) in Format::ALL.into_iter().enumerate() {
            let line_cy = cy - 9.0 + 18.0 * i as f32;
            let on = self.formats[i];
            put(p, lx, line_cy, text(ui, format.label(), label(), if on { MUTED } else { FAINT }, LABEL_TRACKING));
            let path = self.dirs.dir(format).to_string_lossy().into_owned();
            let shown = elide_middle(ui, &path, &font, area.right() - px);
            put(p, px, line_cy, text(ui, &shown, font.clone(), if on { MUTED } else { FAINT }, 0.0));
        }
    }

    fn draw_outcome(&self, ui: &Ui, p: &egui::Painter, well: Rect) {
        p.rect_filled(well, CornerRadius::same(R_CONTROL), BG_DEEP);
        let inner = well.shrink2(vec2(18.0, 14.0));
        let clip = p.with_clip_rect(well.shrink(4.0));
        let line_cy = inner.top() + 9.0;
        let lamp = pos2(inner.left() + 3.0, line_cy);
        match self.outcome.tone {
            Tone::Good => clip.circle_filled(lamp, 3.0, ORANGE),
            Tone::Bad => clip.circle_filled(lamp, 3.0, CLIP),
            Tone::Notice => clip.circle_stroke(lamp, 2.5, line(1.5, ORANGE)),
            Tone::Neutral => clip.circle_stroke(lamp, 2.5, line(1.0, FAINT)),
        };
        let tx = inner.left() + 16.0;
        let max_w = inner.right() - tx;
        put(&clip, tx, line_cy, text_fit(ui, &self.outcome.line, medium(13.0), TEXT, max_w));

        // as many detail lines as the well has room for; the last one says how many are hidden
        let first_cy = line_cy + 21.0;
        let room = (((well.bottom() - 16.0 - first_cy) / 17.0).floor().max(0.0) as usize) + 1;
        let details = &self.outcome.details;
        for (i, detail) in details.iter().take(room).enumerate() {
            let cy = first_cy + 17.0 * i as f32;
            let hidden = details.len().saturating_sub(room);
            let shown = if i + 1 == room && hidden > 0 { format!("{detail}  (+{hidden} more)") } else { detail.clone() };
            put(&clip, tx, cy, text_fit(ui, &shown, regular(11.5), MUTED, max_w));
        }
    }
}

impl eframe::App for App {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        BG.to_normalized_gamma_f32()
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.check_at_start {
            // only when the user has switched "check when the launcher opens" on
            self.check_at_start = false;
            self.start_check(ctx);
        }
        self.poll(ctx);
        // coming back to the window: the folders may have changed behind our back
        let focused = ctx.input(|i| i.focused);
        if focused && !self.was_focused && !self.busy() {
            self.refresh();
        }
        self.was_focused = focused;
        egui::CentralPanel::default().frame(egui::Frame::NONE.fill(BG)).show(ctx, |ui| self.draw(ui, ctx));
    }
}
