#![allow(semicolon_in_expressions_from_non_local_macros)] // upstream vst3-sys vtable macro
//! Topology Limiter: a transparent true-peak limiter for mixing and mastering.
pub mod dsp;

use dsp::{Limiter, LimiterParams, MAX_LOOKAHEAD_MS};
use ij_ui::bench::{probe, DISPLAY_H};
use ij_ui::link::Eff;
use ij_ui::{column, facts, group, params as ip, Analysis, EguiState, Knob, Pane, Segmented};
use nih_plug::prelude::*;
use std::sync::Arc;

#[derive(Enum, PartialEq, Clone, Copy)]
enum Detect {
    #[name = "True peak"]
    TruePeak,
    #[name = "Sample peak"]
    SamplePeak,
}

#[derive(Enum, PartialEq, Clone, Copy)]
enum ReleaseMode {
    #[name = "Adaptive"]
    Adaptive,
    #[name = "Fixed"]
    Fixed,
}

#[derive(Params)]
pub struct P {
    #[persist = "editor-bench"]
    editor: Arc<EguiState>,
    #[id = "input"]
    input: FloatParam,
    #[id = "ceiling"]
    ceiling: FloatParam,
    #[id = "release"]
    release: FloatParam,
    #[id = "lookahead"]
    lookahead: FloatParam,
    #[id = "link"]
    link: FloatParam,
    #[id = "detect"]
    detect: EnumParam<Detect>,
    #[id = "relmode"]
    release_mode: EnumParam<ReleaseMode>,
}

impl Default for P {
    fn default() -> Self {
        let d = LimiterParams::default();
        Self {
            editor: ip::editor(960, 540),
            input: ip::db("Input", d.input_db as f32, 0.0, 24.0),
            ceiling: ip::db("Ceiling", d.ceiling_db as f32, -12.0, 0.0),
            release: ip::centred("Release", d.release_ms as f32, 1.0, 1000.0, 60.0)
                .with_unit(" ms")
                .with_value_to_string(Arc::new(|v| if v < 10.0 { format!("{v:.1}") } else { format!("{v:.0}") })),
            lookahead: FloatParam::new("Lookahead", d.lookahead_ms as f32, FloatRange::Linear { min: 0.5, max: MAX_LOOKAHEAD_MS as f32 })
                .with_unit(" ms")
                .with_step_size(0.1)
                .with_value_to_string(formatters::v2s_f32_rounded(1))
                // it sets the latency the host compensates for: a setting, not something to automate
                .non_automatable(),
            link: ip::percent("Stereo Link", 100.0),
            detect: EnumParam::new("Detection", Detect::TruePeak).non_automatable(),
            release_mode: EnumParam::new("Release Mode", ReleaseMode::Adaptive),
        }
    }
}

impl P {
    fn to_dsp(&self, _base: LimiterParams) -> LimiterParams {
        LimiterParams {
            input_db: self.input.eff() as f64,
            ceiling_db: self.ceiling.eff() as f64,
            release_ms: self.release.eff() as f64,
            lookahead_ms: self.lookahead.eff() as f64,
            link: self.link.eff() as f64 / 100.0,
            true_peak: self.detect.eff() == Detect::TruePeak,
            adaptive: self.release_mode.eff() == ReleaseMode::Adaptive,
        }
    }
}

/// The static transfer curve of a copy of the limiter with these settings (probe thread).
fn analyze(p: &LimiterParams, sr: f32) -> Analysis {
    let mut d = Box::<Limiter>::default();
    d.prepare(sr as f64);
    d.set_params(*p);
    d.reset();
    Analysis { transfer: probe::transfer(sr, 0.25, |l, r| d.process(l, r)), ..Default::default() }
}

ij_ui::ij_device_plugin! {
    plugin: LimiterPlugin, params: P, dsp: Limiter, dsp_params: LimiterParams,
    name: "Topology Limiter", tag: "True-peak limiter", blurb: "Transparent lookahead limiter. Below the ceiling the signal passes untouched, bit for bit.", clap_id: "com.topologyaudio.limiter", description: "Transparent true-peak limiter",
    vst3_id: b"TopologyLimiter1", clap_features: [ClapFeature::Limiter, ClapFeature::Mastering], vst3_categories: [Vst3SubCategory::Dynamics, Vst3SubCategory::Mastering],
    display_h: DISPLAY_H,
    display: |p| {
        let unit = if p.detect.eff() == Detect::TruePeak { "dBTP" } else { "dBFS" };
        let tag = ij_ui::theme::minus(&format!("{:.1} {unit}", p.ceiling.eff()));
        vec![Pane::Transfer { tag }, Pane::GrHistory, Pane::Levels]
    },
    strip: |ui, s, p| {
        group(ui, |ui| {
            Knob::new(&p.input, s).dial().scale(5, 6, 1).show(ui);
            Knob::new(&p.ceiling, s).dial().scale(5, 6, 1).show(ui);
        });
        group(ui, |ui| {
            Knob::new(&p.release, s).dial().marks(&[1.0, 10.0, 60.0, 300.0, 1000.0]).show(ui);
            Knob::new(&p.lookahead, s).dial().marks(&[0.5, 1.0, 2.0, 3.0, 4.0, 5.0]).show(ui);
        });
        group(ui, |ui| {
            column(ui, 210.0, |ui| {
                Segmented::new(&p.detect, s).width(210.0).show(ui);
                Segmented::new(&p.release_mode, s).width(210.0).show(ui);
                ui.add_space(6.0);
                let det = if p.detect.value() == Detect::TruePeak { "4\u{00d7} and 8\u{00d7} interpolated" } else { "sample peaks" };
                facts(ui, &[("Detector", det)]);
            });
            ui.add_space(12.0);
            Knob::new(&p.link, s).dial().show(ui);
        });
    },
    analyze: analyze
}
