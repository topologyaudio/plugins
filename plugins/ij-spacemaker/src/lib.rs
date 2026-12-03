#![allow(semicolon_in_expressions_from_non_local_macros)] // upstream vst3-sys vtable macro
//! IronJaw Spacemaker: a dynamic EQ that carves room for a key. Put it on the track that should make room and route the
//! lead (vocal, kick, voice-over) into its sidechain, or switch the key to Self to tame the track's own peaks.
//! See dsp.rs for the engine.
pub mod dsp;

use dsp::{Engine, Monitor, Target, BAND_CHOICES, MAX_BANDS};
use ij_ui::egui::{self, pos2, vec2, Align2, Color32, CornerRadius, FontId, Rect, Sense, Stroke, StrokeKind};
use ij_ui::theme::*;
use ij_ui::widgets::spaced;
use ij_ui::{section, AtomicF32, EguiState, Knob, Segmented};
use nih_plug::prelude::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

const EDITOR_W: u32 = 998;
const EDITOR_H: u32 = 734;
const DISPLAY_H: f32 = 214.0;
/// LED rows of the band display: cut hangs from the top (2 dB each), key level stands below (10 dB each).
const CUT_ROWS: usize = 12;
const CUT_DB_PER_ROW: f32 = 2.0;
const KEY_ROWS: usize = 6;
const KEY_FLOOR_DB: f32 = -60.0;
const KEY_DB_PER_ROW: f32 = 10.0;

/// Per-band numbers the audio thread hands to the editor.
pub struct BandMeters {
    n: AtomicUsize,
    cut: [AtomicF32; MAX_BANDS],
    key: [AtomicF32; MAX_BANDS],
    freq: [AtomicF32; MAX_BANDS],
}

impl Default for BandMeters {
    fn default() -> Self {
        let d = dsp::Params::default();
        let (f, _) = dsp::layout(d.low_hz, d.high_hz, d.bands, 48_000.0);
        Self {
            n: AtomicUsize::new(d.bands),
            cut: std::array::from_fn(|_| AtomicF32::new(0.0)),
            key: std::array::from_fn(|_| AtomicF32::new(-200.0)),
            freq: std::array::from_fn(|i| AtomicF32::new(f[i] as f32)),
        }
    }
}

// ---------- parameters ----------

/// A parameter stored as a 0..1 position on a logarithmic scale and shown in its real unit.
fn log_param(name: &str, min: f32, max: f32, default: f32, fmt: fn(f32) -> String) -> FloatParam {
    let span = (max / min).ln();
    FloatParam::new(name, (default / min).ln() / span, FloatRange::Linear { min: 0.0, max: 1.0 })
        .with_value_to_string(Arc::new(move |n| fmt(min * (n * span).exp())))
        .with_string_to_value(Arc::new(move |s| parse_number(s).map(|v| ((v.clamp(min, max) / min).ln() / span).clamp(0.0, 1.0))))
}

fn from_log(n: f32, min: f32, max: f32) -> f64 {
    (min as f64) * ((n.clamp(0.0, 1.0) as f64) * ((max / min) as f64).ln()).exp()
}

/// "250", "250 Hz", "2.5k", "2.5 kHz", "30 ms" -> number in the base unit.
fn parse_number(s: &str) -> Option<f32> {
    let t = s.trim().to_lowercase();
    let digits: String = t.chars().take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '-' || *c == '+').collect();
    let unit = t[digits.len()..].trim();
    // "k" / "khz" scale by 1000, and so does a bare "s" (seconds, for the time dials that work in ms)
    let scale = if unit.starts_with('k') || unit == "s" || unit == "sec" { 1000.0 } else { 1.0 };
    digits.parse::<f32>().ok().map(|v| v * scale)
}

fn fmt_hz(v: f32) -> String {
    if v >= 9995.0 {
        format!("{:.1} kHz", v / 1000.0)
    } else if v >= 999.5 {
        format!("{:.2} kHz", v / 1000.0)
    } else if v >= 99.95 {
        format!("{v:.0} Hz")
    } else {
        format!("{v:.1} Hz")
    }
}

fn fmt_ms(v: f32) -> String {
    if v >= 99.95 {
        format!("{v:.0} ms")
    } else if v >= 9.995 {
        format!("{v:.1} ms")
    } else {
        format!("{v:.2} ms")
    }
}

#[derive(Enum, PartialEq, Clone, Copy)]
pub enum Bands {
    #[name = "8"]
    B8,
    #[name = "16"]
    B16,
    #[name = "24"]
    B24,
    #[name = "32"]
    B32,
    #[name = "48"]
    B48,
}

#[derive(Enum, PartialEq, Clone, Copy)]
pub enum Source {
    #[name = "Sidechain"]
    Sidechain,
    #[name = "Self"]
    SelfKey,
}

#[derive(Enum, PartialEq, Clone, Copy)]
pub enum ApplyTo {
    #[name = "Stereo"]
    Stereo,
    #[name = "Mid"]
    Mid,
    #[name = "Side"]
    Side,
}

#[derive(Enum, PartialEq, Clone, Copy)]
pub enum Listen {
    #[name = "Output"]
    Output,
    #[name = "Delta"]
    Delta,
    #[name = "Key"]
    Key,
}

const LOW_MIN: f32 = 20.0;
const LOW_MAX: f32 = 20000.0;
const ATTACK_MIN: f32 = 0.5;
const ATTACK_MAX: f32 = 200.0;
const RELEASE_MIN: f32 = 5.0;
const RELEASE_MAX: f32 = 2000.0;

#[derive(Params)]
pub struct P {
    #[persist = "editor"]
    editor: Arc<EguiState>,
    /// not a parameter: the band display's numbers
    bands_meter: Arc<BandMeters>,

    #[id = "depth"]
    depth: FloatParam,
    #[id = "thresh"]
    threshold: FloatParam,
    #[id = "ratio"]
    ratio: FloatParam,
    #[id = "attack"]
    attack: FloatParam,
    #[id = "release"]
    release: FloatParam,
    #[id = "lookahead"]
    lookahead: FloatParam,
    #[id = "low"]
    low: FloatParam,
    #[id = "high"]
    high: FloatParam,
    #[id = "bands"]
    bands: EnumParam<Bands>,
    #[id = "tilt"]
    tilt: FloatParam,
    #[id = "spread"]
    spread: FloatParam,
    #[id = "source"]
    source: EnumParam<Source>,
    #[id = "apply"]
    apply: EnumParam<ApplyTo>,
    #[id = "listen"]
    listen: EnumParam<Listen>,
    #[id = "mix"]
    mix: FloatParam,
    #[id = "output"]
    output: FloatParam,
}

impl Default for P {
    fn default() -> Self {
        let d = dsp::Params::default();
        Self {
            editor: ij_ui::params::editor(EDITOR_W, EDITOR_H),
            bands_meter: Arc::new(BandMeters::default()),
            depth: FloatParam::new("Depth", d.depth_db as f32, FloatRange::Linear { min: 0.0, max: dsp::MAX_DEPTH_DB as f32 })
                .with_unit(" dB")
                .with_value_to_string(formatters::v2s_f32_rounded(1)),
            threshold: ij_ui::params::db("Threshold", d.threshold_db as f32, -60.0, 0.0),
            ratio: ij_ui::params::centred("Ratio", d.ratio as f32, 1.0, 20.0, 4.0)
                .with_value_to_string(Arc::new(|v| if v >= 9.95 { format!("{v:.0} : 1") } else { format!("{v:.1} : 1") }))
                .with_string_to_value(Arc::new(|s| parse_number(s.split(':').next().unwrap_or(s)))),
            attack: log_param("Attack", ATTACK_MIN, ATTACK_MAX, d.attack_ms as f32, fmt_ms),
            release: log_param("Release", RELEASE_MIN, RELEASE_MAX, d.release_ms as f32, fmt_ms),
            lookahead: FloatParam::new("Lookahead", 0.0, FloatRange::Linear { min: 0.0, max: dsp::MAX_LOOKAHEAD_MS as f32 })
                .with_unit(" ms")
                .with_step_size(0.1)
                .with_value_to_string(formatters::v2s_f32_rounded(1))
                // changing it moves the latency the host compensates for: a setting, not something to automate
                .non_automatable(),
            low: log_param("Low", LOW_MIN, LOW_MAX, d.low_hz as f32, fmt_hz),
            high: log_param("High", LOW_MIN, LOW_MAX, d.high_hz as f32, fmt_hz),
            bands: EnumParam::new("Bands", Bands::B32).non_automatable(),
            tilt: FloatParam::new("Tilt", 0.0, FloatRange::Linear { min: -3.0, max: 3.0 })
                .with_unit(" dB/oct")
                .with_step_size(0.1)
                .with_value_to_string(Arc::new(|v| if v.abs() < 0.05 { "0.0".into() } else { format!("{v:+.1}") })),
            spread: ij_ui::params::percent("Spread", (d.spread * 100.0) as f32),
            source: EnumParam::new("Key Source", Source::Sidechain),
            apply: EnumParam::new("Apply To", ApplyTo::Stereo),
            listen: EnumParam::new("Listen", Listen::Output),
            mix: ij_ui::params::percent("Mix", 100.0),
            output: ij_ui::params::db("Output", 0.0, -12.0, 12.0),
        }
    }
}

impl P {
    fn to_dsp(&self) -> dsp::Params {
        dsp::Params {
            depth_db: self.depth.value() as f64,
            threshold_db: self.threshold.value() as f64,
            ratio: self.ratio.value() as f64,
            attack_ms: from_log(self.attack.value(), ATTACK_MIN, ATTACK_MAX),
            release_ms: from_log(self.release.value(), RELEASE_MIN, RELEASE_MAX),
            lookahead_ms: self.lookahead.value() as f64,
            low_hz: from_log(self.low.value(), LOW_MIN, LOW_MAX),
            high_hz: from_log(self.high.value(), LOW_MIN, LOW_MAX),
            bands: BAND_CHOICES[self.bands.value() as usize],
            tilt_db_oct: self.tilt.value() as f64,
            spread: self.spread.value() as f64 / 100.0,
            self_key: self.source.value() == Source::SelfKey,
            target: match self.apply.value() {
                ApplyTo::Stereo => Target::Stereo,
                ApplyTo::Mid => Target::Mid,
                ApplyTo::Side => Target::Side,
            },
            monitor: match self.listen.value() {
                Listen::Output => Monitor::Output,
                Listen::Delta => Monitor::Delta,
                Listen::Key => Monitor::Key,
            },
            mix: self.mix.value() as f64 / 100.0,
            output_db: self.output.value() as f64,
        }
    }
}

// ---------- plugin ----------

pub struct SpacemakerPlugin {
    params: Arc<P>,
    meters: Arc<ij_ui::Meters>,
    engine: Box<Engine>,
    rate: f32,
    latency: u32,
    shown_cut: [f32; MAX_BANDS],
    #[cfg(feature = "standalone")]
    demo: Option<Demo>,
}

impl Default for SpacemakerPlugin {
    fn default() -> Self {
        let meters = ij_ui::Meters::default();
        meters.gr_db.store(0.0);
        Self {
            params: Arc::new(P::default()),
            meters: Arc::new(meters),
            engine: Box::new(Engine::new(48_000.0)),
            rate: 48_000.0,
            latency: 0,
            shown_cut: [0.0; MAX_BANDS],
            #[cfg(feature = "standalone")]
            demo: std::env::var_os("IJ_DEMO").map(|_| Demo::default()),
        }
    }
}

impl Plugin for SpacemakerPlugin {
    const NAME: &'static str = "IronJaw Spacemaker";
    const VENDOR: &'static str = ij_ui::VENDOR;
    const URL: &'static str = ij_ui::URL;
    const EMAIL: &'static str = "";
    const VERSION: &'static str = env!("CARGO_PKG_VERSION");

    const AUDIO_IO_LAYOUTS: &'static [AudioIOLayout] = &[
        AudioIOLayout {
            main_input_channels: NonZeroU32::new(2),
            main_output_channels: NonZeroU32::new(2),
            aux_input_ports: &[new_nonzero_u32(2)],
            names: PortNames {
                layout: Some("Stereo with key"),
                main_input: Some("Input"),
                main_output: Some("Output"),
                aux_inputs: &["Key"],
                aux_outputs: &[],
            },
            ..AudioIOLayout::const_default()
        },
        AudioIOLayout {
            main_input_channels: NonZeroU32::new(2),
            main_output_channels: NonZeroU32::new(2),
            ..AudioIOLayout::const_default()
        },
    ];

    type SysExMessage = ();
    type BackgroundTask = ();

    fn params(&self) -> Arc<dyn Params> {
        self.params.clone()
    }

    fn editor(&mut self, _: AsyncExecutor<Self>) -> Option<Box<dyn Editor>> {
        ij_ui::create_editor(
            self.params.editor.clone(),
            self.params.clone(),
            self.meters.clone(),
            ij_ui::DeviceInfo {
                name: Self::NAME,
                tag: "Dynamic EQ",
                blurb: "Dynamic EQ keyed by another track or by itself. Cuts only where, and only while, the key is loud.",
                version: env!("CARGO_PKG_VERSION"),
            },
            body,
        )
    }

    fn initialize(&mut self, _: &AudioIOLayout, cfg: &BufferConfig, ctx: &mut impl InitContext<Self>) -> bool {
        self.rate = cfg.sample_rate;
        *self.engine = Engine::new(self.rate);
        self.engine.set_params(&self.params.to_dsp());
        self.latency = self.engine.latency() as u32;
        ctx.set_latency_samples(self.latency);
        true
    }

    fn reset(&mut self) {
        self.engine.reset();
        self.shown_cut = [0.0; MAX_BANDS];
    }

    fn process(&mut self, buffer: &mut Buffer, aux: &mut AuxiliaryBuffers, ctx: &mut impl ProcessContext<Self>) -> ProcessStatus {
        let p = self.params.to_dsp();
        self.engine.set_params(&p);
        let lat = self.engine.latency() as u32;
        if lat != self.latency {
            self.latency = lat;
            ctx.set_latency_samples(lat);
        }
        let n = buffer.samples();
        let key = aux.inputs.first_mut().map(|b| b.as_slice_immutable());
        let main = buffer.as_slice();
        if main.len() < 2 {
            return ProcessStatus::Normal;
        }

        let mut peak = 0.0f32;
        for i in 0..n {
            #[allow(unused_mut)]
            let mut x = [main[0][i], main[1][i]];
            #[allow(unused_mut)]
            let mut k = match &key {
                Some(k) if k.len() > 1 => [k[0][i], k[1][i]],
                Some(k) if k.len() == 1 => [k[0][i], k[0][i]],
                _ => [0.0, 0.0],
            };
            #[cfg(feature = "standalone")]
            if let Some(d) = self.demo.as_mut() {
                (x, k) = d.next(self.rate);
            }
            let y = self.engine.process(x, k);
            main[0][i] = y[0];
            main[1][i] = y[1];
            peak = peak.max(y[0].abs()).max(y[1].abs());
        }

        if self.params.editor.is_open() {
            // band display: instant rise, about 300 ms fall
            let fall = (-(n as f32) / (0.3 * self.rate)).exp();
            let (cut, key, freq) = (self.engine.band_cut(), self.engine.band_key(), self.engine.band_frequencies());
            let m = &self.params.bands_meter;
            m.n.store(self.engine.bands(), Ordering::Relaxed);
            for b in 0..MAX_BANDS {
                self.shown_cut[b] = if cut[b] > self.shown_cut[b] { cut[b] } else { cut[b] + (self.shown_cut[b] - cut[b]) * fall };
                m.cut[b].store(self.shown_cut[b]);
                m.key[b].store(key[b]);
                m.freq[b].store(freq[b]);
            }
            self.meters.out_db.store(if peak > 1e-5 { 20.0 * peak.log10() } else { -100.0 });
            self.meters.gr_db.store(self.engine.deepest_cut());
        }
        ProcessStatus::Normal
    }
}

impl ClapPlugin for SpacemakerPlugin {
    const CLAP_ID: &'static str = "com.ironjawaudio.spacemaker";
    const CLAP_DESCRIPTION: Option<&'static str> = Some("Dynamic EQ keyed by a sidechain or by itself");
    const CLAP_MANUAL_URL: Option<&'static str> = None;
    const CLAP_SUPPORT_URL: Option<&'static str> = None;
    const CLAP_FEATURES: &'static [ClapFeature] =
        &[ClapFeature::AudioEffect, ClapFeature::Stereo, ClapFeature::Equalizer, ClapFeature::Mixing];
}

impl Vst3Plugin for SpacemakerPlugin {
    const VST3_CLASS_ID: [u8; 16] = *b"IronjawSpacemkr1";
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] =
        &[Vst3SubCategory::Fx, Vst3SubCategory::Eq, Vst3SubCategory::Dynamics];
}

nih_export_clap!(SpacemakerPlugin);
nih_export_vst3!(SpacemakerPlugin);

// ---------- editor ----------

fn body(ui: &mut egui::Ui, s: &ParamSetter, p: &P) {
    band_display(ui, p);
    ui.add_space(10.0);
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = GAP;
        section(ui, "Cut", |ui| {
            Knob::new(&p.depth, s).big().show(ui);
            lowered(ui, |ui| {
                Knob::new(&p.threshold, s).show(ui);
                Knob::new(&p.ratio, s).show(ui);
            });
        });
        section(ui, "Response", |ui| {
            lowered(ui, |ui| {
                Knob::new(&p.attack, s).show(ui);
                Knob::new(&p.release, s).show(ui);
                Knob::new(&p.lookahead, s).show(ui);
            });
        });
        section(ui, "Shape", |ui| {
            lowered(ui, |ui| {
                Knob::new(&p.tilt, s).bipolar().show(ui);
                Knob::new(&p.spread, s).show(ui);
            });
        });
    });
    ui.add_space(4.0);
    // its own id, so this row keeps its own height instead of sharing the first row's (ij-ui sizes rows by ui id)
    ui.push_id("row2", |ui| ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = GAP;
        section(ui, "Range", |ui| {
            Knob::new(&p.low, s).show(ui);
            Knob::new(&p.high, s).show(ui);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 14.0;
                Segmented::new(&p.bands, s).width(200.0).show(ui);
                Segmented::new(&p.apply, s).width(200.0).show(ui);
            });
        });
        section(ui, "Key", |ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 14.0;
                Segmented::new(&p.source, s).label("Source").width(208.0).show(ui);
                Segmented::new(&p.listen, s).width(208.0).show(ui);
            });
        });
        section(ui, "Output", |ui| {
            Knob::new(&p.mix, s).show(ui);
            Knob::new(&p.output, s).bipolar().show(ui);
        });
    }));
}

/// Secondary controls sit a little lower so their centres line up with a large knob.
fn lowered(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    ui.vertical(|ui| {
        ui.add_space(14.0);
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = GAP;
            add(ui);
        });
    });
}

fn hz_short(f: f32) -> String {
    if f >= 9995.0 {
        format!("{:.0}k", f / 1000.0)
    } else if f >= 999.5 {
        let k = f / 1000.0;
        if (k - k.round()).abs() < 0.05 {
            format!("{k:.0}k")
        } else {
            format!("{k:.1}k")
        }
    } else {
        format!("{f:.0}")
    }
}

/// The band display: per band, the cut hangs from the top as orange LED rows (2 dB each) and the key level stands
/// below in grey (10 dB each), with the threshold drawn across the key rows.
fn band_display(ui: &mut egui::Ui, p: &P) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), DISPLAY_H), Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect(rect, CornerRadius::same(R_PANEL), PANEL, Stroke::new(1.0_f32, EDGE), StrokeKind::Inside);

    let m = &p.bands_meter;
    let n = m.n.load(Ordering::Relaxed).clamp(2, MAX_BANDS);
    let cut: [f32; MAX_BANDS] = std::array::from_fn(|b| m.cut[b].load());
    let key: [f32; MAX_BANDS] = std::array::from_fn(|b| m.key[b].load());
    let freq: [f32; MAX_BANDS] = std::array::from_fn(|b| m.freq[b].load());
    let small = FontId::new(9.5, medium());

    // title row: name left, deepest cut right
    let row_y = rect.top() + 24.0;
    painter.circle_filled(pos2(rect.left() + 21.0, row_y), 2.5, ORANGE);
    let title = spaced(ui, &format!("CUT BY BAND  \u{b7}  {n} BANDS"), label_font(), MUTED, 0.08);
    painter.galley(pos2(rect.left() + 31.0, row_y - title.size().y * 0.5), title, MUTED);

    let (deep_b, deep) = cut.iter().take(n).enumerate().fold((0, 0.0f32), |a, (b, c)| if *c > a.1 { (b, *c) } else { a });
    let readout = if deep < 0.05 { "no cut".to_string() } else { format!("-{:.1} dB at {}", deep, fmt_hz(freq[deep_b])) };
    let rg = ui.fonts(|f| f.layout_no_wrap(readout, value_font(), TEXT));
    let rx = rect.right() - 22.0 - rg.size().x;
    painter.galley(pos2(rx, row_y - rg.size().y * 0.5), rg, TEXT);
    let dl = spaced(ui, "DEEPEST", label_font(), MUTED, 0.08);
    painter.galley(pos2(rx - 10.0 - dl.size().x, row_y - dl.size().y * 0.5), dl, MUTED);

    // recessed well with the LED columns
    let well = Rect::from_min_max(pos2(rect.left() + 18.0, rect.top() + 44.0), pos2(rect.right() - 18.0, rect.bottom() - 14.0));
    painter.rect_filled(well, CornerRadius::same(R_CONTROL), BG_DEEP);
    let plot = Rect::from_min_max(pos2(well.left() + 46.0, well.top() + 9.0), pos2(well.right() - 14.0, well.bottom() - 21.0));
    let pitch_y = (plot.height() - 7.0) / (CUT_ROWS + KEY_ROWS) as f32;
    let pitch_x = plot.width() / n as f32;
    let gap_x = (pitch_x * 0.2).clamp(1.5, 4.0);
    let cut_top = plot.top();
    let key_top = cut_top + CUT_ROWS as f32 * pitch_y + 7.0;
    let key_bottom = key_top + KEY_ROWS as f32 * pitch_y;
    let unlit = Color32::from_rgb(0x26, 0x27, 0x2a);

    for b in 0..n {
        let x = plot.left() + b as f32 * pitch_x + gap_x * 0.5;
        let w = pitch_x - gap_x;
        let lit = if cut[b] < 0.25 { 0 } else { ((cut[b] / CUT_DB_PER_ROW).ceil() as usize).min(CUT_ROWS) };
        for r in 0..CUT_ROWS {
            let seg = Rect::from_min_size(pos2(x, cut_top + r as f32 * pitch_y + 1.0), vec2(w, pitch_y - 2.0));
            painter.rect_filled(seg, CornerRadius::same(1), if r < lit { ORANGE } else { unlit });
        }
        let klit = (((key[b] - KEY_FLOOR_DB) / KEY_DB_PER_ROW).ceil().max(0.0) as usize).min(KEY_ROWS);
        for r in 0..KEY_ROWS {
            let seg = Rect::from_min_size(pos2(x, key_top + r as f32 * pitch_y + 1.0), vec2(w, pitch_y - 2.0));
            painter.rect_filled(seg, CornerRadius::same(1), if KEY_ROWS - r <= klit { MUTED } else { unlit });
        }
    }

    // threshold across the key rows
    let thr = p.threshold.value();
    let ty = key_bottom - ((thr - KEY_FLOOR_DB) / (KEY_ROWS as f32 * KEY_DB_PER_ROW)).clamp(0.0, 1.0) * (key_bottom - key_top);
    painter.line_segment([pos2(plot.left() - 4.0, ty), pos2(plot.right(), ty)], Stroke::new(1.5_f32, ORANGE));
    painter.text(pos2(plot.left() - 10.0, ty), Align2::RIGHT_CENTER, "THR", small.clone(), ORANGE);

    // scales: cut depth on the left, band frequencies along the bottom
    let gx = plot.left() - 10.0;
    for (row, text) in [(0.0, "0 dB"), (6.0, "-12"), (12.0, "-24")] {
        let y = (cut_top + row * pitch_y).clamp(cut_top + 5.0, cut_top + CUT_ROWS as f32 * pitch_y - 5.0);
        painter.text(pos2(gx, y), Align2::RIGHT_CENTER, text, small.clone(), MUTED);
    }
    if (ty - key_top).abs() > 9.0 {
        painter.text(pos2(gx, key_top + 4.0), Align2::RIGHT_CENTER, "KEY", small.clone(), MUTED);
    }

    let (x0, x1) = (plot.left() + pitch_x * 0.5, plot.right() - pitch_x * 0.5);
    let (lo, hi) = (freq[0].max(1.0), freq[n - 1].max(freq[0].max(1.0) * 1.0001));
    let ly = plot.bottom() + 11.0;
    painter.text(pos2(x0, ly), Align2::CENTER_CENTER, hz_short(lo), small.clone(), MUTED);
    painter.text(pos2(x1, ly), Align2::CENTER_CENTER, hz_short(hi), small.clone(), MUTED);
    for f in [50.0f32, 100.0, 200.0, 500.0, 1000.0, 2000.0, 5000.0, 10000.0] {
        if f <= lo || f >= hi {
            continue;
        }
        let x = x0 + (x1 - x0) * (f / lo).ln() / (hi / lo).ln();
        if x > x0 + 40.0 && x < x1 - 40.0 {
            painter.text(pos2(x, ly), Align2::CENTER_CENTER, hz_short(f), small.clone(), FAINT);
        }
    }
}

// ---------- standalone demo signal (screenshots without a DAW) ----------

/// With IJ_DEMO set, the standalone build feeds itself a noise bed and a moving voice-like key so the display has
/// something to show.
#[cfg(feature = "standalone")]
#[derive(Default)]
struct Demo {
    t: u64,
    seed: u32,
}

#[cfg(feature = "standalone")]
impl Demo {
    fn next(&mut self, rate: f32) -> ([f32; 2], [f32; 2]) {
        use std::f32::consts::TAU;
        self.seed = self.seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let noise = (self.seed >> 8) as f32 / (1u32 << 23) as f32 - 1.0;
        let t = self.t as f32 / rate;
        self.t += 1;
        let voice = [(180.0, 0.9, 0.31), (360.0, 0.6, 0.47), (720.0, 0.5, 0.23), (1150.0, 0.45, 0.61), (2600.0, 0.3, 0.37), (5200.0, 0.14, 0.53)];
        let mut k = 0.0;
        for (f, a, lfo) in voice {
            k += a * (0.5 + 0.5 * (TAU * lfo * t).sin()) * (TAU * f * t).sin();
        }
        let k = k * 0.4;
        ([noise * 0.1, noise * 0.1], [k, k])
    }
}
