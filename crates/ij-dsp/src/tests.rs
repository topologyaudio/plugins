use super::*;

const MODELS: [&str; 6] = ["gbus", "peq1a", "fet76", "api2500", "tape800", "opto2a"];

fn prepared(name: &str, sr: f64) -> Box<dyn Model> {
    let mut m = make_model(name).unwrap();
    m.prepare(sr);
    m.reset_with_params();
    m
}

fn run(m: &mut dyn Model, mut l: Vec<f32>, mut r: Vec<f32>) -> (Vec<f32>, Vec<f32>) {
    for (cl, cr) in l.chunks_mut(512).zip(r.chunks_mut(512)) {
        m.process(cl, cr);
    }
    (l, r)
}

fn sine(n: usize, f: f64, amp: f64, sr: f64) -> Vec<f32> {
    (0..n).map(|i| (amp * (2.0 * std::f64::consts::PI * f * i as f64 / sr).sin()) as f32).collect()
}

#[test]
fn latency_matches_cpp() {
    for sr in [44100.0, 48000.0] {
        for (name, lat) in [("gbus", 0), ("peq1a", 48), ("fet76", 48), ("api2500", 48), ("opto2a", 48), ("tape800", 74)] {
            assert_eq!(prepared(name, sr).latency(), lat, "{name} at {sr}");
        }
    }
}

#[test]
fn silence_stays_finite_and_quiet() {
    for name in MODELS {
        let mut m = prepared(name, 48000.0);
        let (l, r) = run(m.as_mut(), vec![0.0; 48000], vec![0.0; 48000]);
        for x in l.iter().chain(r.iter()) {
            assert!(x.is_finite(), "{name}: non-finite on silence");
            assert!(x.abs() < 1e-6, "{name}: output {x} on silence");
        }
    }
}

#[test]
fn extreme_input_stays_finite() {
    let sr = 44100.0;
    for name in MODELS {
        let mut m = prepared(name, sr);
        // +24 dBFS square, full-scale impulses and DC: nothing may blow up
        let mut l: Vec<f32> = (0..20000).map(|i| if (i / 50) % 2 == 0 { 16.0 } else { -16.0 }).collect();
        let mut r = vec![0.0f32; 20000];
        r[100] = 1.0;
        for x in r[5000..].iter_mut() {
            *x = 4.0;
        }
        l.extend(std::iter::repeat(0.0).take(20000));
        r.extend(std::iter::repeat(0.0).take(20000));
        let (l, r) = run(m.as_mut(), l, r);
        assert!(l.iter().chain(r.iter()).all(|x| x.is_finite()), "{name}: non-finite on extreme input");
        let gr = m.gr_db();
        assert!(gr.is_nan() || gr >= 0.0, "{name}: gr {gr}");
    }
}

#[test]
fn impulse_response_peaks_after_latency() {
    let sr = 48000.0;
    for name in MODELS {
        let mut m = prepared(name, sr);
        let lat = m.latency();
        let mut l = vec![0.0f32; 4096];
        l[1000] = 0.01; // small: compressors stay linear
        let r = l.clone();
        let (l, r) = run(m.as_mut(), l, r);
        let pk = (0..l.len()).max_by(|&a, &b| l[a].abs().partial_cmp(&l[b].abs()).unwrap()).unwrap();
        assert!(l[pk].abs() > 0.002, "{name}: impulse lost ({})", l[pk]);
        assert!((pk as isize - (1000 + lat) as isize).abs() <= 2, "{name}: peak at {pk}, expected {}", 1000 + lat);
        assert_eq!(l, r, "{name}: identical channels must give identical output");
    }
}

#[test]
fn small_sine_passes_near_unity_and_compressors_compress() {
    let sr = 44100.0;
    let n = 44100;
    let rms = |x: &[f32]| (x.iter().map(|&v| (v as f64) * (v as f64)).sum::<f64>() / x.len() as f64).sqrt();
    for name in MODELS {
        let mut m = prepared(name, sr);
        let x = sine(n, 1000.0, 0.01, sr);
        let (l, _) = run(m.as_mut(), x.clone(), x.clone());
        let g = 20.0 * (rms(&l[n / 2..]) / rms(&x[n / 2..])).log10();
        // defaults: all within a modest range of unity at -40 dBFS (FET-76 / Opto have knob gain)
        assert!(g.abs() < 30.0, "{name}: small-signal gain {g} dB");
    }
    // a loud sine must cause gain reduction on every compressor
    for name in ["gbus", "fet76", "api2500", "opto2a"] {
        let mut m = make_model(name).unwrap();
        if name == "gbus" {
            m.set_knob("thresh", -15.0);
        }
        m.prepare(sr);
        m.reset_with_params();
        let x = sine(n, 1000.0, 0.9, sr);
        run(m.as_mut(), x.clone(), x);
        assert!(m.gr_db() > 1.0, "{name}: gr {} dB on a loud sine", m.gr_db());
    }
}

#[test]
fn knob_and_var_names() {
    let mut g = GBus::default();
    assert!(g.set_knob("schpf", 100.0) && g.p.sc_hpf_hz == 100.0);
    assert!(g.set_var("fbCapRatio", 0.1) && g.v.fb_cap_ratio == 0.1);
    assert!(!g.set_knob("nope", 1.0) && !g.set_var("nope", 1.0));
    let mut f = Fet76::default();
    assert!(f.set_knob("input", 0.0) && f.p.input == 1.0);
    assert!(f.set_knob("input", -24.0) && (f.p.input - 0.5).abs() < 1e-12);
    assert!(f.set_var("as3", -1.0) && f.v.ash[3] == -1.0);
    assert!(f.set_var("r7", 0.2) && f.v.rel[6] == 0.2);
    assert!(f.set_var("rl7", 0.2) && f.v.rl7 == 0.2);
    let mut t = Tape800::default();
    assert!(t.set_var("lT_15_gp9", 1.5) && t.set_var("hpF", 4.0));
    assert_eq!(Tape800::fit_var_count(), 106);
    assert_eq!(Tape800::fit_var_name(0), "lfF_7");
    assert!(t.set_knob("tape", 9.0) && t.p.tape == 9);
    let mut a = Api2500::default();
    assert!(a.set_knob("fb", 1.0) && a.p.old_fb && a.set_var("at6", 0.1));
    let mut o = Opto2A::default();
    assert!(o.set_knob("limit", 1.0) && o.p.limit && o.set_var("clipPos", 0.5));
    let mut e = PEq1A::default();
    assert!(e.set_knob("hfq", 3.0) && e.set_var("makeupDb", 24.0));
    assert!(e.gr_db().is_nan() && t.gr_db().is_nan());
}

#[test]
fn tables_converted() {
    // spot checks against the C++ literals
    assert_eq!(tables::gbus::GAIN[0][0], 0.120);
    assert_eq!(tables::fet76::OUT_GAIN[19], 30.809);
    assert_eq!(tables::fet76_clip::K_TAB[0], 4.4773774f64 as f32);
    assert_eq!(tables::opto2a_clip::K_TAB[2048], -1.7119023f64 as f32);
    assert_eq!(tables::tape800_curves::K_L[0][0], 0.0024680991);
    assert_eq!(tables::tape800_voicing::VAR_DEF[105], 5.65968900);
    assert_eq!(tables::opto2a::GAIN_TAB[0], -46.447);
}

#[test]
fn bad_samples_do_not_panic_or_stick() {
    let sr = 48000.0;
    for name in MODELS {
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut m = prepared(name, sr);
            let mut l = sine(24000, 220.0, 0.5, sr);
            let mut r = sine(24000, 220.0, 0.5, sr);
            l[1000] = bad;
            r[1001] = bad;
            for x in l[4000..4100].iter_mut().chain(r[4050..4200].iter_mut()) {
                *x = bad;
            }
            let (l, r) = run(m.as_mut(), l, r);
            assert!(l.iter().chain(r.iter()).all(|x| x.is_finite()), "{name}: {bad} reached the output");
            // and the model keeps working afterwards: nothing is stuck in its state
            let (l2, r2) = run(m.as_mut(), sine(24000, 220.0, 0.5, sr), sine(24000, 220.0, 0.5, sr));
            assert!(l2.iter().chain(r2.iter()).all(|x| x.is_finite()), "{name}: not finite after {bad}");
            assert!(l2[12000..].iter().any(|x| x.abs() > 1e-3), "{name}: silent after {bad}");
        }
    }
}

#[test]
fn a_whole_block_of_bad_samples_is_survived() {
    for name in MODELS {
        let mut m = prepared(name, 44100.0);
        let (l, r) = run(m.as_mut(), vec![f32::NAN; 4096], vec![f32::INFINITY; 4096]);
        assert!(l.iter().chain(r.iter()).all(|x| x.is_finite()), "{name}");
    }
}

#[test]
fn scrub_leaves_finite_samples_bit_identical() {
    let src: Vec<f32> = vec![0.0, -0.0, 1.0, -1.0, f32::MIN_POSITIVE, 1.0e-40, -3.4e38, 3.4e38, 0.123_456_79];
    let (mut l, mut r) = (src.clone(), src.clone());
    common::scrub(&mut l, &mut r);
    for (a, b) in src.iter().zip(l.iter().zip(r.iter())) {
        assert_eq!(a.to_bits(), b.0.to_bits());
        assert_eq!(a.to_bits(), b.1.to_bits());
    }
    let (mut l, mut r) = (vec![f32::NAN, 0.5, f32::INFINITY], vec![f32::NEG_INFINITY, -0.5, f32::NAN]);
    common::scrub(&mut l, &mut r);
    assert_eq!((l, r), (vec![0.0, 0.5, 0.0], vec![0.0, -0.5, 0.0]));
}

#[test]
fn the_triode_table_lookup_takes_any_number() {
    let mut t = analog::Triode::default();
    t.configure(48000.0);
    for v in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 1.0e300, -1.0e300, 0.0] {
        let _ = t.lookup_v(v);   // must not panic
    }
    assert!(t.lookup_v(0.0).is_finite());
}
