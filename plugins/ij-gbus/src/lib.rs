#![allow(semicolon_in_expressions_from_non_local_macros)] // upstream vst3-sys vtable macro
//! Topology G-Bus: console bus compressor. Parameters mirror the C++ IronjawClassics build.
use ij_dsp::gbus::{GBus, GBusParams};
use ij_ui::bench::{probe, ratio_tag, DISPLAY_H};
use ij_ui::{column, group, params as ip, Analysis, EguiState, Knob, Pane, Segmented};
use ij_ui::link::Eff;
use nih_plug::prelude::*;
use std::sync::Arc;

#[derive(Enum, PartialEq, Clone, Copy)]
enum Attack {
    #[name = "0.1 ms"] A01,
    #[name = "0.3 ms"] A03,
    #[name = "1 ms"] A1,
    #[name = "3 ms"] A3,
    #[name = "10 ms"] A10,
    #[name = "30 ms"] A30,
}
#[derive(Enum, PartialEq, Clone, Copy)]
enum Release {
    #[name = "0.1 s"] R01,
    #[name = "0.3 s"] R03,
    #[name = "0.6 s"] R06,
    #[name = "1.2 s"] R12,
    #[name = "Auto"] Auto,
}
#[derive(Enum, PartialEq, Clone, Copy)]
enum Ratio {
    #[name = "2:1"] R2,
    #[name = "4:1"] R4,
    #[name = "10:1"] R10,
}

#[derive(Params)]
pub struct P {
    // a new key: windows saved in the first layout's size are not restored into this one
    #[persist = "editor-bench"]
    editor: Arc<EguiState>,
    #[id = "thresh"] thresh: FloatParam,
    #[id = "makeup"] makeup: FloatParam,
    #[id = "attack"] attack: EnumParam<Attack>,
    #[id = "release"] release: EnumParam<Release>,
    #[id = "ratio"] ratio: EnumParam<Ratio>,
    #[id = "schpf"] schpf: FloatParam,
    #[id = "mix"] mix: FloatParam,
}

impl Default for P {
    fn default() -> Self {
        Self {
            editor: ip::editor(960, 540),
            thresh: ip::db("Threshold", 0.0, -15.0, 15.0),
            makeup: ip::db("Make Up", 0.0, 0.0, 15.0),
            attack: EnumParam::new("Attack", Attack::A1),
            release: EnumParam::new("Release", Release::Auto),
            ratio: EnumParam::new("Ratio", Ratio::R2),
            schpf: ip::hz_or_off(ip::centred("SC Filter", 0.0, 0.0, 500.0, 120.0), 0.0),
            mix: ip::percent("Mix", 100.0),
        }
    }
}

impl P {
    fn to_dsp(&self, _base: GBusParams) -> GBusParams {
        const AT: [f64; 6] = [0.1, 0.3, 1.0, 3.0, 10.0, 30.0];
        const RL: [f64; 5] = [0.1, 0.3, 0.6, 1.2, 0.0];
        const RA: [f64; 3] = [2.0, 4.0, 10.0];
        let hpf = self.schpf.eff() as f64;
        GBusParams {
            thresh_db: self.thresh.eff() as f64,
            makeup_db: self.makeup.eff() as f64,
            attack_ms: AT[self.attack.eff() as usize],
            release_s: RL[self.release.eff() as usize],
            ratio: RA[self.ratio.eff() as usize],
            sc_hpf_hz: if hpf < 20.0 { 0.0 } else { hpf },
            mix: self.mix.eff() as f64 / 100.0,
        }
    }
}

/// The static transfer curve of a copy of the model with these settings (probe thread).
fn analyze(p: &GBusParams, sr: f32) -> Analysis {
    let mut d = Box::<GBus>::default();
    d.p = *p;
    d.prepare(sr as f64);
    d.set_params(*p);
    d.reset();
    Analysis { transfer: probe::transfer(sr, 0.25, |l, r| d.process(l, r)), ..Default::default() }
}

ij_ui::ij_device_plugin! {
    plugin: GBusPlugin, params: P, dsp: GBus, dsp_params: GBusParams,
    name: "Topology G-Bus", tag: "Bus Compressor", blurb: "Console bus compressor. Feedback detector and measured transfer curves modeled.", clap_id: "com.ironjawaudio.gbus", description: "Console bus compressor",
    vst3_id: b"IronjawIJGBus001", clap_features: [ClapFeature::Compressor], vst3_categories: [Vst3SubCategory::Dynamics],
    display_h: DISPLAY_H,
    display: |p| vec![Pane::Transfer { tag: ratio_tag(&p.ratio) }, Pane::GrHistory, Pane::Levels],
    strip: |ui, s, p| {
        group(ui, |ui| {
            Knob::new(&p.thresh, s).dial().bipolar().scale(7, 5, 1).show(ui);
            Knob::new(&p.makeup, s).dial().scale(4, 5, 1).show(ui);
        });
        group(ui, |ui| {
            column(ui, 300.0, |ui| {
                Segmented::new(&p.ratio, s).width(300.0).show(ui);
                Segmented::new(&p.attack, s).width(300.0).show(ui);
                Segmented::new(&p.release, s).width(300.0).show(ui);
            });
        });
        group(ui, |ui| {
            Knob::new(&p.schpf, s).label("SC HPF").dial().marks(&[0.0, 60.0, 120.0, 250.0, 500.0]).show(ui);
            Knob::new(&p.mix, s).dial().show(ui);
        });
    },
    analyze: analyze
}
