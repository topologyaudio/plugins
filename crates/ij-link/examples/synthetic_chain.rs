//! Two linked instances on one "channel": A's output is B's input, fed in different block sizes.
//! Run next to `ij-link-monitor` with the same IJ_LINK_DIR; the monitor reports the chain A -> B.
//!   cargo run -p ij-link --example synthetic_chain [seconds]
//! `synthetic_chain idle <seconds>` only registers the two instances and waits (cost with no hub).
use ij_link::client::{Info, Link, SetOutcome, Source};
use ij_link::proto::{ParamInfo, SetValue};
use std::sync::Arc;
use std::time::{Duration, Instant};

struct Silent;
impl Source for Silent {
    fn schema(&self) -> Vec<ParamInfo> {
        Vec::new()
    }
    fn sample(&self, _: &mut Vec<(f32, f32)>) {}
    fn display(&self, _: usize, _: f32) -> String {
        String::new()
    }
    fn set(&self, _: &[(usize, SetValue)], _: &str) -> SetOutcome {
        SetOutcome::default()
    }
}

fn main() {
    let a = Link::new(Info { slug: "synth-a".into(), name: "Synthetic A".into(), version: "1".into() }, Arc::new(Silent));
    let b = Link::new(Info { slug: "synth-b".into(), name: "Synthetic B".into(), version: "1".into() }, Arc::new(Silent));
    a.start();
    b.start();
    // "idle <secs>": only register and wait (to measure the cost with no hub)
    if std::env::args().nth(1).as_deref() == Some("idle") {
        let secs: u64 = std::env::args().nth(2).and_then(|x| x.parse().ok()).unwrap_or(30);
        std::thread::sleep(Duration::from_secs(secs));
        return;
    }
    println!("A {}\nB {}", a.id(), b.id());
    let (mut fa, mut fb) = (a.fingerprinter(), b.fingerprinter());
    let mut s = 0x1234_5678u32;
    let start = Instant::now();
    let secs: f64 = std::env::args().nth(1).and_then(|x| x.parse().ok()).unwrap_or(6.0);
    let mut sent = 0usize;
    while start.elapsed().as_secs_f64() < secs {
        // 100 ms of 48 kHz stereo noise per round
        let n = 4800;
        let x: Vec<f32> = (0..n)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                (s >> 8) as f32 / (1u32 << 24) as f32 - 0.5
            })
            .collect();
        let y: Vec<f32> = x.iter().map(|v| v * 0.5).collect();
        let z: Vec<f32> = y.iter().map(|v| v.tanh()).collect();
        if a.linked() {
            for k in (0..n).step_by(480) {
                fa.input(&[&x[k..k + 480], &x[k..k + 480]]);
                fa.output(&[&y[k..k + 480], &y[k..k + 480]]);
            }
            // B sees the same stream in 512-frame blocks
            for k in (0..n).step_by(512) {
                let e = (k + 512).min(n);
                fb.input(&[&y[k..e], &y[k..e]]);
                fb.output(&[&z[k..e], &z[k..e]]);
            }
            sent += n;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    println!("fed {sent} frames per instance while linked");
}
