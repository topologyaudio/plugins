//! ij-render <model> <in.wav> <out.wav> [knob=value ...] [@voicing.txt]
//! Same CLI and behaviour as IronjawClassics tools/ijrender.cpp: knobs fall back to fit variables,
//! voicing files hold "name value" pairs, 1 s of silence preroll, output trimmed by the model latency,
//! written as stereo float32 WAV (tools/wavio.h format).

mod wav;

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 4 {
        println!("usage: ij-render <model> <in.wav> <out.wav> [knob=v] [@voicing.txt]");
        return ExitCode::from(2);
    }
    let Some(mut m) = ij_dsp::make_model(&args[1]) else {
        eprintln!("unknown model {}", args[1]);
        return ExitCode::from(1);
    };
    let Some(mut w) = wav::read(&args[2]) else {
        eprintln!("read failed");
        return ExitCode::from(1);
    };
    for a in &args[4..] {
        if let Some(path) = a.strip_prefix('@') {
            // like `while (f >> name >> v)`: stop at the first token pair that does not parse
            let text = std::fs::read_to_string(path).unwrap_or_default();
            let mut it = text.split_whitespace();
            while let (Some(name), Some(val)) = (it.next(), it.next()) {
                let Ok(v) = val.parse::<f64>() else { break };
                if !m.set_var(name, v) {
                    eprintln!("unknown var {name}");
                }
            }
            continue;
        }
        let (k, v) = match a.split_once('=') {
            Some((k, v)) => (k, v.trim().parse::<f64>()),
            None => (a.as_str(), "".parse::<f64>()),
        };
        let Ok(v) = v else {
            eprintln!("bad value in {a}");
            return ExitCode::from(1);
        };
        if !m.set_knob(k, v) && !m.set_var(k, v) {
            eprintln!("unknown knob {k}");
            return ExitCode::from(1);
        }
    }
    m.prepare(w.sr as f64);
    m.reset_with_params();
    // 1 s of silence first, like vstrender's preroll
    let mut zl = vec![0.0f32; w.sr as usize];
    let mut zr = vec![0.0f32; w.sr as usize];
    m.process(&mut zl, &mut zr);
    let lat = m.latency();
    let n = w.l.len();
    w.l.resize(n + lat, 0.0);
    w.r.resize(n + lat, 0.0);
    m.process(&mut w.l, &mut w.r);
    w.l.drain(..lat);
    w.r.drain(..lat);
    if !wav::write(&args[3], &w) {
        eprintln!("write failed");
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}
