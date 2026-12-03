//! The window. Everything is painted by hand on a fixed layout (no stock egui widgets) so it
//! matches the plugin UIs: matte panels with a 1 px edge, pill buttons, orange for state only.
//!
//! The window never writes to disk itself: a click builds a `Plan`, a worker thread applies it
//! in-process when the folders are writable, or through the elevated copy when they are not.
use crate::{
    elevate,
    ops::{self, Dirs, Op, Overrides, Plan, PluginStatus, Report, Status},
    payload::{Format, Payload, NAME_PREFIX},
    theme::{self, *},
};
use eframe::egui::{self, pos2, vec2, CornerRadius, CursorIcon, Rect, Sense, StrokeKind, Ui};
use std::sync::{
    mpsc::{channel, Receiver},
    Arc,
};

const WIDTH: f32 = 760.0;
const HEIGHT: f32 = 600.0;
const HEADER_H: f32 = 42.0;
const LIST_HEAD_H: f32 = 32.0;
const ROW_H: f32 = 44.0;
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
    Busy,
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
    Done(Report),
}

struct App {
    payload: Result<&'static Payload, String>,
    dirs: Dirs,
    rows: Vec<PluginStatus>,
    selected: Vec<bool>,
    /// VST3, CLAP
    formats: [bool; 2],
    outcome: Outcome,
    job: Option<Receiver<Msg>>,
    was_focused: bool,
}

fn short(name: &str) -> &str {
    name.strip_prefix(NAME_PREFIX).unwrap_or(name)
}

impl App {
    fn new(over: Overrides) -> App {
        let payload = Payload::embedded();
        let dirs = Dirs::resolve(&over);
        let mut app = App {
            payload,
            dirs,
            rows: vec![],
            selected: vec![],
            formats: [true, true],
            outcome: Outcome { tone: Tone::Neutral, line: String::new(), details: vec![] },
            job: None,
            was_focused: true,
        };
        app.refresh();
        // start with what an install would change ticked
        app.selected = app.rows.iter().map(|r| r.status != Status::Installed).collect();
        app.outcome = app.overview();
        app
    }

    fn refresh(&mut self) {
        if let Ok(payload) = self.payload {
            self.rows = ops::status(payload, &self.dirs);
        }
        self.selected.resize(self.rows.len(), false);
    }

    /// What the result area says before anything has been done.
    fn overview(&self) -> Outcome {
        let total = self.rows.len();
        let installed = self.rows.iter().filter(|r| r.status != Status::NotInstalled).count();
        let updates = self.rows.iter().filter(|r| r.status == Status::UpdateAvailable).count();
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

    fn start(&mut self, op: Op, slugs: Vec<String>, ctx: &egui::Context) {
        let Ok(payload) = self.payload else { return };
        if self.job.is_some() || slugs.is_empty() {
            return;
        }
        let plan = Plan::new(op, slugs, self.chosen_formats(), &self.dirs);
        let (tx, rx) = channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let report = if ops::needs_elevation(payload, &plan) {
                let _ = tx.send(Msg::Elevating);
                ctx.request_repaint();
                elevate::run_elevated(&plan).unwrap_or_else(|e| Report::error(op, e))
            } else {
                ops::apply(payload, &plan)
            };
            let _ = tx.send(Msg::Done(report));
            ctx.request_repaint();
        });
        self.job = Some(rx);
        self.outcome = Outcome {
            tone: Tone::Busy,
            line: if op == Op::Install { "Installing…" } else { "Removing…" }.to_string(),
            details: vec![],
        };
    }

    fn poll(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.job else { return };
        loop {
            match rx.try_recv() {
                Ok(Msg::Elevating) => {
                    self.outcome = Outcome {
                        tone: Tone::Busy,
                        line: "Waiting for administrator permission…".to_string(),
                        details: vec!["Approve the Windows prompt to write to the plugin folders.".to_string()],
                    };
                }
                Ok(Msg::Done(report)) => {
                    self.job = None;
                    self.refresh();
                    self.outcome = self.describe(&report);
                    return;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.job = None;
                    self.refresh();
                    self.outcome = Outcome {
                        tone: Tone::Bad,
                        line: "The install step stopped unexpectedly.".to_string(),
                        details: vec![],
                    };
                    return;
                }
            }
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(150));
    }

    fn describe(&self, report: &Report) -> Outcome {
        let name_of = |slug: &String| {
            self.rows.iter().find(|r| &r.slug == slug).map(|r| short(&r.name).to_string()).unwrap_or(slug.clone())
        };
        let mut details: Vec<String> = Vec::new();
        for failure in &report.failed {
            // the summary line already quotes the first (or only) problem
            if !report.message.contains(&failure.error) {
                details.push(failure.error.clone());
            }
        }
        let (done, verb) = if report.op == Op::Install {
            (&report.installed, "Installed")
        } else {
            (&report.removed, "Removed")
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

    fn draw(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let area = ui.max_rect().shrink(PAD);
        let p = ui.painter().clone();
        let busy = self.job.is_some();
        let mut y = area.top();

        // ----- header, laid out like the plugin headers: wordmark over the name, a tag, version right -----
        put_baseline(&p, area.left(), y + 10.5, text(ui, "IRONJAW", medium(10.5), ORANGE, 0.30), 10.5);
        let baseline = y + 36.0;
        let x = put_baseline(&p, area.left(), baseline, text(ui, "Launcher", medium(20.0), TEXT, 0.0), 20.0);
        if !self.rows.is_empty() {
            let tag = if self.rows.len() == 1 { "1 PLUGIN".to_string() } else { format!("{} PLUGINS", self.rows.len()) };
            let w = text(ui, &tag, medium(9.5), MUTED, 0.06).size().x + 22.0;
            // centred on the capital letters of the name
            chip(ui, &p, Rect::from_min_size(pos2(x + 12.0, baseline - 7.0 - CHIP_H * 0.5), vec2(w, CHIP_H)), &tag, true);
        }
        let version = match self.payload {
            Ok(payload) => payload.manifest.version.clone(),
            Err(_) => env!("CARGO_PKG_VERSION").to_string(),
        };
        let v = text(ui, &version, medium(12.0), MUTED, 0.0);
        let vx = area.right() - v.size().x;
        put_baseline(&p, vx, baseline, v, 12.0);
        let l = text(ui, "VERSION", label(), FAINT, LABEL_TRACKING);
        put_baseline(&p, vx - l.size().x - 6.0, baseline, l, 10.5);
        y += HEADER_H + 14.0;


        // ----- plugin list -----
        let rows = self.rows.len().max(1) as f32;
        let panel = Rect::from_min_size(pos2(area.left(), y), vec2(area.width(), LIST_HEAD_H + ROW_H * rows));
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
        let some_selected = self.selected.iter().any(|s| *s);
        let selected_slugs = || -> Vec<String> {
            self.rows.iter().zip(&self.selected).filter(|(_, s)| **s).map(|(r, _)| r.slug.clone()).collect()
        };
        let mut todo: Option<(Op, Vec<String>)> = None;

        let w = pill_width(ui, "Remove selected");
        let rect = Rect::from_min_size(pos2(area.left(), y), vec2(w, PILL_H));
        if pill(ui, rect, "Remove selected", Pill::Ghost, can_act && some_selected) {
            todo = Some((Op::Remove, selected_slugs()));
        }
        let w = pill_width(ui, "Install all");
        let rect = Rect::from_min_size(pos2(area.right() - w, y), vec2(w, PILL_H));
        if pill(ui, rect, "Install all", Pill::Primary, can_act) {
            todo = Some((Op::Install, self.rows.iter().map(|r| r.slug.clone()).collect()));
        }
        let w2 = pill_width(ui, "Install selected");
        let rect = Rect::from_min_size(pos2(rect.left() - 10.0 - w2, y), vec2(w2, PILL_H));
        if pill(ui, rect, "Install selected", Pill::Secondary, can_act && some_selected) {
            todo = Some((Op::Install, selected_slugs()));
        }
        y += PILL_H + 16.0;

        // ----- result -----
        let well = Rect::from_min_max(pos2(area.left(), y), pos2(area.right(), area.bottom().max(y + 64.0)));
        self.draw_outcome(ui, &p, well);

        if let Some((op, slugs)) = todo {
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
        let all = self.selected.iter().all(|s| *s);
        let any = self.selected.iter().any(|s| *s);
        let master = Rect::from_center_size(pos2(left + COL_CHECK, head_cy), vec2(32.0, LIST_HEAD_H - 2.0));
        let resp = ui.interact(master, ui.id().with("select-all"), Sense::click());
        if resp.clicked() && !busy {
            let value = !all;
            self.selected.iter_mut().for_each(|s| *s = value);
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

        let count = self.rows.len();
        for i in 0..count {
            let top = panel.top() + LIST_HEAD_H + ROW_H * i as f32;
            let row = Rect::from_min_max(pos2(panel.left(), top), pos2(panel.right(), top + ROW_H));
            let cy = row.center().y;
            let resp = ui.interact(row, ui.id().with(("row", i)), Sense::click());
            let hot = resp.hovered() && !busy;
            if resp.clicked() && !busy {
                self.selected[i] = !self.selected[i];
            }
            if hot {
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                // stay inside the panel's edge and its rounded bottom corners
                let fill = Rect::from_min_max(row.min + vec2(1.0, 1.0), row.max - vec2(1.0, if i + 1 == count { 1.0 } else { 0.0 }));
                let r = if i + 1 == count { R_PANEL - 1 } else { 0 };
                p.rect_filled(fill, CornerRadius { nw: 0, ne: 0, sw: r, se: r }, PANEL_HOVER);
            }
            if i > 0 {
                p.hline(panel.left() + 20.0..=panel.right() - 20.0, top, edge);
            }

            let status = &self.rows[i];
            let on = self.selected[i];
            checkbox(p, pos2(left + COL_CHECK, cy), if on { Check::On } else { Check::Off }, hot, !busy);
            let name = text_fit(ui, &status.name, medium(14.0), TEXT, COL_TYPE - COL_NAME - 12.0);
            put(p, left + COL_NAME, cy, name);
            let kind = text_fit(ui, &status.kind, regular(12.5), MUTED, COL_STATUS - COL_TYPE - 12.0);
            put(p, left + COL_TYPE, cy, kind);

            // status: a small lamp and the words
            let lamp = pos2(left + COL_STATUS + 3.0, cy);
            let sx = left + COL_STATUS + 16.0;
            match status.status {
                Status::NotInstalled => {
                    p.circle_stroke(lamp, 2.5, line(1.0, FAINT));
                    put(p, sx, cy, text(ui, "Not installed", regular(13.0), MUTED, 0.0));
                }
                Status::Installed => {
                    p.circle_filled(lamp, 3.0, ORANGE);
                    let x = put(p, sx, cy, text(ui, "Installed", medium(13.0), TEXT, 0.0));
                    let version = status.installed_version.as_deref().unwrap_or("version unknown");
                    put(p, x + 7.0, cy, text(ui, version, regular(13.0), MUTED, 0.0));
                }
                Status::UpdateAvailable => {
                    p.circle_stroke(lamp, 2.5, line(1.5, ORANGE));
                    let x = put(p, sx, cy, text(ui, "Update available", medium(13.0), ORANGE, 0.0));
                    let from = status.installed_version.as_deref().unwrap_or("?");
                    let change = format!("{from} → {}", status.available_version);
                    put(p, x + 7.0, cy, text(ui, &change, regular(12.0), MUTED, 0.0));
                }
            }

            // which formats are on disk
            if status.status != Status::NotInstalled {
                let mut right = panel.right() - 20.0;
                for format in Format::ALL.into_iter().rev() {
                    let rect = Rect::from_min_size(pos2(right - CHIP_W, cy - CHIP_H * 0.5), vec2(CHIP_W, CHIP_H));
                    chip(ui, p, rect, format.label(), status.formats.contains(&format));
                    right -= CHIP_W + 6.0;
                }
            }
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
            Tone::Busy => clip.circle_stroke(lamp, 2.5, line(1.5, ORANGE)),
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
        self.poll(ctx);
        // coming back to the window: the folders may have changed behind our back
        let focused = ctx.input(|i| i.focused);
        if focused && !self.was_focused && self.job.is_none() {
            self.refresh();
        }
        self.was_focused = focused;
        egui::CentralPanel::default().frame(egui::Frame::NONE.fill(BG)).show(ctx, |ui| self.draw(ui, ctx));
    }
}
