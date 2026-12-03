#![allow(semicolon_in_expressions_from_non_local_macros)] // upstream vst3-sys vtable macro
//! Topology Tape 800: 24-track tape machine.
use ij_dsp::tape800::{Tape800, Tape800Params};
use ij_ui::bench::{probe, DISPLAY_H};
use ij_ui::{column, group, params as ip, Analysis, EguiState, Knob, Pane, Segmented};
use ij_ui::link::Eff;
use nih_plug::prelude::*;
use std::sync::Arc;

#[derive(Enum, PartialEq, Clone, Copy)]
enum Ips {
    #[name = "7.5"] I75,
    #[name = "15"] I15,
    #[name = "30"] I30,
}
#[derive(Enum, PartialEq, Clone, Copy)]
enum Tape {
    #[name = "250"] T250,
    #[name = "456"] T456,
    #[name = "900"] T900,
    #[name = "GP9"] Gp9,
}
#[derive(Enum, PartialEq, Clone, Copy)]
enum Cal {
    #[name = "+3"] C3,
    #[name = "+6"] C6,
    #[name = "+7.5"] C75,
    #[name = "+9"] C9,
}
#[derive(Enum, PartialEq, Clone, Copy)]
enum Emph {
    #[name = "NAB"] Nab,
    #[name = "CCIR"] Ccir,
}

#[derive(Params)]
pub struct P {
    // a new key: windows saved in the first layout's size are not restored into this one
    #[persist = "editor-bench"]
    editor: Arc<EguiState>,
    #[id = "input"] input: FloatParam,
    #[id = "output"] output: FloatParam,
    #[id = "ips"] ips: EnumParam<Ips>,
    #[id = "tape"] tape: EnumParam<Tape>,
    #[id = "cal"] cal: EnumParam<Cal>,
    #[id = "eq"] eq: EnumParam<Emph>,
}

impl Default for P {
    fn default() -> Self {
        Self {
            editor: ip::editor(960, 540),
            input: ip::db("Input", 0.0, -12.0, 24.0),
            output: ip::db("Output", 0.0, -12.0, 12.0),
            ips: EnumParam::new("Speed (IPS)", Ips::I15),
            tape: EnumParam::new("Tape", Tape::T456),
            cal: EnumParam::new("Cal Level (dB)", Cal::C6),
            eq: EnumParam::new("Emphasis EQ", Emph::Nab),
        }
    }
}

impl P {
    fn to_dsp(&self, _base: Tape800Params) -> Tape800Params {
        const IPS: [f64; 3] = [7.5, 15.0, 30.0];
        const CAL: [f64; 4] = [3.0, 6.0, 7.5, 9.0];
        const TP: [i32; 4] = [250, 456, 900, 9];
        Tape800Params {
            input_db: self.input.eff() as f64,
            output_db: self.output.eff() as f64,
            ips: IPS[self.ips.eff() as usize],
            tape: TP[self.tape.eff() as usize],
            cal_db: CAL[self.cal.eff() as usize],
            ccir: self.eq.eff() == Emph::Ccir,
        }
    }
}

fn model(p: &Tape800Params, sr: f32) -> Box<Tape800> {
    let mut d = Box::<Tape800>::default();
    d.p = *p;
    d.prepare(sr as f64);
    d.set_params(*p);
    d.reset();
    d
}

/// Small-signal response and the harmonics of a 1 kHz tone at -12 dBFS, from copies of the
/// model with these settings (probe thread).
fn analyze(p: &Tape800Params, sr: f32) -> Analysis {
    let mut a = model(p, sr);
    let mut b = model(p, sr);
    Analysis {
        response: probe::response(sr, 120, |l, r| a.process(l, r)),
        harmonics: probe::harmonics(sr, -12.0, 7, |l, r| b.process(l, r)),
        ..Default::default()
    }
}

ij_ui::ij_device_plugin! {
    plugin: Tape800Plugin, params: P, dsp: Tape800, dsp_params: Tape800Params,
    name: "Topology Tape 800", tag: "Tape Machine", blurb: "24-track tape machine. Tape saturation curve and the record, repro and emphasis EQs modeled.", clap_id: "com.ironjawaudio.tape800", description: "24-track tape machine",
    vst3_id: b"IronjawIJTape801", clap_features: [ClapFeature::Distortion], vst3_categories: [Vst3SubCategory::Distortion],
    display_h: DISPLAY_H,
    display: |_p| vec![
        Pane::Response { markers: Vec::new(), range_db: 12.0, legend: None },
        Pane::Harmonics { caption: "1 kHz at \u{2212}12 dBFS".into() },
        Pane::Levels,
    ],
    strip: |ui, s, p| {
        group(ui, |ui| {
            Knob::new(&p.input, s).dial().bipolar().scale(7, 6, 1).show(ui);
            Knob::new(&p.output, s).dial().bipolar().scale(5, 6, 1).show(ui);
        });
        group(ui, |ui| {
            column(ui, 200.0, |ui| {
                Segmented::new(&p.ips, s).width(200.0).show(ui);
                Segmented::new(&p.eq, s).width(200.0).show(ui);
            });
        });
        group(ui, |ui| {
            column(ui, 230.0, |ui| {
                Segmented::new(&p.tape, s).width(230.0).show(ui);
                Segmented::new(&p.cal, s).width(230.0).show(ui);
            });
        });
    },
    analyze: analyze
}
