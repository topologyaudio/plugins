// One-off: applies the IronJaw layouts, names and window sizes to the six plugin crates (kept for reference).
const fs = require('fs'), path = require('path');
const dir = path.join(__dirname, '..', 'plugins');
const L = {
  gbus: { size: [960, 340], head: `plugin: GBusPlugin, params: P, dsp: GBus, dsp_params: GBusParams,
    name: "Topology G-Bus", tag: "Bus Compressor", blurb: "Console bus compressor. Modeled analog, 4x oversampled detector.", clap_id: "com.ironjawaudio.gbus", description: "Console bus compressor",
    vst3_id: b"IronjawIJGBus001", clap_features: [ClapFeature::Compressor], vst3_categories: [Vst3SubCategory::Dynamics],`,
    body: `
            section(ui, "Compressor", |ui| {
                Knob::new(&p.thresh, s).bipolar().big().show(ui);
                Knob::new(&p.makeup, s).big().show(ui);
            });
            section(ui, "Timing", |ui| {
                ui.vertical(|ui| {
                    Segmented::new(&p.ratio, s).width(320.0).show(ui);
                    Segmented::new(&p.attack, s).width(320.0).show(ui);
                    Segmented::new(&p.release, s).width(320.0).show(ui);
                });
            });
            section(ui, "Sidechain + Blend", |ui| {
                Knob::new(&p.schpf, s).label("SC HPF").show(ui);
                Knob::new(&p.mix, s).show(ui);
            });` },
  peq1a: { size: [940, 375], head: `plugin: PEq1APlugin, params: P, dsp: PEq1A, dsp_params: PEq1AParams,
    name: "Topology P-EQ 1A", tag: "Program EQ", blurb: "Passive tube program equalizer. Tube make-up stage and output transformer modeled.", clap_id: "com.ironjawaudio.peq1a", description: "Passive tube program equalizer",
    vst3_id: b"IronjawIJPEq1A01", clap_features: [ClapFeature::Equalizer], vst3_categories: [Vst3SubCategory::Eq],`,
    body: `
            section(ui, "Low Frequency", |ui| {
                ui.vertical(|ui| {
                    Segmented::new(&p.lf, s).label("Freq (Hz)").width(246.0).show(ui);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = ij_ui::theme::GAP;
                        Knob::new(&p.lf_boost, s).label("Boost").big().show(ui);
                        Knob::new(&p.lf_atten, s).label("Atten").big().show(ui);
                    });
                });
            });
            section(ui, "High Frequency", |ui| {
                ui.vertical(|ui| {
                    Segmented::new(&p.hf, s).label("Freq (Hz)").width(300.0).show(ui);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = ij_ui::theme::GAP;
                        Knob::new(&p.hf_boost, s).label("Boost").big().show(ui);
                        Knob::new(&p.hf_q, s).label("Bandwidth").show(ui);
                    });
                });
            });
            section(ui, "High Cut + Output", |ui| {
                ui.vertical(|ui| {
                    Segmented::new(&p.hf_atten_f, s).label("Freq (Hz)").width(190.0).show(ui);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = ij_ui::theme::GAP;
                        Knob::new(&p.hf_atten, s).label("Atten").show(ui);
                        Knob::new(&p.output, s).bipolar().show(ui);
                    });
                });
            });` },
  fet76: { size: [890, 345], head: `plugin: Fet76Plugin, params: P, dsp: Fet76, dsp_params: Fet76Params,
    name: "Topology FET-76", tag: "FET Limiter", blurb: "FET limiting amplifier. JFET gain cell and class A output stage modeled.", clap_id: "com.ironjawaudio.fet76", description: "FET limiting amplifier",
    vst3_id: b"IronjawIJFet7601", clap_features: [ClapFeature::Compressor, ClapFeature::Limiter], vst3_categories: [Vst3SubCategory::Dynamics],`,
    body: `
            section(ui, "Gain", |ui| {
                Knob::new(&p.input, s).big().show(ui);
                Knob::new(&p.output, s).big().show(ui);
            });
            section(ui, "Timing", |ui| {
                Knob::new(&p.attack, s).show(ui);
                Knob::new(&p.release, s).show(ui);
            });
            section(ui, "Ratio + Blend", |ui| {
                ui.vertical(|ui| {
                    Segmented::new(&p.ratio, s).width(250.0).show(ui);
                    Knob::new(&p.mix, s).show(ui);
                });
            });` },
  opto2a: { size: [720, 345], head: `plugin: Opto2APlugin, params: P, dsp: Opto2A, dsp_params: Opto2AParams,
    name: "Topology Opto-2A", tag: "Opto Leveler", blurb: "Optical tube leveling amplifier. Opto cell memory and tube output modeled.", clap_id: "com.ironjawaudio.opto2a", description: "Optical tube leveling amplifier",
    vst3_id: b"IronjawIJOpto2A1", clap_features: [ClapFeature::Compressor], vst3_categories: [Vst3SubCategory::Dynamics],`,
    body: `
            section(ui, "Leveling", |ui| {
                Knob::new(&p.gain, s).big().show(ui);
                Knob::new(&p.pr, s).big().show(ui);
            });
            section(ui, "Detector", |ui| {
                ui.vertical(|ui| {
                    Segmented::new(&p.mode, s).width(180.0).show(ui);
                    Knob::new(&p.emphasis, s).show(ui);
                });
            });
            section(ui, "Blend", |ui| {
                Knob::new(&p.mix, s).show(ui);
            });` },
  api2500: { size: [920, 440], head: `plugin: Api2500Plugin, params: P, dsp: Api2500, dsp_params: Api2500Params,
    name: "Topology 2500", tag: "VCA Bus Compressor", blurb: "VCA bus compressor with Thrust. Feed-forward and feedback topologies modeled.", clap_id: "com.ironjawaudio.vca2500", description: "VCA bus compressor with Thrust",
    vst3_id: b"IronjawIJ2500001", clap_features: [ClapFeature::Compressor], vst3_categories: [Vst3SubCategory::Dynamics],`,
    body: `
            section(ui, "Level", |ui| {
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = ij_ui::theme::GAP;
                        Knob::new(&p.thresh, s).big().show(ui);
                        Knob::new(&p.gain, s).big().show(ui);
                    });
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = ij_ui::theme::GAP;
                        ui.add_space(14.0);
                        Knob::new(&p.vari, s).label("Vari Release").show(ui);
                        ui.add_space(14.0);
                        Knob::new(&p.mix, s).show(ui);
                    });
                });
            });
            section(ui, "Dynamics", |ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 14.0;
                    Segmented::new(&p.ratio, s).width(300.0).show(ui);
                    Segmented::new(&p.attack, s).width(300.0).show(ui);
                    Segmented::new(&p.release, s).width(300.0).show(ui);
                });
            });
            section(ui, "Tone", |ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 14.0;
                    Segmented::new(&p.knee, s).width(170.0).show(ui);
                    Segmented::new(&p.thrust, s).width(170.0).show(ui);
                    Segmented::new(&p.ty, s).width(170.0).show(ui);
                });
            });` },
  tape800: { size: [840, 315], head: `plugin: Tape800Plugin, params: P, dsp: Tape800, dsp_params: Tape800Params,
    name: "Topology Tape 800", tag: "Tape Machine", blurb: "24-track tape machine. Hysteresis, head bump and emphasis EQ modeled.", clap_id: "com.ironjawaudio.tape800", description: "24-track tape machine",
    vst3_id: b"IronjawIJTape801", clap_features: [ClapFeature::Distortion], vst3_categories: [Vst3SubCategory::Distortion],`,
    body: `
            section(ui, "Levels", |ui| {
                Knob::new(&p.input, s).bipolar().big().show(ui);
                Knob::new(&p.output, s).bipolar().big().show(ui);
            });
            section(ui, "Machine", |ui| {
                ui.vertical(|ui| {
                    Segmented::new(&p.ips, s).width(200.0).show(ui);
                    Segmented::new(&p.eq, s).width(200.0).show(ui);
                });
                ui.vertical(|ui| {
                    Segmented::new(&p.tape, s).width(230.0).show(ui);
                    Segmented::new(&p.cal, s).width(230.0).show(ui);
                });
            });` },
};
for (const [k, v] of Object.entries(L)) {
  const f = path.join(dir, `ij-${k}`, 'src', 'lib.rs');
  let s = fs.readFileSync(f, 'utf8');
  s = s.replace(/ip::editor\(\d+, \d+\)/, `ip::editor(${v.size[0]}, ${v.size[1]})`);
  s = s.replace(/^\/\/! IJ /m, '//! IronJaw ');
  const i = s.indexOf('ij_ui::ij_device_plugin! {');
  s = s.slice(0, i) + `ij_ui::ij_device_plugin! {
    ${v.head}
    body: |ui, s, p| {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = ij_ui::theme::GAP;${v.body}
        });
    }
}
`;
  fs.writeFileSync(f, s);
}
console.log('ok');
