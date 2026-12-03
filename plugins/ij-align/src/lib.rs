#![allow(semicolon_in_expressions_from_non_local_macros)] // upstream vst3-sys vtable macro
//! Topology Align: lines this track up in time and polarity with another track (a kick in / out
//! pair, a bass DI and its amp, snare top and bottom, room mics) through Topology Link, with no
//! routing. It measures the offset continuously and shifts this track by a fraction of a sample.
//! With an advance range it can also move this track earlier: it reports that much latency, the
//! host delays everything else by it, and the track plays ahead of where it was.
pub mod align;

use align::{measure, Measure, Shifter};
use ij_ui::bench;
use ij_ui::egui::{self, pos2, vec2, Align2, Rect};
use ij_ui::ij_tap::{self, InstanceId, Read, Reader, Target, Taps, NO_TIME};
use ij_ui::link::Eff;
use ij_ui::theme::*;
use ij_ui::{column, facts, group, AtomicF32, EguiState, Knob, Segmented};
use nih_plug::params::persist::PersistentField;
use nih_plug::prelude::*;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

/// Shift range either way, ms.
const RANGE_MS: f32 = 10.0;
const RING: usize = 1 << 17;

#[derive(Enum, PartialEq, Clone, Copy)]
enum Polarity {
    #[name = "Normal"]
    Normal,
    #[name = "Inverted"]
    Inverted,
}

#[derive(Enum, PartialEq, Clone, Copy)]
enum Advance {
    #[name = "Off"]
    Off,
    #[name = "5 ms"]
    Five,
    #[name = "10 ms"]
    Ten,
}
impl Advance {
    fn ms(self) -> f32 {
        match self {
            Advance::Off => 0.0,
            Advance::Five => 5.0,
            Advance::Ten => 10.0,
        }
    }
}

const ST_NONE: u8 = 0;
const ST_LIVE: u8 = 1;
const ST_WAITING: u8 = 2;
const ST_SILENT: u8 = 3;
const ST_RATE: u8 = 4;

/// Audio for the measurement (written by the audio thread, read by the measuring thread) and its result.
pub struct Shared {
    reference: Vec<AtomicU32>,
    own: Vec<AtomicU32>,
    written: AtomicU64,
    sr: AtomicF32,
    status: AtomicU8,
    result: Mutex<Option<Measure>>,
    /// the measuring thread works only while someone looks
    watching: AtomicBool,
    /// `written` when the reference last started playing again: a measurement only uses audio
    /// written since then, never a window that spans a gap
    since: AtomicU64,
}
impl Default for Shared {
    fn default() -> Self {
        Self {
            reference: (0..RING).map(|_| AtomicU32::new(0)).collect(),
            own: (0..RING).map(|_| AtomicU32::new(0)).collect(),
            written: AtomicU64::new(0),
            sr: AtomicF32::new(48_000.0),
            status: AtomicU8::new(ST_NONE),
            result: Mutex::new(None),
            watching: AtomicBool::new(false),
            since: AtomicU64::new(0),
        }
    }
}

/// The reference track: one tap of another Topology plugin. Saved as `1|<id>|<tap>|<name>`.
#[derive(Default)]
pub struct RefChoice {
    target: Arc<Target>,
    name: Mutex<String>,
}
impl RefChoice {
    fn pick(&self, id: InstanceId, tap: u32, name: &str) {
        if let Ok(mut n) = self.name.lock() {
            *n = name.chars().take(64).collect();
        }
        self.target.set(id, tap);
        if let Some(t) = Taps::global() {
            self.target.refresh(t);
        }
    }
    fn name(&self) -> String {
        self.name.lock().map(|n| n.clone()).unwrap_or_default()
    }
    fn picked(&self) -> bool {
        !self.target.id().is_none()
    }
}
impl<'a> PersistentField<'a, String> for RefChoice {
    fn set(&self, new_value: String) {
        let f: Vec<&str> = new_value.splitn(4, '|').collect();
        if let ["1", id, tap, name] = f[..] {
            if let (Ok(id), Ok(tap)) = (id.parse::<InstanceId>(), u32::from_str_radix(tap, 16)) {
                if !id.is_none() {
                    self.pick(id, tap, name);
                    return;
                }
            }
        }
        self.target.set(InstanceId::NONE, ij_tap::TAP_IN);
    }
    fn map<F, R>(&self, f: F) -> R
    where
        F: Fn(&String) -> R,
    {
        let text = if self.picked() { format!("1|{}|{:08x}|{}", self.target.id(), self.target.tap(), self.name()) } else { String::new() };
        f(&text)
    }
}

#[derive(Params)]
pub struct P {
    #[persist = "editor-bench"]
    editor: Arc<EguiState>,
    #[persist = "reference"]
    reference: RefChoice,
    shared: Arc<Shared>,
    own_id: Mutex<InstanceId>,
    #[id = "shift"]
    shift: FloatParam,
    #[id = "polarity"]
    polarity: EnumParam<Polarity>,
    #[id = "advance"]
    advance: EnumParam<Advance>,
}
impl Default for P {
    fn default() -> Self {
        Self {
            editor: ij_ui::params::editor(1040, 572),
            reference: RefChoice::default(),
            shared: Arc::new(Shared::default()),
            own_id: Mutex::new(InstanceId::NONE),
            shift: FloatParam::new("Shift", 0.0, FloatRange::Linear { min: -RANGE_MS, max: RANGE_MS })
                .with_unit(" ms")
                .with_step_size(0.01)
                .with_value_to_string(Arc::new(|v| if v.abs() < 0.005 { "0.00".into() } else { format!("{v:+.2}") })),
            polarity: EnumParam::new("Polarity", Polarity::Normal),
            // it sets the latency the host compensates for: a setting, not something to automate
            advance: EnumParam::new("Advance Range", Advance::Off).non_automatable(),
        }
    }
}

pub struct AlignPlugin {
    /// IJ_TAP_LOG is set (ij_ui::devtap, scripted host tests): measure as if the editor were open
    dev_log: bool,
    params: Arc<P>,
    meters: Arc<ij_ui::Meters>,
    link: Arc<ij_ui::link::PluginLink>,
    link_params: Arc<ij_ui::link::LinkParams>,
    link_audio: ij_ui::link::LinkAudio,
    mods: Arc<ij_ui::mods::Mods>,
    shifter: Box<Shifter>,
    reader: Option<Reader>,
    buf: Vec<f32>,
    sr: f32,
    latency: u32,
    /// the reference was being recorded for the measurement in the last block
    recording: bool,
    /// is the host going faster than real time (an offline render)?
    speed: RenderSpeed,
    /// The reference is read this many samples back on the timeline, where its plugin has always
    /// written already, and this track's own copy for the measurement is delayed as much (`own_ring`),
    /// so both sides are the same moment whichever track the host happens to process first.
    read_back: usize,
    own_ring: Vec<f32>,
    own_pos: usize,
    /// timeline position the next block should start at (a jump restarts the measurement window)
    next_time: i64,
    /// standalone builds only: `IJ_DEMO` plays a made-up kick as the reference and this track as a
    /// late, upside-down copy of it, so screenshots show a measurement
    #[cfg(feature = "standalone")]
    demo: Option<(u32, u64, Vec<f32>)>,
}

/// Faster than real time? Audio frames against the clock over a tenth of a second of audio (a clock
/// read per block, no allocation, no system call), as ij_ui::mods does for links.
#[derive(Default)]
struct RenderSpeed {
    since: Option<std::time::Instant>,
    frames: u64,
    fast: bool,
}
impl RenderSpeed {
    fn update(&mut self, frames: usize, sr: f32) -> bool {
        let now = std::time::Instant::now();
        match self.since {
            None => {
                self.since = Some(now);
                self.frames = 0;
            }
            Some(t) => {
                self.frames += frames as u64;
                if self.frames as f32 >= sr.max(1.0) * 0.1 {
                    let audio = self.frames as f64 / sr.max(1.0) as f64;
                    self.fast = audio > 1.5 * now.duration_since(t).as_secs_f64();
                    self.since = Some(now);
                    self.frames = 0;
                }
            }
        }
        self.fast
    }
}

/// The measuring thread: four times a second, while the editor is open and the reference plays.
fn keep_measuring(params: &Arc<P>) {
    let weak = Arc::downgrade(params);
    let _ = std::thread::Builder::new().name("topology-align".into()).spawn(move || {
        let mut a = Vec::new();
        let mut b = Vec::new();
        let mut tick = 0u32;
        let mut not_live = 0u32;
        loop {
            std::thread::sleep(std::time::Duration::from_millis(250));
            let Some(p) = weak.upgrade() else { break };
            tick += 1;
            // developer aid for scripted host tests (ij_ui::devtap): pick by name, log the reading
            if !p.reference.picked() {
                let own = p.own_id.lock().map(|o| *o).unwrap_or(InstanceId::NONE);
                if let Some(s) = ij_ui::devtap::pick("Align", own) {
                    p.reference.pick(s.id, s.tap, &s.name);
                }
            }
            if tick % 4 == 0 && ij_ui::devtap::logging() {
                let st = p.shared.status.load(Ordering::Relaxed);
                let sr = p.shared.sr.load();
                let r = p.shared.result.lock().ok().and_then(|r| r.as_ref().map(|m| (m.lag, m.inverted, m.confidence)));
                let line = match r {
                    Some((lag, inv, conf)) => format!("align ref={:?} status={st} lag_samples={lag:.2} lag_ms={:.3} inverted={inv} confidence={conf:.3}", p.reference.name(), lag * 1000.0 / sr as f64),
                    None => format!("align ref={:?} status={st} no measurement", p.reference.name()),
                };
                ij_ui::devtap::log(&line);
            }
            // a reference that stopped, went silent or vanished: after a second its last
            // measurement goes, so Apply never uses an offset nobody is hearing
            if p.shared.status.load(Ordering::Relaxed) != ST_LIVE {
                not_live += 1;
                if not_live == 4 {
                    if let Ok(mut r) = p.shared.result.lock() {
                        *r = None;
                    }
                }
            } else {
                not_live = 0;
            }
            if tick % 2 == 0 {
                if let (true, Some(t)) = (p.reference.picked(), Taps::global()) {
                    p.reference.target.refresh(t);
                }
            }
            let sh = &p.shared;
            let watching = sh.watching.swap(false, Ordering::AcqRel) || ij_ui::devtap::logging();
            if !watching || sh.status.load(Ordering::Relaxed) != ST_LIVE {
                continue;
            }
            let sr = sh.sr.load();
            // about two thirds of a second
            let n = ((sr * 0.68) as usize).next_power_of_two().min(RING / 2);
            let w = sh.written.load(Ordering::Acquire) as usize;
            // the first half second after recording starts is left out: as playback starts the tracks can
            // still be out of step for a block
            let settle = (sr * 0.5) as usize;
            if w < n || w - (sh.since.load(Ordering::Acquire) as usize) < n + settle {
                continue;
            }
            a.clear();
            b.clear();
            for k in (w - n)..w {
                let i = k & (RING - 1);
                a.push(f32::from_bits(sh.reference[i].load(Ordering::Relaxed)));
                b.push(f32::from_bits(sh.own[i].load(Ordering::Relaxed)));
            }
            let max_lag = (sr * RANGE_MS / 1000.0) as usize;
            if let Some(m) = measure(&a, &b, sr, max_lag) {
                if let Ok(mut r) = sh.result.lock() {
                    *r = Some(m);
                }
            }
        }
    });
}

impl Default for AlignPlugin {
    fn default() -> Self {
        let params = Arc::new(P::default());
        let meters = Arc::new(ij_ui::Meters::default());
        let link = ij_ui::link::PluginLink::new(Self::CLAP_ID, Self::NAME, Self::VERSION, params.clone(), Some(meters.clone()));
        link.set_reads_overrides(true);
        let mods = ij_ui::mods::Mods::new(params.clone());
        ij_ui::keep_fresh(&mods);
        keep_measuring(&params);
        let link_params = ij_ui::link::LinkParams::with_mods(params.clone(), link.clone(), mods.clone());
        let link_audio = link.audio();
        Self {
            dev_log: ij_ui::devtap::logging(),
            params,
            meters,
            link,
            link_params,
            link_audio,
            mods,
            shifter: Box::new(Shifter::new(4096, 48_000.0)),
            reader: None,
            buf: Vec::new(),
            sr: 48_000.0,
            latency: 0,
            recording: false,
            speed: RenderSpeed::default(),
            read_back: 0,
            own_ring: Vec::new(),
            own_pos: 0,
            next_time: NO_TIME,
            #[cfg(feature = "standalone")]
            demo: std::env::var_os("IJ_DEMO").map(|_| (777u32, 0u64, vec![0.0f32; 8192])),
        }
    }
}

impl AlignPlugin {
    fn advance_samples(&self) -> u32 {
        (self.params.advance.eff().ms() / 1000.0 * self.sr).round() as u32
    }
}

impl Plugin for AlignPlugin {
    const NAME: &'static str = "Topology Align";
    const VENDOR: &'static str = ij_ui::VENDOR;
    const URL: &'static str = ij_ui::URL;
    const EMAIL: &'static str = "";
    const VERSION: &'static str = env!("CARGO_PKG_VERSION");
    const AUDIO_IO_LAYOUTS: &'static [AudioIOLayout] =
        &[AudioIOLayout { main_input_channels: NonZeroU32::new(2), main_output_channels: NonZeroU32::new(2), ..AudioIOLayout::const_default() }];
    type SysExMessage = ();
    type BackgroundTask = ();

    fn params(&self) -> Arc<dyn Params> {
        self.link_params.clone()
    }
    fn filter_state(state: &mut ij_ui::link::PluginState) {
        ij_ui::link::filter_state(state);
    }
    fn editor(&mut self, _: AsyncExecutor<Self>) -> Option<Box<dyn Editor>> {
        ij_ui::create_editor_custom(
            self.params.editor.clone(),
            self.params.clone(),
            self.meters.clone(),
            ij_ui::DeviceInfo {
                name: Self::NAME,
                tag: "Time and polarity",
                blurb: "Lines this track up with a reference track through Topology Link. Shifts by fractions of a sample.",
                version: env!("CARGO_PKG_VERSION"),
            },
            300.0,
            display,
            strip,
            Some(self.link.clone()),
            Some(ij_ui::modui::ModUi::new(self.mods.clone(), &*self.params)),
        )
    }

    fn initialize(&mut self, _: &AudioIOLayout, cfg: &BufferConfig, ctx: &mut impl InitContext<Self>) -> bool {
        self.sr = cfg.sample_rate;
        let max = ((2.0 * RANGE_MS / 1000.0 * self.sr) as usize) + 8;
        *self.shifter = Shifter::new(max, self.sr);
        self.params.shared.sr.store(self.sr);
        self.meters.sample_rate.store(self.sr);
        self.latency = self.advance_samples();
        let d = self.latency as f64 + self.params.shift.value() as f64 / 1000.0 * self.sr as f64;
        self.shifter.snap(d.max(0.0));
        ctx.set_latency_samples(self.latency);
        self.link.activate(ctx.plugin_api(), self.sr, self.latency);
        self.mods.prepare(self.sr, self.link.id().parse().unwrap_or(InstanceId::NONE), "Align");
        self.mods.set_offline(cfg.process_mode == ProcessMode::Offline);
        if let Ok(mut o) = self.params.own_id.lock() {
            *o = self.mods.id();
        }
        self.buf = vec![0.0; (cfg.max_buffer_size as usize).max(64)];
        self.read_back = ((cfg.max_buffer_size as usize).max(512) * 2).min(16_384);
        self.own_ring = vec![0.0; (self.read_back + self.buf.len() + 1).next_power_of_two()];
        self.own_pos = 0;
        self.reader = Taps::global().map(|t| Reader::new(t, self.sr));
        true
    }

    fn reset(&mut self) {
        self.shifter.reset();
    }

    fn process(&mut self, buffer: &mut Buffer, _: &mut AuxiliaryBuffers, ctx: &mut impl ProcessContext<Self>) -> ProcessStatus {
        let time = {
            let t = ctx.transport();
            if t.playing { t.pos_samples().unwrap_or(NO_TIME) } else { NO_TIME }
        };
        let (shift_ms, invert) = {
            let _scope = self.link.scope();
            let _mods = self.mods.scope();
            (self.params.shift.eff(), self.params.polarity.eff() == Polarity::Inverted)
        };
        let lat = self.advance_samples();
        if lat != self.latency {
            self.latency = lat;
            ctx.set_latency_samples(lat);
            self.link.set_latency(lat);
        }
        let ch = buffer.as_slice();
        if ch.len() < 2 {
            return ProcessStatus::Normal;
        }
        // a NaN or infinite input sample becomes silence (as in every model), before anything reads
        // or publishes it; finite samples stay exactly as they are
        {
            let (l, r) = ch.split_at_mut(1);
            ij_dsp::common::scrub(&mut l[0], &mut r[0]);
        }
        self.link_audio.input(&*ch);
        let (l, r) = ch.split_at_mut(1);
        let (l, r) = (&mut l[0][..], &mut r[0][..]);
        let n = l.len().min(self.buf.len());
        self.mods.publish_in(l, r, time);

        // the reference, at this block's timeline position
        let sh = &self.params.shared;
        #[cfg(feature = "standalone")]
        let demo_status = if let Some((seed, t, hist)) = self.demo.as_mut() {
            let sr = self.sr as f64;
            let lag = (0.00137 * sr) as usize; // 1.37 ms late
            for i in 0..n {
                *seed ^= *seed << 13;
                *seed ^= *seed >> 17;
                *seed ^= *seed << 5;
                let wn = (*seed as f32 / u32::MAX as f32) * 2.0 - 1.0;
                let ts = *t as f64 / sr;
                let beat = (ts * 2.0).fract();
                let kick = ((-beat * 25.0).exp() * (2.0 * std::f64::consts::PI * (50.0 + 90.0 * (-beat * 40.0).exp()) * beat).sin()) as f32;
                let refv = 0.6 * kick + 0.02 * wn;
                let k = (*t as usize) % hist.len();
                hist[k] = refv;
                let late = hist[(*t as usize + hist.len() - lag) % hist.len()];
                self.buf[i] = refv;
                l[i] = -0.7 * late + 0.03 * wn;
                r[i] = l[i];
                *t += 1;
            }
            if let Ok(mut nm) = self.params.reference.name.lock() {
                *nm = "Kick In · out (demo)".into();
            }
            Some(ST_LIVE)
        } else {
            None
        };
        #[cfg(not(feature = "standalone"))]
        let demo_status: Option<u8> = None;
        // this track as a mono mid signal, delayed by read_back for the measurement
        let mask = self.own_ring.len().wrapping_sub(1);
        if !self.own_ring.is_empty() {
            for i in 0..n {
                self.own_ring[(self.own_pos + i) & mask] = 0.5 * (l[i] + r[i]);
            }
        }
        // a jump on the timeline (or a stop) restarts the measurement window
        if time == NO_TIME || time != self.next_time {
            self.recording = false;
        }
        self.next_time = if time == NO_TIME { NO_TIME } else { time + n as i64 };
        // Only audio read at its own timeline position is measured against (host test 2026-12-03: with
        // the newest audio instead, REAPER's parallel processing put the reference a block early or late
        // now and then: -392 instead of +120 samples at 512-sample blocks).
        let mut aligned = demo_status.is_some();
        let status = if let Some(st) = demo_status {
            st
        } else if self.params.reference.picked() {
            match self.reader.as_mut() {
                Some(rd) => {
                    rd.follow(&self.params.reference.target);
                    let at = if time == NO_TIME { NO_TIME } else { time - self.read_back as i64 };
                    match rd.read(&mut self.buf[..n], at) {
                        Read::Aligned => {
                            aligned = true;
                            ST_LIVE
                        }
                        Read::Latest => ST_LIVE,
                        Read::Stale => ST_SILENT,
                        Read::RateMismatch => ST_RATE,
                        Read::Gone => ST_WAITING,
                    }
                }
                None => ST_WAITING,
            }
        } else {
            ST_NONE
        };
        sh.status.store(status, Ordering::Relaxed);
        // Not while the host runs faster than real time (an offline render): the tracks are then not
        // processed in step and the reference can be a block early or late (host test 2026-12-03: -392
        // instead of +120 samples, at 512-sample blocks, and the wrong value stayed shown afterwards).
        let fast = self.speed.update(n, self.sr);
        let record = status == ST_LIVE && aligned && !fast && (self.params.editor.is_open() || self.dev_log);
        if record && !self.recording {
            sh.since.store(sh.written.load(Ordering::Relaxed), Ordering::Release);
        }
        self.recording = record;
        if record {
            // this track before the shift (delayed by read_back, the demo: as it is), next to the reference
            let w = sh.written.load(Ordering::Relaxed) as usize;
            let back = if demo_status.is_some() { 0 } else { self.read_back };
            for i in 0..n {
                let k = (w + i) & (RING - 1);
                sh.reference[k].store(self.buf[i].to_bits(), Ordering::Relaxed);
                let own = if self.own_ring.is_empty() { 0.5 * (l[i] + r[i]) } else { self.own_ring[(self.own_pos + i).wrapping_sub(back) & mask] };
                sh.own[k].store(own.to_bits(), Ordering::Relaxed);
            }
            sh.written.store((w + n) as u64, Ordering::Release);
            sh.watching.store(true, Ordering::Release);
        }
        self.own_pos = self.own_pos.wrapping_add(n);

        // earlier than the advance range is not possible: the shift in effect stops there (the
        // display says so, and Apply measurement raises the range)
        let d = self.latency as f64 + shift_ms as f64 / 1000.0 * self.sr as f64;
        self.shifter.set_delay(d.max(0.0));
        self.shifter.process(l, r, invert);
        self.mods.publish_out(l, r, if time == NO_TIME { time } else { time - self.latency as i64 });
        self.link_audio.output(&[&l[..], &r[..]]);
        if self.params.editor.is_open() || self.link.linked() {
            self.meters.set_input_peak(l, r);
            self.meters.set_output_peak(l, r);
        }
        ProcessStatus::Normal
    }
}

impl ClapPlugin for AlignPlugin {
    const CLAP_ID: &'static str = "com.topologyaudio.align";
    const CLAP_DESCRIPTION: Option<&'static str> = Some("Time and polarity alignment against another track");
    const CLAP_MANUAL_URL: Option<&'static str> = None;
    const CLAP_SUPPORT_URL: Option<&'static str> = None;
    const CLAP_FEATURES: &'static [ClapFeature] = &[ClapFeature::AudioEffect, ClapFeature::Stereo, ClapFeature::Utility, ClapFeature::Mixing];
}
impl Vst3Plugin for AlignPlugin {
    const VST3_CLASS_ID: [u8; 16] = *b"TopologyAlign001";
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] = &[Vst3SubCategory::Fx, Vst3SubCategory::Tools];
}
nih_export_clap!(AlignPlugin);
nih_export_vst3!(AlignPlugin);

// ---------- editor ----------

fn ms_text(v: f64) -> String {
    minus(&if v.abs() < 0.005 { "0.00".to_string() } else { format!("{v:+.2}") })
}

fn display(ui: &mut egui::Ui, r: Rect, p: &P) {
    let sh = &p.shared;
    let sr = sh.sr.load() as f64;
    let painter = ui.painter().clone();
    let pad = 14.0;
    let left = Rect::from_min_size(r.min, vec2(312.0, r.height()));
    let (what, col) = match sh.status.load(Ordering::Relaxed) {
        ST_NONE => ("none picked".to_string(), MUTED),
        ST_LIVE => (format!("{} \u{00b7} playing", p.reference.name()), SIGNAL),
        ST_SILENT => (format!("{} \u{00b7} silent", p.reference.name()), MUTED),
        ST_RATE => (format!("{} \u{00b7} sample rates differ", p.reference.name()), WARNING),
        _ => (format!("{} \u{00b7} not found", p.reference.name()), WARNING),
    };
    let g = ij_ui::widgets::spaced(ui, "REFERENCE", label_font(), MUTED, 0.1);
    let gw = g.size().x;
    painter.galley(pos2(left.left() + pad, left.top() + 17.0), g, MUTED);
    painter.text(pos2(left.left() + pad + gw + 10.0, left.top() + 23.0), Align2::LEFT_CENTER, what, num_font(11.0), col);

    let m = sh.result.lock().ok().and_then(|g| g.clone());
    let x0 = left.left() + pad;
    let mut y = left.top() + 44.0;
    let shift = p.shift.eff() as f64;
    let inv_set = p.polarity.eff() == Polarity::Inverted;
    match &m {
        Some(m) => {
            let lag_ms = m.lag / sr * 1000.0;
            y += bench::readout(ui, pos2(x0, y), 280.0, "Measured offset", &ms_text(lag_ms), "ms", true, TEXT);
            let side = if m.lag > 0.05 { "this track is late" } else if m.lag < -0.05 { "this track is early" } else { "in time" };
            painter.text(pos2(x0, y - 3.0), Align2::LEFT_BOTTOM, format!("{:.1} samples, {side}", m.lag.abs()), num_font(10.0), MUTED);
            y += 10.0;
            let match_col = if m.confidence > 0.5 { TEXT } else if m.confidence > 0.2 { WARNING } else { CRITICAL };
            let pol = if m.inverted { "Inverted" } else { "Same" };
            let h1 = bench::readout(ui, pos2(x0, y), 150.0, "Polarity", pol, "", false, if m.inverted != inv_set { WARNING } else { TEXT });
            let h2 = bench::readout(ui, pos2(x0 + 150.0, y), 150.0, "Match", &format!("{:.0}", m.confidence * 100.0), "%", false, match_col);
            y += h1.max(h2);
            // the shift that actually takes effect: never earlier than the advance range allows
            let adv = p.advance.eff().ms() as f64;
            let in_effect = shift.max(-adv);
            let residual = lag_ms + in_effect;
            let res_col = if residual.abs() < 0.05 && m.inverted == inv_set { SIGNAL } else { TEXT };
            y += bench::readout(ui, pos2(x0, y), 280.0, "After your settings", &ms_text(residual), "ms", false, res_col);
            let note = if shift < -adv - 0.005 {
                "The shift goes earlier than the advance range: set Advance range higher."
            } else if m.confidence < 0.2 {
                "Low match: the two tracks share little sound right now."
            } else if residual.abs() < 0.05 && m.inverted == inv_set {
                "Lined up."
            } else {
                "Apply measurement sets the shift and polarity."
            };
            painter.text(pos2(x0, y + 2.0), Align2::LEFT_TOP, note, egui::FontId::new(11.0, egui::FontFamily::Proportional), MUTED);
        }
        None => {
            let msg = if p.reference.picked() {
                "Play both tracks. The offset appears here after a moment of sound they share."
            } else {
                "Pick the track to line up with: any track with a Topology plugin on it."
            };
            bench::readout(ui, pos2(x0, y), 280.0, "Measured offset", "\u{2014}", "", true, MUTED);
            painter.text(pos2(x0, y + 60.0), Align2::LEFT_TOP, msg, egui::FontId::new(11.0, egui::FontFamily::Proportional), MUTED);
        }
    }
    painter.vline(left.right(), r.y_range(), egui::Stroke::new(1.0_f32, EDGE));
    let plot = Rect::from_min_max(pos2(left.right(), r.top()), r.max);
    let marker_text = m.as_ref().map(|m| format!("{} ms", ms_text(m.lag / sr * 1000.0)));
    let marker = m.as_ref().zip(marker_text.as_deref()).map(|(m, t)| {
        let v = m.curve.iter().fold(0.0f32, |a, q| if q[1].abs() > a.abs() { q[1] } else { a });
        ([(m.lag / sr * 1000.0) as f32, v], t)
    });
    let empty = Vec::new();
    bench::curve(
        ui,
        plot,
        "Correlation with the reference \u{00b7} by offset",
        (-RANGE_MS, RANGE_MS),
        2.0,
        "ms",
        (-1.0, 1.0),
        0.5,
        m.as_ref().map(|m| &m.curve).unwrap_or(&empty),
        marker,
    );
}

fn strip(ui: &mut egui::Ui, s: &ParamSetter, p: &P) {
    group(ui, |ui| {
        column(ui, 230.0, |ui| {
            let g = ij_ui::widgets::spaced(ui, "REFERENCE TRACK", label_font(), MUTED, 0.1);
            let (rr, _) = ui.allocate_exact_size(g.size(), egui::Sense::hover());
            ui.painter().galley(rr.min, g, MUTED);
            ui.add_space(4.0);
            let label = if p.reference.picked() { p.reference.name() } else { "Pick a track\u{2026}".to_string() };
            ui.menu_button(egui::RichText::new(label).font(egui::FontId::new(12.0, medium())), |ui| {
                ui.set_min_width(240.0);
                let Some(taps) = Taps::global() else {
                    ui.label("Topology Link is not available on this computer.");
                    return;
                };
                let me = p.own_id.lock().map(|o| *o).unwrap_or(InstanceId::NONE);
                let mut list = taps.sources();
                list.retain(|x| x.id != me && x.active);
                list.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
                if list.is_empty() {
                    ui.label(egui::RichText::new("No other Topology plugin is playing audio. Put one on the reference track and press play.").color(MUTED));
                }
                for x in &list {
                    if ui.button(&x.name).clicked() {
                        p.reference.pick(x.id, x.tap, &x.name);
                        if let Ok(mut r) = p.shared.result.lock() {
                            *r = None;
                        }
                        ui.close_menu();
                    }
                }
            });
        });
    });
    group(ui, |ui| {
        Knob::new(&p.shift, s).dial().bipolar().scale(5, 5, 1).show(ui);
        ui.add_space(12.0);
        column(ui, 180.0, |ui| {
            Segmented::new(&p.polarity, s).width(180.0).show(ui);
            Segmented::new(&p.advance, s).width(180.0).show(ui);
        });
    });
    group(ui, |ui| {
        column(ui, 300.0, |ui| {
            let m = p.shared.result.lock().ok().and_then(|g| g.clone());
            if ij_ui::modui::text_button(ui, "Apply measurement").clicked() {
                if let Some(m) = m {
                    let sr = p.shared.sr.load() as f64;
                    let want = (-(m.lag / sr * 1000.0)).clamp(-RANGE_MS as f64, RANGE_MS as f64) as f32;
                    // moving earlier needs the advance range: pick the smallest one that covers it
                    if want < -p.advance.value().ms() {
                        let adv = if want >= -5.0 { Advance::Five } else { Advance::Ten };
                        s.begin_set_parameter(&p.advance);
                        s.set_parameter(&p.advance, adv);
                        s.end_set_parameter(&p.advance);
                    }
                    s.begin_set_parameter(&p.shift);
                    s.set_parameter(&p.shift, want);
                    s.end_set_parameter(&p.shift);
                    s.begin_set_parameter(&p.polarity);
                    s.set_parameter(&p.polarity, if m.inverted { Polarity::Inverted } else { Polarity::Normal });
                    s.end_set_parameter(&p.polarity);
                }
            }
            ui.add_space(4.0);
            let lat = format!("{:.1} ms", p.advance.value().ms());
            facts(ui, &[("Latency", lat.as_str()), ("Shift", "fractions of a sample, 20 ms crossfade"), ("Measures", "the last 0.7 s, four times a second")]);
        });
    });
}
