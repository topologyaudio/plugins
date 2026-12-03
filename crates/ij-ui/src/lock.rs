//! The lock screen of a premium Topology plugin, and the small "renews soon" note.
//!
//! # Policy (the same for every premium plugin)
//! An unlicensed premium plugin still loads its saved state and keeps processing audio, so old
//! projects never break. Only the editor is covered, by `lock_overlay`. Do not mute, add noise
//! or time out. The lock is a plain, friendly reminder for honest users: the code is GPL, and
//! there are no anti-tamper tricks here.
//!
//! # Use
//! In the editor's draw callback (never on the audio thread), after the normal UI, with the
//! plugin's own product id:
//! ```ignore
//! let status = ij_license::load(ij_license::products::PULSAR); // cheap: the file is re-read about every 30 s, off this thread
//! ij_ui::lock::lock_overlay(ui, &status, ij_ui::lock::LockInfo { plugin_name: "Topology Pulsar" });
//! if let Some(note) = ij_ui::lock::renewal_note(&status) { /* draw it in the footer */ }
//! ```
//! The free plugins do not call any of this.
use crate::theme::*;
use crate::widgets::spaced;
use ij_license::Status;
use nih_plug_egui::egui::{
    self, pos2, text::LayoutJob, vec2, Color32, CornerRadius, CursorIcon, FontId, Id, Order, Rect, Sense, Stroke,
    StrokeKind, TextFormat, Ui,
};

pub struct LockInfo<'a> {
    /// "Topology Example" (shown without the "IronJaw " prefix, like the plugin header)
    pub plugin_name: &'a str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockAction {
    /// licensed: nothing was drawn
    Unlocked,
    /// the licence file is still being read for the first time (off the editor thread): nothing
    /// was drawn and a repaint is asked for; treat the editor as locked for this frame
    Checking,
    /// the overlay is showing
    Locked,
    /// the button was pressed this frame: the Topology Launcher is being looked up and started on
    /// a background thread
    LauncherStarted,
    /// the launcher was looked for (after an earlier press) and is not on this computer: the
    /// overlay shows where to download it
    LauncherMissing,
}

/// The one sentence for a state, or none when the plugin is licensed.
pub fn lock_message(status: &Status) -> Option<&'static str> {
    match status {
        Status::Licensed { .. } | Status::Checking => None,
        Status::Missing => {
            Some("This is a premium Topology plugin. Sign in with Patreon in the Topology Launcher to unlock it.")
        }
        Status::Expired { .. } => {
            Some("Your licence needs renewing. Open the Topology Launcher while online and it renews itself.")
        }
        Status::NotIncluded => Some(
            "Your membership does not include this plugin. Open the Topology Launcher to see what it includes.",
        ),
        Status::ClockBehind => Some(
            "This computer's clock is behind, so the licence cannot be checked. Set the correct date and time in Windows.",
        ),
        Status::Invalid => Some(
            "The licence file on this computer could not be read. Open the Topology Launcher and sign in again.",
        ),
    }
}

/// A footer note for a licence that runs out within a week; none otherwise (also none when not
/// licensed: then the overlay says what to do).
pub fn renewal_note(status: &Status) -> Option<String> {
    match status {
        Status::Licensed { days_left, .. } if *days_left <= 7 => {
            let days = if *days_left == 1 { "1 day left".to_string() } else { format!("{days_left} days left") };
            Some(format!("Licence renews when you open the Topology Launcher ({days})"))
        }
        _ => None,
    }
}

/// Start the Topology Launcher (the path it recorded for itself the last time it ran).
///
/// Nothing here touches the disk on the calling thread: reading the record, checking that the
/// exe is still there and starting it all happen on a short-lived background thread, so a slow
/// or unreachable path (a network drive that went away) can never stall a plugin editor. The
/// return value only says that the request was handed over; use `open_launcher_then` to hear
/// about a launcher that is not there.
pub fn open_launcher() -> bool {
    open_launcher_then(|| {})
}

/// Like `open_launcher`; `on_missing` is called (on the background thread) when the launcher is
/// not known, no longer there, or could not be started.
pub fn open_launcher_then(on_missing: impl FnOnce() + Send + 'static) -> bool {
    match ij_license::user_dir() {
        Some(dir) => start_recorded(dir.join("launcher.json"), on_missing),
        None => {
            on_missing();
            true
        }
    }
}

/// The background part: `record` is the launcher's own `launcher.json`.
fn start_recorded(record: std::path::PathBuf, on_missing: impl FnOnce() + Send + 'static) -> bool {
    std::thread::Builder::new()
        .name("ij-open-launcher".into())
        .spawn(move || {
            let started = ij_license::launcher_exe_from(&record).is_some_and(|exe| std::process::Command::new(exe).spawn().is_ok());
            if !started {
                on_missing();
            }
        })
        .is_ok()
}

/// Cover the editor when the plugin is not licensed. Draws nothing and returns `Unlocked` when
/// it is. Everything under the overlay stops taking clicks; the audio side is not touched.
pub fn lock_overlay(ui: &mut Ui, status: &Status, info: LockInfo) -> LockAction {
    if *status == Status::Checking {
        // the first read of the licence file is under way on another thread: look again shortly
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
        return LockAction::Checking;
    }
    let Some(message) = lock_message(status) else { return LockAction::Unlocked };
    let ctx = ui.ctx().clone();
    let full = ctx.screen_rect();
    let id = Id::new("ij_lock_overlay");
    let missing_id = id.with("launcher_missing");
    let mut action = LockAction::Locked;

    egui::Area::new(id).order(Order::Foreground).fixed_pos(full.min).show(&ctx, |ui| {
        // one widget over the whole editor swallows every click and drag meant for what is below
        let (cover, _) = ui.allocate_exact_size(full.size(), Sense::click_and_drag());
        let p = ui.painter().clone();
        // flat dim of the same matte grey: the controls stay faintly visible, nothing glows
        p.rect_filled(cover, CornerRadius::ZERO, tint(Color32::from_rgb(0x10, 0x12, 0x14), 236));

        let width = (cover.width() - 48.0).clamp(240.0, 440.0);
        let inner = width - 56.0;
        let mut job = LayoutJob::default();
        job.wrap.max_width = inner;
        job.append(
            message,
            0.0,
            TextFormat { font_id: FontId::new(13.0, egui::FontFamily::Proportional), color: TEXT, line_height: Some(19.0), ..Default::default() },
        );
        let text = ui.fonts(|f| f.layout_job(job));
        let launcher_missing = ctx.data(|d| d.get_temp::<bool>(missing_id)).unwrap_or(false);

        let height = 28.0 + 12.0 + 26.0 + 14.0 + text.size().y + 20.0 + 36.0 + if launcher_missing { 30.0 } else { 0.0 } + 26.0;
        let card = Rect::from_center_size(cover.center(), vec2(width, height.min(cover.height() - 16.0)));
        p.rect(card, CornerRadius::same(R_PANEL), PANEL, Stroke::new(1.0_f32, EDGE), StrokeKind::Inside);

        let left = card.left() + 28.0;
        let mut y = card.top() + 28.0;
        let wordmark = spaced(ui, "TOPOLOGY AUDIO", FontId::new(9.5, medium()), MUTED, 0.26);
        p.galley(pos2(left, y), wordmark, MUTED);
        y += 12.0 + 6.0;
        let name = crate::widgets::short_name(info.plugin_name);
        let title = ui.fonts(|f| f.layout_no_wrap(name.to_string(), title_font(), TEXT));
        let title_w = title.size().x;
        p.galley(pos2(left, y), title, TEXT);
        // the same outlined tag the plugin header uses
        let tag = spaced(ui, "PREMIUM", FontId::new(9.5, medium()), MUTED, 0.12);
        let tag_rect = Rect::from_min_size(pos2(left + title_w + 10.0, y + 5.0), tag.size() + vec2(18.0, 9.0));
        p.rect_filled(tag_rect, CornerRadius::same(R_CONTROL), BG_DEEP);
        p.rect_stroke(tag_rect, CornerRadius::same(R_CONTROL), Stroke::new(1.0_f32, EDGE), StrokeKind::Inside);
        p.galley(tag_rect.center() - tag.size() * 0.5, tag, MUTED);
        y += 26.0 + 14.0;
        let text_h = text.size().y;
        p.galley(pos2(left, y), text, TEXT);
        y += text_h + 20.0;

        // the one orange button
        let label = ui.fonts(|f| f.layout_no_wrap("Open Topology Launcher".to_string(), FontId::new(13.0, medium()), BG_DEEP));
        let button = Rect::from_min_size(pos2(left, y), vec2(label.size().x + 44.0, 36.0));
        let resp = ui.interact(button, id.with("open"), Sense::click());
        if resp.hovered() {
            ctx.set_cursor_icon(CursorIcon::PointingHand);
        }
        p.rect_filled(button, CornerRadius::same(R_CONTROL), if resp.hovered() { ORANGE_HI } else { ORANGE });
        p.galley(button.center() - label.size() * 0.5, label, BG_DEEP);
        if launcher_missing {
            action = LockAction::LauncherMissing;
        }
        if resp.clicked() {
            // The lookup and the start run on a background thread (see `open_launcher`); if the
            // launcher turns out not to be there, that thread sets the flag and asks for a repaint.
            let later = ctx.clone();
            open_launcher_then(move || {
                later.data_mut(|d| d.insert_temp(missing_id, true));
                later.request_repaint();
            });
            action = LockAction::LauncherStarted;
        }
        if launcher_missing {
            let help = format!("The launcher was not found on this computer. Get it at {}", ij_license::DOWNLOAD_PAGE);
            let mut job = LayoutJob::default();
            job.wrap.max_width = inner;
            job.append(&help, 0.0, TextFormat { font_id: FontId::new(11.5, egui::FontFamily::Proportional), color: MUTED, ..Default::default() });
            let g = ui.fonts(|f| f.layout_job(job));
            p.galley(pos2(left, y + 36.0 + 12.0), g, MUTED);
        }
    });
    action
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::mpsc, time::Duration};

    #[test]
    fn the_launcher_is_looked_up_and_started_off_the_calling_thread() {
        let dir = std::env::temp_dir().join(format!("ij-ui-lock-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let record = dir.join("launcher.json");
        let caller = std::thread::current().id();

        // no record, a record naming an exe that is gone, and one naming a path on a server
        // that does not answer: the caller gets its answer at once every time, and "missing"
        // arrives later from another thread
        let cases = [
            None,
            Some(format!(r#"{{ "exe": {:?} }}"#, dir.join("gone.exe").to_string_lossy())),
            Some(r#"{ "exe": "\\\\ij-no-such-host.invalid\\share\\Topology Launcher.exe" }"#.to_string()),
        ];
        for content in cases {
            match &content {
                Some(text) => std::fs::write(&record, text).unwrap(),
                None => {
                    let _ = std::fs::remove_file(&record);
                }
            }
            let (tx, rx) = mpsc::channel();
            let began = std::time::Instant::now();
            assert!(start_recorded(record.clone(), move || tx.send(std::thread::current().id()).unwrap()));
            assert!(began.elapsed() < Duration::from_millis(250), "the call itself took {:?} for {content:?}", began.elapsed());
            let reporter = rx.recv_timeout(Duration::from_secs(60)).expect("missing was never reported");
            assert_ne!(reporter, caller, "the lookup ran on the calling thread");
        }

        // a launcher that is there is started, and "missing" is not reported
        #[cfg(windows)]
        {
            let exe = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32").join("whoami.exe");
            std::fs::write(&record, format!(r#"{{ "exe": {:?} }}"#, exe.to_string_lossy())).unwrap();
            let (tx, rx) = mpsc::channel::<()>();
            assert!(start_recorded(record.clone(), move || tx.send(()).unwrap()));
            // the sender is dropped unused when the thread ends: that is the "started" outcome
            assert_eq!(rx.recv_timeout(Duration::from_secs(30)), Err(mpsc::RecvTimeoutError::Disconnected));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn each_state_has_its_sentence() {
        assert_eq!(lock_message(&Status::Licensed { until: 10, days_left: 3 }), None);
        assert_eq!(lock_message(&Status::Checking), None);
        assert_eq!(
            lock_message(&Status::Missing).unwrap(),
            "This is a premium Topology plugin. Sign in with Patreon in the Topology Launcher to unlock it."
        );
        assert_eq!(
            lock_message(&Status::Expired { since: 5 }).unwrap(),
            "Your licence needs renewing. Open the Topology Launcher while online and it renews itself."
        );
        assert_eq!(
            lock_message(&Status::Invalid).unwrap(),
            "The licence file on this computer could not be read. Open the Topology Launcher and sign in again."
        );
        assert_eq!(
            lock_message(&Status::NotIncluded).unwrap(),
            "Your membership does not include this plugin. Open the Topology Launcher to see what it includes."
        );
        assert_eq!(
            lock_message(&Status::ClockBehind).unwrap(),
            "This computer's clock is behind, so the licence cannot be checked. Set the correct date and time in Windows."
        );
        // and the download address in the "launcher not found" line is the Topology site
        assert_eq!(ij_license::DOWNLOAD_PAGE, "https://topologyaudio.com/download/");
    }

    #[test]
    fn the_renewal_note_shows_only_in_the_last_week() {
        let licensed = |days_left| Status::Licensed { until: 0, days_left };
        assert_eq!(renewal_note(&licensed(30)), None);
        assert_eq!(renewal_note(&licensed(8)), None);
        assert_eq!(renewal_note(&licensed(7)).unwrap(), "Licence renews when you open the Topology Launcher (7 days left)");
        assert_eq!(renewal_note(&licensed(1)).unwrap(), "Licence renews when you open the Topology Launcher (1 day left)");
        assert_eq!(renewal_note(&licensed(0)).unwrap(), "Licence renews when you open the Topology Launcher (0 days left)");
        for locked in [Status::Missing, Status::Invalid, Status::Expired { since: 1 }, Status::NotIncluded, Status::ClockBehind, Status::Checking] {
            assert_eq!(renewal_note(&locked), None);
        }
        // a one-time purchase that never runs out never shows the note
        assert_eq!(renewal_note(&licensed(u32::MAX)), None);
    }

    #[test]
    fn the_overlay_draws_only_when_locked() {
        let ctx = egui::Context::default();
        crate::theme::apply(&ctx);
        let mut seen = Vec::new();
        for status in [
            Status::Licensed { until: 10, days_left: 20 },
            Status::Missing,
            Status::Expired { since: 1 },
            Status::Invalid,
            Status::NotIncluded,
            Status::ClockBehind,
            Status::Checking,
        ] {
            let _ = ctx.run(egui::RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(720.0, 360.0))), ..Default::default() }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    seen.push(lock_overlay(ui, &status, LockInfo { plugin_name: "Topology Example" }));
                });
            });
        }
        assert_eq!(seen[0], LockAction::Unlocked);
        assert!(seen[1..6].iter().all(|a| *a == LockAction::Locked), "{seen:?}");
        // still reading: nothing drawn, not unlocked either (a plugin keeps shortcuts off for that frame)
        assert_eq!(seen[6], LockAction::Checking);
    }
}
