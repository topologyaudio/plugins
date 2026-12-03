//! ij-tap-probe: look at the taps on this machine without a DAW, or feed one.
//!
//! ```text
//! ij-tap-probe list
//! ij-tap-probe watch <name or id> [--seconds 10]
//! ij-tap-probe tone [--name Probe] [--rate 48000] [--hz 110] [--seconds 30] [--pulse]
//! ```
//!
//! `tone` publishes a sine (with `--pulse`: four short bursts a second, like a kick) with no
//! timeline, so a plugin in a DAW can be keyed from it. Every command takes `--segment NAME` to
//! use another segment than the one plugins share. `ramp` is for the crate's own tests.
use ij_tap::{kind, kind_text, Describe, InstanceId, Reader, Taps, GLOBAL_NAME, NO_TIME, TAP_IN};
use std::time::{Duration, Instant};

struct Args(Vec<String>);
impl Args {
    fn flag(&self, name: &str) -> bool {
        self.0.iter().any(|a| a == name)
    }
    fn value(&self, name: &str) -> Option<&str> {
        self.0.iter().position(|a| a == name).and_then(|i| self.0.get(i + 1)).map(String::as_str)
    }
    fn number<T: std::str::FromStr>(&self, name: &str, default: T) -> T {
        self.value(name).and_then(|v| v.parse().ok()).unwrap_or(default)
    }
    /// The first argument after the command that is not an option or an option's value.
    fn positional(&self) -> Option<&str> {
        let mut i = 1;
        while i < self.0.len() {
            if self.0[i].starts_with("--") {
                i += if self.0[i] == "--pulse" { 1 } else { 2 };
            } else {
                return Some(&self.0[i]);
            }
        }
        None
    }
}

fn main() {
    let args = Args(std::env::args().skip(1).collect());
    let command = args.0.first().map(String::as_str).unwrap_or("");
    let segment = args.value("--segment").unwrap_or(GLOBAL_NAME);
    let taps = match Taps::open(segment) {
        Ok(taps) => taps,
        Err(error) => {
            eprintln!("cannot open the segment {segment}: {error}");
            std::process::exit(2);
        }
    };
    let code = match command {
        "list" => list(&taps),
        "watch" => watch(&taps, &args),
        "tone" => tone(&taps, &args),
        "ramp" => ramp(&taps, &args),
        _ => {
            eprintln!("usage: ij-tap-probe list | watch <name or id> [--seconds N] | tone [--name N] [--rate R] [--hz F] [--seconds N] [--pulse]   (all: [--segment NAME])");
            2
        }
    };
    std::process::exit(code);
}

fn list(taps: &Taps) -> i32 {
    let sources = taps.sources();
    let config = taps.config();
    println!("{} of {} slots in use, {} frames per ring", sources.len(), config.slots, config.ring_frames);
    for s in &sources {
        println!(
            "{}  {}  {}  {:>7} Hz  pid {:<6} {}  {}",
            s.id,
            kind_text(s.kind),
            kind_text(s.tap),
            s.sample_rate,
            s.pid,
            if s.active { "writing" } else { "idle   " },
            s.name
        );
    }
    0
}

fn watch(taps: &Taps, args: &Args) -> i32 {
    let Some(wanted) = args.positional() else {
        eprintln!("watch needs a source name (or part of it) or an id");
        return 2;
    };
    let sources = taps.sources();
    let lower = wanted.to_lowercase();
    let Some(source) = sources.iter().find(|s| s.id.to_string() == lower || s.name.to_lowercase().contains(&lower)) else {
        eprintln!("no source matches {wanted:?}; try `ij-tap-probe list`");
        return 1;
    };
    println!("watching {} ({} {}, {} Hz)", source.name, kind_text(source.kind), kind_text(source.tap), source.sample_rate);
    let mut reader = Reader::new(taps, source.sample_rate);
    reader.set_source(Some(source.source));
    let block = (source.sample_rate as usize / 5).clamp(256, 65536);
    let mut buffer = vec![0.0f32; block];
    let until = Instant::now() + Duration::from_secs_f64(args.number("--seconds", 10.0));
    while Instant::now() < until {
        std::thread::sleep(Duration::from_millis(200));
        let result = reader.read(&mut buffer, NO_TIME);
        let peak = buffer.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        let db = if peak > 0.0 { 20.0 * peak.log10() } else { f32::NEG_INFINITY };
        let bar = "#".repeat(((db + 60.0) / 2.0).clamp(0.0, 30.0) as usize);
        println!("{result:?}  {db:>7.1} dB  {bar}");
    }
    0
}

/// Writes whatever `fill` produces at the real-time pace of `rate`, for `seconds`.
fn publish(taps: &Taps, describe: &Describe, seconds: f64, mut fill: impl FnMut(&mut [f32], u64) -> i64) -> i32 {
    let mut publisher = match taps.claim(describe) {
        Ok(p) => p,
        Err(error) => {
            eprintln!("cannot claim a slot: {error}");
            return 1;
        }
    };
    println!("publishing as {}", publisher.id());
    let rate = describe.sample_rate as f64;
    let start = Instant::now();
    let mut written = 0u64;
    let mut block = [0.0f32; 256];
    while start.elapsed().as_secs_f64() < seconds {
        let due = (start.elapsed().as_secs_f64() * rate) as u64;
        while written < due {
            let time = fill(&mut block, written);
            publisher.write(&block, time);
            written += block.len() as u64;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    0
}

fn tone(taps: &Taps, args: &Args) -> i32 {
    let rate: f32 = args.number("--rate", 48000.0);
    let hz: f64 = args.number("--hz", 110.0);
    let pulse = args.flag("--pulse");
    let describe = Describe {
        id: InstanceId::random(),
        tap: TAP_IN,
        kind: kind(b"PROB"),
        name: args.value("--name").unwrap_or("Probe"),
        sample_rate: rate,
    };
    publish(taps, &describe, args.number("--seconds", 30.0), |block, written| {
        for (i, sample) in block.iter_mut().enumerate() {
            let n = written + i as u64;
            let t = n as f64 / rate as f64;
            // a burst of 60 ms every quarter of a second
            let gate = if pulse && (t * 4.0).fract() > 0.24 { 0.0 } else { 1.0 };
            *sample = (0.5 * gate * (2.0 * std::f64::consts::PI * hz * t).sin()) as f32;
        }
        NO_TIME
    })
}

/// Test helper: publishes `test_signal` with a timeline that starts at `--start`.
fn ramp(taps: &Taps, args: &Args) -> i32 {
    let start: i64 = args.number("--start", 0);
    let describe = Describe {
        id: args.value("--id").and_then(|v| v.parse().ok()).unwrap_or_else(InstanceId::random),
        tap: TAP_IN,
        kind: kind(b"PROB"),
        name: args.value("--name").unwrap_or("Ramp"),
        sample_rate: args.number("--rate", 48000.0),
    };
    publish(taps, &describe, args.number("--seconds", 5.0), |block, written| {
        let time = start + written as i64;
        for (i, sample) in block.iter_mut().enumerate() {
            *sample = ij_tap::test_signal(time + i as i64);
        }
        time
    })
}
