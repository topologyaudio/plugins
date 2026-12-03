//! Tape 800: changing the machine setup (speed, tape, emphasis) while audio plays stays at the level
//! the settings give. Before, the filter states of the old setup were amplified without bound: +43 dB
//! from switching the tape type alone, +77 dBFS in the stress test with every dial random each block.
use ij_dsp::tape800::{Tape800, Tape800Params};

fn rng(s: &mut u64) -> f64 { *s ^= *s << 13; *s ^= *s >> 7; *s ^= *s << 17; (*s >> 11) as f64 / (1u64 << 53) as f64 }

fn run(mask: u32, seed0: u64) -> f64 {
    let mut t = Tape800::default();
    t.prepare(48_000.0);
    let mut s = seed0;
    let mut p = Tape800Params::default();
    let mut worst = 0.0f64;
    let ips = [7.5, 15.0, 30.0]; let tp = [250, 456, 900, 9]; let cal = [3.0, 6.0, 7.5, 9.0];
    for block in 0..(48_000 * 10 / 512) {
        if mask & 1 != 0 { p.input_db = -12.0 + 36.0 * rng(&mut s); }
        if mask & 2 != 0 { p.output_db = -12.0 + 24.0 * rng(&mut s); }
        if mask & 4 != 0 { p.ips = ips[(rng(&mut s) * 3.0) as usize % 3]; }
        if mask & 8 != 0 { p.tape = tp[(rng(&mut s) * 4.0) as usize % 4]; }
        if mask & 16 != 0 { p.cal_db = cal[(rng(&mut s) * 4.0) as usize % 4]; }
        if mask & 32 != 0 { p.ccir = rng(&mut s) < 0.5; }
        t.set_params(p);
        let mut l = vec![0f32; 512];
        for (i, v) in l.iter_mut().enumerate() {
            let n = (block * 512 + i) as f64 / 48_000.0;
            *v = (0.5 * (std::f64::consts::TAU * 110.0 * n).sin() + 0.3 * (std::f64::consts::TAU * 5000.0 * n).sin() + 0.2 * (rng(&mut s) * 2.0 - 1.0)) as f32;
        }
        let mut r = l.clone();
        t.process(&mut l, &mut r);
        for v in &l { worst = worst.max(v.abs() as f64); }
    }
    20.0 * worst.log10()
}

#[test]
fn switching_the_machine_setup_every_block_stays_at_level() {
    // speed, tape, emphasis, and the three together, at 0 dB in and out: the input peaks at 0 dBFS
    for (mask, name) in [(4, "speed"), (8, "tape"), (32, "emphasis"), (4 | 8 | 32, "all switches")] {
        let w = (0..3).map(|k| run(mask, 7 + k)).fold(f64::MIN, f64::max);
        assert!(w < 3.0, "{name}: peak {w:+.1} dBFS");
    }
    // with every dial random the peak is the gain the dials ask for (input +24 dB and output +12 dB
    // into a saturating tape), not a runaway
    let w = (0..3).map(|k| run(63, 7 + k)).fold(f64::MIN, f64::max);
    assert!(w < 30.0, "all dials: peak {w:+.1} dBFS");
}
