//! ij-ui: the shared Topology Audio plugin look, Graphite (design/DESIGN.md), for nih-plug + egui
//! editors. Crate and identifier names keep the `ij` prefix: only what users see was rebranded.
pub mod bench;
pub mod link;
pub mod lock;
pub mod mods;
pub mod devtap;
pub mod modui;
pub mod theme;
pub mod widgets;

pub use ij_tap;
pub use nih_plug_egui::{egui, EguiState};
pub use bench::{Analysis, Marker, Pane};
pub use widgets::{background, column, facts, footer, group, row, strip_row, header, header_with_badge, mark, meter, section, paint_dial, short_name, DialScale, Knob, Segmented};

use nih_plug::prelude::{Editor, ParamSetter};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

/// Lock-free f32 for audio -> GUI meter values.
#[derive(Default)]
pub struct AtomicF32(AtomicU32);
impl AtomicF32 {
    pub fn new(v: f32) -> Self {
        Self(AtomicU32::new(v.to_bits()))
    }
    pub fn load(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }
    pub fn store(&self, v: f32) {
        self.0.store(v.to_bits(), Ordering::Relaxed)
    }
}

/// Meter values written by the audio thread (peak-hold with decay is done in the GUI).
pub struct Meters {
    /// current gain reduction in dB (positive number), or NaN for devices without dynamics
    pub gr_db: AtomicF32,
    /// output peak in dBFS over the last block
    pub out_db: AtomicF32,
    /// input peak in dBFS over the last block
    pub in_db: AtomicF32,
    /// largest gain reduction since the editor last read it (the editor resets it to 0), so a
    /// dip shorter than an editor frame still shows in the history
    pub gr_hold: AtomicF32,
    /// host sample rate, 0 before the first `initialize`
    pub sample_rate: AtomicF32,
}
impl Default for Meters {
    fn default() -> Self {
        Self {
            gr_db: AtomicF32::new(f32::NAN),
            out_db: AtomicF32::new(-100.0),
            in_db: AtomicF32::new(-100.0),
            gr_hold: AtomicF32::new(0.0),
            sample_rate: AtomicF32::new(0.0),
        }
    }
}
fn peak_db(l: &[f32], r: &[f32]) -> f32 {
    let pk = l.iter().chain(r.iter()).fold(0.0f32, |m, x| m.max(x.abs()));
    if pk > 1e-5 { 20.0 * pk.log10() } else { -100.0 }
}
impl Meters {
    pub fn set_input_peak(&self, l: &[f32], r: &[f32]) {
        self.in_db.store(peak_db(l, r));
    }
    /// Store the current gain reduction (dB, positive) and keep the largest for the history.
    pub fn set_gr(&self, gr_db: f32) {
        self.gr_db.store(gr_db);
        if gr_db > self.gr_hold.load() {
            self.gr_hold.store(gr_db);
        }
    }
    pub fn set_output_peak(&self, l: &[f32], r: &[f32]) {
        let pk = l.iter().chain(r.iter()).fold(0.0f32, |m, x| m.max(x.abs()));
        self.out_db.store(if pk > 1e-5 { 20.0 * pk.log10() } else { -100.0 });
    }
}

/// Static description of a device shown in the header.
pub struct DeviceInfo {
    pub name: &'static str,
    pub tag: &'static str,
    /// one line shown in the footer
    pub blurb: &'static str,
    pub version: &'static str,
}

struct GuiState {
    gr: f32,
    out: f32,
}

/// Build an editor with the shared frame: theme, header (name, tag, meters), then `body`.
pub fn create_editor<P: Send + Sync + 'static>(
    state: Arc<EguiState>,
    params: Arc<P>,
    meters: Arc<Meters>,
    info: DeviceInfo,
    body: fn(&mut egui::Ui, &ParamSetter, &P),
) -> Option<Box<dyn Editor>> {
    create_editor_linked(state, params, meters, info, body, None)
}

/// [`create_editor`] for a plugin with an ij-link [`link::PluginLink`]: each frame passes hub
/// values to the host, controls show the values in effect, and the header shows "linked" when
/// the hub identifies this instance.
pub fn create_editor_linked<P: Send + Sync + 'static>(
    state: Arc<EguiState>,
    params: Arc<P>,
    meters: Arc<Meters>,
    info: DeviceInfo,
    body: fn(&mut egui::Ui, &ParamSetter, &P),
    link: Option<Arc<link::PluginLink>>,
) -> Option<Box<dyn Editor>> {
    nih_plug_egui::create_egui_editor(
        state,
        GuiState { gr: 0.0, out: -100.0 },
        |ctx, _| {
            theme::apply(ctx);
        },
        move |ctx, setter, st| {
            // meter ballistics: instant attack, ~300 ms visual release
            let gr = meters.gr_db.load();
            let out = meters.out_db.load();
            st.gr = if gr.is_nan() { f32::NAN } else if gr > st.gr || st.gr.is_nan() { gr } else { st.gr * 0.85 + gr * 0.15 };
            st.out = if out > st.out { out } else { (st.out - 1.5).max(out) };
            theme::set_accent(ctx, theme::product_accent(info.name));
            egui::CentralPanel::default()
                .frame(egui::Frame::new().inner_margin(egui::Margin { left: 24, right: 24, top: 18, bottom: 34 }))
                .show(ctx, |ui| {
                    let _scope = link.as_ref().map(|l| {
                        l.gui_frame(setter);
                        l.scope()
                    });
                    let badge = link.as_ref().is_some_and(|l| l.identify_flash()).then_some("Linked");
                    let full = ctx.screen_rect();
                    background(ui, full);
                    footer(ui, full, info.blurb, &format!("Topology Audio  ·  v{}  ·  topologyaudio.com", info.version));
                    // the header shows the model name without the brand ("G-Bus" beside the mark)
                    header_with_badge(ui, short_name(info.name), info.tag, badge, |ui| {
                        meter(ui, "Output", st.out, 48.0, false);
                        if !st.gr.is_nan() {
                            meter(ui, "Gain reduction", st.gr, 20.0, true);
                        }
                    });
                    body(ui, setter, &params);
                });
            ctx.request_repaint_after(std::time::Duration::from_millis(33));
        },
    )
}

/// Re-find link sources twice a second for as long as the instance lives, so a source that
/// loads after this plugin is picked up with the editor closed. One sleeping thread per instance.
pub fn keep_fresh(mods: &Arc<mods::Mods>) {
    // this thread, the probe worker and the plugins' own analysis threads are not joined when the
    // instance goes: the plugin file has to stay loaded under them
    ij_link::pin_module();
    let weak = Arc::downgrade(mods);
    let _ = std::thread::Builder::new().name("topology-links".into()).spawn(move || loop {
        std::thread::sleep(std::time::Duration::from_millis(500));
        match weak.upgrade() {
            Some(m) => {
                if !m.routes().is_empty() {
                    m.refresh();
                }
            }
            None => break,
        }
    });
}

/// Developer aids for host tests, like Spacemaker's `IJ_TAP_PICK` and `IJ_TAP_LOG`. Without the
/// variables this does nothing.
/// - `IJ_MODS_PICK` = `product|parameter id|part of a source name|depth`: an instance of that product
///   that has no routes links that dial to the first live source whose name contains the text.
/// - `IJ_MODS_LOG` = `product|file`: an instance of that product appends each route's level, status
///   and depth to the file ten times a second.
pub fn dev_pick(mods: &Arc<mods::Mods>, product: &'static str) {
    let fields = |key: &str, n: usize| -> Option<Vec<String>> {
        let f: Vec<String> = std::env::var(key).ok()?.split('|').map(|s| s.trim().to_string()).collect();
        (f.len() == n && product.contains(f[0].as_str())).then_some(f)
    };
    let (pick, log) = (fields("IJ_MODS_PICK", 4), fields("IJ_MODS_LOG", 2));
    if pick.is_none() && log.is_none() {
        return;
    }
    let weak = Arc::downgrade(mods);
    let _ = std::thread::Builder::new().name("topology-links-dev".into()).spawn(move || {
        let started = std::time::Instant::now();
        let mut picked = pick.is_none();
        loop {
            std::thread::sleep(std::time::Duration::from_millis(100));
            let Some(m) = weak.upgrade() else { break };
            let routes = m.routes();
            if !picked {
                let f = pick.as_ref().unwrap();
                if !routes.is_empty() {
                    picked = true;
                } else if let Some(src) = m.sources().into_iter().find(|s| !s.is_self && s.name.contains(f[2].as_str())) {
                    if let Some(id) = m.add_link(&f[1], src.id, src.tap, &src.name) {
                        let depth = f[3].parse().unwrap_or(mods::DEFAULT_LINK_DEPTH);
                        m.update(id, |r| r.depth = depth);
                    }
                    picked = true;
                }
            }
            if let Some(l) = &log {
                use std::io::Write;
                if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(&l[1]) {
                    let mut line = format!("{:.1}", started.elapsed().as_secs_f32());
                    for r in &routes {
                        line += &format!(" | {} depth {:.2} level {:.3} {:?}", r.param, r.depth, m.level(r.id), m.status(r.id));
                    }
                    let _ = writeln!(file, "{line}");
                }
            } else if picked {
                break;
            }
        }
    });
}

/// How a device plugin draws its window.
pub enum EditorKind<P, D> {
    /// The first Graphite layout: boxed sections drawn by one `body` function.
    Legacy(fn(&mut egui::Ui, &ParamSetter, &P)),
    /// Bench (topology-brand/ui/BENCH.md): the plugin names its display panes, fills the control
    /// strip and says how to measure its model; the kit draws the window.
    Bench {
        /// the plugin's parameters as DSP settings (runs inside the link scope)
        to_dsp: fn(&P, D) -> D,
        /// the panes of the display well, left to right
        display: fn(&P) -> Vec<bench::Pane>,
        /// the control strip: `group`s of `Knob`s and `Segmented` selectors
        strip: fn(&mut egui::Ui, &ParamSetter, &P),
        /// measure a copy of the model with these settings at this sample rate (probe thread)
        analyze: fn(&D, f32) -> bench::Analysis,
        /// height of the display well, normally `bench::DISPLAY_H`
        display_h: f32,
    },
}

struct BenchState<D: Send + 'static> {
    gr: f32,
    out: f32,
    inp: f32,
    history: VecDeque<(f64, f32)>,
    prober: bench::Prober<D>,
    demo_done: bool,
}

/// Build the editor for either [`EditorKind`]. `base` is the DSP's current settings struct, which
/// `to_dsp` fills in from the parameters.
pub fn create_editor_kind<P: Send + Sync + 'static, D: Copy + PartialEq + Send + Sync + 'static>(
    state: Arc<EguiState>,
    params: Arc<P>,
    meters: Arc<Meters>,
    info: DeviceInfo,
    base: D,
    kind: EditorKind<P, D>,
    link: Option<Arc<link::PluginLink>>,
    mod_ui: Option<modui::ModUi>,
) -> Option<Box<dyn Editor>> {
    let (to_dsp, display, strip, analyze, display_h) = match kind {
        EditorKind::Legacy(body) => return create_editor_linked(state, params, meters, info, body, link),
        EditorKind::Bench { to_dsp, display, strip, analyze, display_h } => (to_dsp, display, strip, analyze, display_h),
    };
    let demo = std::env::var("IJ_MODS_DEMO").ok();
    nih_plug_egui::create_egui_editor(
        state,
        BenchState { gr: 0.0, out: -100.0, inp: -100.0, history: VecDeque::new(), prober: bench::Prober::new(analyze), demo_done: false },
        |ctx, _| {
            theme::apply(ctx);
        },
        move |ctx, setter, st| {
            let now = ctx.input(|i| i.time);
            if let Some(mu) = &mod_ui {
                mu.install(ctx);
                if let (Some(d), false, true) = (&demo, st.demo_done, now > 1.0) {
                    mu.demo(ctx, d == "panel");
                    if d == "link" {
                        ctx.data_mut(|m| m.insert_temp(egui::Id::new("topology_link_panel"), true));
                    }
                    st.demo_done = true;
                }
            }
            // meter ballistics: instant attack, ~300 ms visual release
            let gr = meters.gr_db.load();
            let fall = |shown: f32, v: f32| if v > shown { v } else { (shown - 1.5).max(v) };
            st.gr = if gr.is_nan() { f32::NAN } else if gr > st.gr || st.gr.is_nan() { gr } else { st.gr * 0.85 + gr * 0.15 };
            st.out = fall(st.out, meters.out_db.load());
            st.inp = fall(st.inp, meters.in_db.load());
            if !gr.is_nan() {
                let held = meters.gr_hold.load();
                meters.gr_hold.store(0.0);
                st.history.push_back((now, held.max(0.0)));
                while st.history.front().is_some_and(|h| h.0 < now - bench::HISTORY_S - 0.25) {
                    st.history.pop_front();
                }
            }
            theme::set_accent(ctx, theme::product_accent(info.name));
            egui::CentralPanel::default().frame(egui::Frame::new()).show(ctx, |ui| {
                let _scope = link.as_ref().map(|l| {
                    l.gui_frame(setter);
                    l.scope()
                });
                let badge = link.as_ref().is_some_and(|l| l.identify_flash()).then_some("Identify");
                let full = ctx.screen_rect();
                background(ui, full);
                let rate = meters.sample_rate.load();
                st.prober.update(to_dsp(&params, base), if rate >= 8000.0 { rate } else { 48_000.0 });
                if let (Some(chip), Some(l)) = (bench::header(ui, full, short_name(info.name), info.tag, badge, link.as_ref().map(|l| l.linked())), link.as_ref()) {
                    modui::link_panel(ui, chip, short_name(info.name), l.linked(), &l.id(), mod_ui.as_ref());
                }
                let (dr, sr) = bench::zones(full, display_h);
                let frame = bench::Frame { inp: st.inp, out: st.out, gr: st.gr, history: &st.history, now, analysis: &st.prober.analysis };
                bench::display(ui, dr, &display(&params), &frame);
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(sr).layout(egui::Layout::left_to_right(egui::Align::Min)));
                child.spacing_mut().item_spacing.x = 0.0;
                strip(&mut child, setter, &params);
                let mut facts = Vec::new();
                if rate >= 8000.0 {
                    facts.push(format!("{:.1} kHz", rate / 1000.0));
                }
                facts.push(format!("v{}", info.version));
                bench::status(ui, full, info.blurb, &facts);
            });
            if let Some(mu) = &mod_ui {
                mu.panel(ctx);
            }
            ctx.request_repaint_after(std::time::Duration::from_millis(33));
        },
    )
}

/// A Bench window whose display is drawn by the plugin, for a view no shared pane covers
/// (Spacemaker's cut-by-band display). Header, the well with its level meters, the control strip,
/// the status line and the dial menus are still the kit's.
#[allow(clippy::too_many_arguments)]
pub fn create_editor_custom<P: Send + Sync + 'static>(
    state: Arc<EguiState>,
    params: Arc<P>,
    meters: Arc<Meters>,
    info: DeviceInfo,
    display_h: f32,
    display: fn(&mut egui::Ui, egui::Rect, &P),
    strip: fn(&mut egui::Ui, &ParamSetter, &P),
    link: Option<Arc<link::PluginLink>>,
    mod_ui: Option<modui::ModUi>,
) -> Option<Box<dyn Editor>> {
    let demo = std::env::var("IJ_MODS_DEMO").ok();
    nih_plug_egui::create_egui_editor(
        state,
        (false, -100.0f32, -100.0f32),
        |ctx, _| {
            theme::apply(ctx);
        },
        move |ctx, setter, st| {
            let now = ctx.input(|i| i.time);
            if let Some(mu) = &mod_ui {
                mu.install(ctx);
                if let (Some(d), false, true) = (&demo, st.0, now > 1.0) {
                    mu.demo(ctx, d == "panel");
                    if d == "link" {
                        ctx.data_mut(|m| m.insert_temp(egui::Id::new("topology_link_panel"), true));
                    }
                    st.0 = true;
                }
            }
            let fall = |shown: f32, v: f32| if v > shown { v } else { (shown - 1.5).max(v) };
            st.1 = fall(st.1, meters.in_db.load());
            st.2 = fall(st.2, meters.out_db.load());
            theme::set_accent(ctx, theme::product_accent(info.name));
            egui::CentralPanel::default().frame(egui::Frame::new()).show(ctx, |ui| {
                let _scope = link.as_ref().map(|l| {
                    l.gui_frame(setter);
                    l.scope()
                });
                let badge = link.as_ref().is_some_and(|l| l.identify_flash()).then_some("Identify");
                let full = ctx.screen_rect();
                background(ui, full);
                if let (Some(chip), Some(l)) = (bench::header(ui, full, short_name(info.name), info.tag, badge, link.as_ref().map(|l| l.linked())), link.as_ref()) {
                    modui::link_panel(ui, chip, short_name(info.name), l.linked(), &l.id(), mod_ui.as_ref());
                }
                let (dr, sr) = bench::zones(full, display_h);
                let radius = egui::CornerRadius::same(theme::R_PANEL);
                ui.painter().rect_filled(dr, radius, theme::BG_DEEP);
                let split = dr.right() - 118.0;
                let own = egui::Rect::from_min_max(dr.min, egui::pos2(split, dr.bottom()));
                let mut dui = ui.new_child(egui::UiBuilder::new().max_rect(own));
                display(&mut dui, own, &params);
                bench::levels(ui, egui::Rect::from_min_max(egui::pos2(split, dr.top()), dr.max), st.1, st.2);
                ui.painter().vline(split, dr.y_range(), egui::Stroke::new(1.0_f32, theme::EDGE));
                ui.painter().rect_stroke(dr, radius, egui::Stroke::new(1.0_f32, theme::EDGE), egui::StrokeKind::Inside);
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(sr).layout(egui::Layout::left_to_right(egui::Align::Min)));
                child.spacing_mut().item_spacing.x = 0.0;
                strip(&mut child, setter, &params);
                let rate = meters.sample_rate.load();
                let mut facts = Vec::new();
                if rate >= 8000.0 {
                    facts.push(format!("{:.1} kHz", rate / 1000.0));
                }
                facts.push(format!("v{}", info.version));
                bench::status(ui, full, info.blurb, &facts);
            });
            if let Some(mu) = &mod_ui {
                mu.panel(ctx);
            }
            ctx.request_repaint_after(std::time::Duration::from_millis(33));
        },
    )
}

/// Generates the nih-plug boilerplate shared by every Ironjaw device plugin.
///
/// The params type must have an `editor: Arc<EguiState>` field and a
/// `fn to_dsp(&self, base: $dsp_params) -> $dsp_params` method, which should read parameters with
/// `.eff()` (`ij_ui::link::Eff`) instead of `.value()` so values set by a hub (ij-link) reach the
/// DSP while the editor is closed. The DSP type must provide
/// `p`, `prepare`, `set_params`, `reset`, `process(&mut [f32], &mut [f32])`, `latency()`, `gr_db()`.
#[macro_export]
macro_rules! ij_device_plugin {
    (
        plugin: $plugin:ident, params: $params:ty, dsp: $dsp:ty, dsp_params: $dp:ty,
        name: $name:literal, tag: $tag:literal, blurb: $blurb:literal, clap_id: $clap_id:literal, description: $desc:literal,
        vst3_id: $vst3_id:literal, clap_features: [$($cf:expr),*], vst3_categories: [$($vc:expr),*],
        body: $body:expr
    ) => {
        $crate::ij_device_plugin! { @impl
            plugin: $plugin, params: $params, dsp: $dsp, dsp_params: $dp,
            name: $name, tag: $tag, blurb: $blurb, clap_id: $clap_id, description: $desc,
            vst3_id: $vst3_id, clap_features: [$($cf),*], vst3_categories: [$($vc),*],
            kind: ($crate::EditorKind::<$params, $dp>::Legacy($body))
        }
    };
    // Bench window: display panes, control strip and the measurement of the model
    (
        plugin: $plugin:ident, params: $params:ty, dsp: $dsp:ty, dsp_params: $dp:ty,
        name: $name:literal, tag: $tag:literal, blurb: $blurb:literal, clap_id: $clap_id:literal, description: $desc:literal,
        vst3_id: $vst3_id:literal, clap_features: [$($cf:expr),*], vst3_categories: [$($vc:expr),*],
        display_h: $dh:expr, display: $display:expr, strip: $strip:expr, analyze: $analyze:expr
    ) => {
        $crate::ij_device_plugin! { @impl
            plugin: $plugin, params: $params, dsp: $dsp, dsp_params: $dp,
            name: $name, tag: $tag, blurb: $blurb, clap_id: $clap_id, description: $desc,
            vst3_id: $vst3_id, clap_features: [$($cf),*], vst3_categories: [$($vc),*],
            kind: ($crate::EditorKind::<$params, $dp>::Bench {
                to_dsp: |p: &$params, b: $dp| p.to_dsp(b),
                display: $display, strip: $strip, analyze: $analyze, display_h: $dh,
            })
        }
    };
    (@impl
        plugin: $plugin:ident, params: $params:ty, dsp: $dsp:ty, dsp_params: $dp:ty,
        name: $name:literal, tag: $tag:literal, blurb: $blurb:literal, clap_id: $clap_id:literal, description: $desc:literal,
        vst3_id: $vst3_id:literal, clap_features: [$($cf:expr),*], vst3_categories: [$($vc:expr),*],
        kind: ($kind:expr)
    ) => {
        pub struct $plugin {
            params: ::std::sync::Arc<$params>,
            meters: ::std::sync::Arc<$crate::Meters>,
            dsp: Box<$dsp>,
            last: Option<$dp>,
            link: ::std::sync::Arc<$crate::link::PluginLink>,
            link_params: ::std::sync::Arc<$crate::link::LinkParams>,
            link_audio: $crate::link::LinkAudio,
            mods: ::std::sync::Arc<$crate::mods::Mods>,
        }
        impl Default for $plugin {
            fn default() -> Self {
                let params = ::std::sync::Arc::new(<$params>::default());
                let meters = ::std::sync::Arc::new($crate::Meters::default());
                let link = $crate::link::PluginLink::new($clap_id, $name, env!("CARGO_PKG_VERSION"), params.clone(), Some(meters.clone()));
                // to_dsp reads parameters through .eff() (see link.rs), so hub values reach the DSP
                link.set_reads_overrides(true);
                // per-dial links to other instances and humanize: read through .eff() as well
                let mods = $crate::mods::Mods::new(params.clone());
                $crate::keep_fresh(&mods);
                $crate::dev_pick(&mods, $name);
                let link_params = $crate::link::LinkParams::with_mods(params.clone(), link.clone(), mods.clone());
                let link_audio = link.audio();
                Self { params, meters, dsp: Box::default(), last: None, link, link_params, link_audio, mods }
            }
        }
        impl Plugin for $plugin {
            const NAME: &'static str = $name;
            const VENDOR: &'static str = $crate::VENDOR;
            const URL: &'static str = $crate::URL;
            const EMAIL: &'static str = "";
            const VERSION: &'static str = env!("CARGO_PKG_VERSION");
            const AUDIO_IO_LAYOUTS: &'static [AudioIOLayout] = &[AudioIOLayout {
                main_input_channels: NonZeroU32::new(2),
                main_output_channels: NonZeroU32::new(2),
                ..AudioIOLayout::const_default()
            }];
            type SysExMessage = ();
            type BackgroundTask = ();
            fn params(&self) -> ::std::sync::Arc<dyn Params> {
                self.link_params.clone()
            }
            fn editor(&mut self, _: AsyncExecutor<Self>) -> Option<Box<dyn Editor>> {
                $crate::create_editor_kind(
                    self.params.editor.clone(),
                    self.params.clone(),
                    self.meters.clone(),
                    $crate::DeviceInfo { name: $name, tag: $tag, blurb: $blurb, version: env!("CARGO_PKG_VERSION") },
                    self.dsp.p,
                    $kind,
                    Some(self.link.clone()),
                    Some($crate::modui::ModUi::new(self.mods.clone(), &*self.params)),
                )
            }
            fn filter_state(state: &mut $crate::link::PluginState) {
                $crate::link::filter_state(state);
            }
            fn initialize(&mut self, _: &AudioIOLayout, cfg: &BufferConfig, ctx: &mut impl InitContext<Self>) -> bool {
                // same order as the C++ tools: params, prepare, set_params, reset
                let p = {
                    let _scope = self.link.scope();
                    self.params.to_dsp(self.dsp.p)
                };
                self.dsp.p = p;
                self.dsp.prepare(cfg.sample_rate as f64);
                self.dsp.set_params(p);
                self.dsp.reset();
                self.last = Some(p);
                ctx.set_latency_samples(self.dsp.latency() as u32);
                self.meters.sample_rate.store(cfg.sample_rate);
                self.link.activate(ctx.plugin_api(), cfg.sample_rate, self.dsp.latency() as u32);
                // the same instance id on the control link and on the audio taps
                let id = self.link.id().parse().unwrap_or($crate::ij_tap::InstanceId::NONE);
                self.mods.prepare(cfg.sample_rate, id, $crate::short_name($name));
                self.mods.set_offline(cfg.process_mode == ProcessMode::Offline);
                self.mods.snap();
                true
            }
            fn reset(&mut self) {
                self.dsp.reset();
                self.mods.snap();
            }
            fn process(&mut self, buffer: &mut Buffer, _: &mut AuxiliaryBuffers, ctx: &mut impl ProcessContext<Self>) -> ProcessStatus {
                const NO_TIME: i64 = $crate::ij_tap::NO_TIME;
                let time = {
                    let t = ctx.transport();
                    if t.playing { t.pos_samples().unwrap_or(NO_TIME) } else { NO_TIME }
                };
                let ch = buffer.as_slice();
                if ch.len() < 2 {
                    return ProcessStatus::Normal;
                }
                self.link_audio.input(&*ch);
                let (l, r) = ch.split_at_mut(1);
                let (l, r) = (&mut l[0][..], &mut r[0][..]);
                let metering = self.params.editor.is_open() || self.link.linked();
                if metering {
                    self.meters.set_input_peak(l, r);
                }
                // this instance's input and output are taps any other Topology plugin can link to
                self.mods.publish_in(l, r, time);
                // With a link or humanize route in effect the block runs in chunks of 64 samples so
                // a modulated control moves smoothly, and while a dial change glides to its new value
                // (mods.rs, dial smoothing) in chunks of 16; otherwise in one piece, exactly as before.
                let n = l.len();
                let mut at = 0;
                loop {
                    let gliding = {
                        let _scope = self.link.scope();
                        self.mods.glide_begin()
                    };
                    let moving = self.mods.active();
                    let len = if gliding {
                        (n - at).min($crate::mods::GLIDE_CHUNK)
                    } else if moving {
                        (n - at).min(64)
                    } else {
                        n - at
                    };
                    if moving {
                        self.mods.advance(len, if time == NO_TIME { NO_TIME } else { time + at as i64 });
                    }
                    let p = {
                        let _scope = self.link.scope();
                        let _mods = self.mods.scope();
                        self.params.to_dsp(self.dsp.p)
                    };
                    if self.last != Some(p) {
                        let lat = self.dsp.latency();
                        self.dsp.set_params(p);
                        self.last = Some(p);
                        if self.dsp.latency() != lat {
                            ctx.set_latency_samples(self.dsp.latency() as u32);
                            self.link.set_latency(self.dsp.latency() as u32);
                        }
                    }
                    self.dsp.process(&mut l[at..at + len], &mut r[at..at + len]);
                    if gliding {
                        self.mods.glide_advance(len);
                    }
                    at += len;
                    if at >= n {
                        break;
                    }
                }
                self.mods.publish_out(l, r, if time == NO_TIME { NO_TIME } else { time - self.dsp.latency() as i64 });
                self.link_audio.output(&[&l[..], &r[..]]);
                if metering {
                    self.meters.set_gr(self.dsp.gr_db());
                    self.meters.set_output_peak(l, r);
                }
                ProcessStatus::Normal
            }
        }
        impl ClapPlugin for $plugin {
            const CLAP_ID: &'static str = $clap_id;
            const CLAP_DESCRIPTION: Option<&'static str> = Some($desc);
            const CLAP_MANUAL_URL: Option<&'static str> = None;
            const CLAP_SUPPORT_URL: Option<&'static str> = None;
            const CLAP_FEATURES: &'static [ClapFeature] = &[ClapFeature::AudioEffect, ClapFeature::Stereo $(, $cf)*];
        }
        impl Vst3Plugin for $plugin {
            const VST3_CLASS_ID: [u8; 16] = *$vst3_id;
            const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] = &[Vst3SubCategory::Fx $(, $vc)*];
        }
        nih_export_clap!($plugin);
        nih_export_vst3!($plugin);
    };
}

/// Vendor shown by hosts. Plugin names, VST3 class ids and CLAP ids are unchanged, so existing
/// projects and presets keep loading.
pub const VENDOR: &str = "Topology Audio";
pub const URL: &str = "https://topologyaudio.com";


/// Parameter constructors with the shared value formatting.
pub mod params {
    use nih_plug::prelude::*;
    use std::sync::Arc;
    pub fn db(name: &str, def: f32, min: f32, max: f32) -> FloatParam {
        FloatParam::new(name, def, FloatRange::Linear { min, max })
            .with_unit(" dB")
            .with_value_to_string(formatters::v2s_f32_rounded(1))
    }
    pub fn percent(name: &str, def: f32) -> FloatParam {
        FloatParam::new(name, def, FloatRange::Linear { min: 0.0, max: 100.0 })
            .with_unit(" %")
            .with_value_to_string(formatters::v2s_f32_rounded(0))
    }
    /// Unitless dial (0..10 style hardware scales).
    pub fn dial(name: &str, def: f32, min: f32, max: f32) -> FloatParam {
        FloatParam::new(name, def, FloatRange::Linear { min, max }).with_value_to_string(formatters::v2s_f32_rounded(1))
    }
    /// Skewed range whose midpoint sits at `centre` (JUCE setSkewForCentre equivalent).
    pub fn centred(name: &str, def: f32, min: f32, max: f32, centre: f32) -> FloatParam {
        let factor = (0.5f32).ln() / ((centre - min) / (max - min)).ln();
        FloatParam::new(name, def, FloatRange::Skewed { min, max, factor })
    }
    /// A frequency dial whose lowest setting reads "Off" (shown as "Off" below 20 Hz, else "120 Hz").
    /// Typing "120", "120 Hz", "1.2k" or "1.2 kHz" lands on that frequency and "off" on the minimum;
    /// without this a host that sends the displayed text ("120 Hz") got the maximum.
    pub fn hz_or_off(param: FloatParam, min: f32) -> FloatParam {
        param
            .with_value_to_string(Arc::new(|v| if v < 20.0 { "Off".into() } else { format!("{v:.0} Hz") }))
            .with_string_to_value(Arc::new(move |s| parse_hz(s).or_else(|| s.trim().eq_ignore_ascii_case("off").then_some(min))))
    }
    /// "120", "120 Hz", "1.2k", "1.2 kHz" -> Hz.
    pub fn parse_hz(s: &str) -> Option<f32> {
        let t = s.trim().to_ascii_lowercase();
        let num: String = t.chars().take_while(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '+')).collect();
        let unit = t[num.len()..].trim();
        let scale = match unit {
            "" | "hz" => 1.0,
            "k" | "khz" => 1000.0,
            _ => return None,
        };
        num.parse::<f32>().ok().filter(|v| v.is_finite()).map(|v| v * scale)
    }
    pub fn editor(w: u32, h: u32) -> Arc<nih_plug_egui::EguiState> {
        nih_plug_egui::EguiState::from_size(w, h)
    }
}

#[cfg(test)]
mod params_tests {
    use super::params::*;
    use nih_plug::prelude::*;

    #[test]
    fn a_typed_frequency_lands_where_it_says() {
        let p = hz_or_off(centred("SC Filter", 0.0, 0.0, 500.0, 120.0), 0.0);
        let typed = |s: &str| p.string_to_normalized_value(s).map(|n| p.preview_plain(n));
        for (text, hz) in [("120 Hz", 120.0), ("120", 120.0), ("120hz", 120.0), ("0.3k", 300.0), ("0.3 kHz", 300.0), ("Off", 0.0), ("off", 0.0)] {
            let got = typed(text).unwrap_or_else(|| panic!("{text:?} refused"));
            assert!((got - hz).abs() < 0.01, "{text:?} -> {got}");
        }
        // what the dial shows reads back as the same value
        for n in [0.25, 0.5, 0.75, 1.0] {
            let shown = p.normalized_value_to_string(n, true);
            let back = typed(&shown).unwrap();
            assert!((back - p.preview_plain(n)).abs() < 0.6, "{shown} -> {back}");
        }
        assert!(typed("loud").is_none() && typed("12 dB").is_none());
    }
}
