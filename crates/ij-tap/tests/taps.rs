//! One process, private segments: the registry and the read rules.
use ij_tap::envelope::{Band, Envelope};
use ij_tap::{kind, test_signal, Config, Describe, InstanceId, Publisher, Read, Reader, TapError, Taps, Target, NO_TIME, TAP_IN, TAP_OUT};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const RATE: f32 = 48000.0;

fn small() -> Taps {
    Taps::private(Config { slots: 8, ring_frames: 1 << 14 }).unwrap()
}
fn describe(id: InstanceId, name: &str) -> Describe<'_> {
    Describe { id, tap: TAP_IN, kind: kind(b"TEST"), name, sample_rate: RATE }
}
/// Writes `frames` of the test signal starting at timeline sample `time`, in blocks of `block`.
fn write_signal(publisher: &mut Publisher, time: i64, frames: usize, block: usize) {
    let mut done = 0;
    while done < frames {
        let n = block.min(frames - done);
        let at = time + done as i64;
        let samples: Vec<f32> = (0..n).map(|i| test_signal(at + i as i64)).collect();
        publisher.write(&samples, at);
        done += n;
    }
}
fn reader_on(taps: &Taps, publisher: &Publisher) -> Reader {
    let mut reader = Reader::new(taps, RATE);
    reader.set_source(Some(publisher.source()));
    reader
}
fn assert_signal(dst: &[f32], time: i64) {
    for (i, v) in dst.iter().enumerate() {
        assert_eq!(*v, test_signal(time + i as i64), "sample {i} of a read at {time}");
    }
}

#[test]
fn claim_shows_up_in_the_list_and_release_removes_it() {
    let taps = small();
    let before = taps.registry_seq();
    let id = InstanceId::random();
    let publisher = taps.claim(&describe(id, "Kick")).unwrap();
    assert_eq!(publisher.id(), id);
    assert_ne!(taps.registry_seq(), before);
    let sources = taps.sources();
    assert_eq!(sources.len(), 1);
    let s = &sources[0];
    assert_eq!((s.id, s.tap, s.kind, s.name.as_str(), s.sample_rate), (id, TAP_IN, kind(b"TEST"), "Kick", RATE));
    assert!(s.same_process && !s.active);
    assert_eq!(taps.find(id, TAP_IN), Some(publisher.source()));
    assert_eq!(taps.find(id, TAP_OUT), None);

    publisher.set_name("Kick drum, renamed to something much longer than the sixty-three bytes a name may have");
    let name = taps.sources()[0].name.clone();
    assert!(name.starts_with("Kick drum, renamed") && name.len() <= 63);

    drop(publisher);
    assert!(taps.sources().is_empty());
    assert_eq!(taps.find(id, TAP_IN), None);
}

#[test]
fn a_second_instance_with_the_same_id_gets_a_fresh_one_but_a_second_tap_does_not() {
    let taps = small();
    let id = InstanceId::random();
    let first = taps.claim(&describe(id, "A")).unwrap();
    let out = taps.claim(&Describe { tap: TAP_OUT, ..describe(id, "A out") }).unwrap();
    assert_eq!(out.id(), id);
    let clone = taps.claim(&describe(id, "A copy")).unwrap();
    assert_ne!(clone.id(), id);
    assert!(!clone.id().is_none());
    assert_eq!(taps.find(id, TAP_IN), Some(first.source()));
    assert_eq!(taps.sources().len(), 3);
    // an id of zero means "new instance"
    let fresh = taps.claim(&describe(InstanceId::NONE, "B")).unwrap();
    assert!(!fresh.id().is_none());
}

#[test]
fn a_full_segment_says_so() {
    let taps = Taps::private(Config { slots: 2, ring_frames: 1 << 13 }).unwrap();
    let _a = taps.claim(&describe(InstanceId::random(), "a")).unwrap();
    let b = taps.claim(&describe(InstanceId::random(), "b")).unwrap();
    assert_eq!(taps.claim(&describe(InstanceId::random(), "c")).err(), Some(TapError::Full));
    drop(b);
    assert!(taps.claim(&describe(InstanceId::random(), "c")).is_ok());
    assert_eq!(Taps::private(Config { slots: 0, ring_frames: 1 << 13 }).err(), Some(TapError::BadConfig));
    assert_eq!(Taps::private(Config { slots: 4, ring_frames: 5000 }).err(), Some(TapError::BadConfig));
}

#[test]
fn without_a_timeline_reads_are_the_newest_samples_and_stay_continuous() {
    let taps = small();
    let mut publisher = taps.claim(&describe(InstanceId::random(), "src")).unwrap();
    let mut reader = reader_on(&taps, &publisher);
    let mut dst = [0.0f32; 256];
    assert_eq!(reader.read(&mut dst, NO_TIME), Read::Stale); // nothing written yet
    let mut next = 0.0f32;
    for round in 0..50 {
        let block: Vec<f32> = (0..256).map(|i| (round * 256 + i) as f32).collect();
        publisher.write(&block, NO_TIME);
        assert_eq!(reader.read(&mut dst, NO_TIME), Read::Latest);
        for v in dst {
            assert_eq!(v, next);
            next += 1.0;
        }
    }
    // the reader takes several small blocks per writer block: still every sample once, in order
    let mut next = 50.0 * 256.0;
    let mut small = [0.0f32; 64];
    for round in 50..60 {
        let block: Vec<f32> = (0..256).map(|i| (round * 256 + i) as f32).collect();
        publisher.write(&block, NO_TIME);
        for _ in 0..4 {
            assert_eq!(reader.read(&mut small, NO_TIME), Read::Latest);
            for v in small {
                assert_eq!(v, next);
                next += 1.0;
            }
        }
    }
}

#[test]
fn with_a_timeline_the_reader_gets_exactly_its_own_position() {
    let taps = small();
    let mut publisher = taps.claim(&describe(InstanceId::random(), "src")).unwrap();
    let mut reader = reader_on(&taps, &publisher);
    write_signal(&mut publisher, 100_000, 8192, 512); // the source is 8192 frames into the song
    assert_eq!(reader.available_until(), Some(108_192));
    let mut dst = [0.0f32; 300];
    // a reader that is behind the source by any amount within the ring
    for time in [100_000, 100_001, 103_333, 107_892] {
        assert_eq!(reader.read(&mut dst, time), Read::Aligned, "at {time}");
        assert_signal(&dst, time);
        assert_eq!(reader.shortfall(), 0);
    }
    // a reader that is ahead of the source: newest samples, and it says by how much
    assert_eq!(reader.read(&mut dst, 108_000), Read::Latest);
    assert_eq!(reader.shortfall(), 108);
    assert_signal(&dst, 108_192 - 300);
    // before the source started: not aligned either
    assert_eq!(reader.read(&mut dst, 50_000), Read::Latest);
    // a reader without a timeline
    assert_eq!(reader.read(&mut dst, NO_TIME), Read::Latest);
}

#[test]
fn a_position_that_jitters_by_a_sample_is_still_one_timeline() {
    let taps = small();
    let mut publisher = taps.claim(&describe(InstanceId::random(), "src")).unwrap();
    let mut reader = reader_on(&taps, &publisher);
    let mut time = 10_000i64;
    for round in 0..20 {
        let jitter = [0, 1, -1, 2, 0][round % 5];
        let samples: Vec<f32> = (0..256).map(|i| test_signal(time + i)).collect();
        publisher.write(&samples, time + jitter);
        time += 256;
    }
    let mut dst = [0.0f32; 256];
    // far behind the newest block: only possible if the blocks share one mapping
    assert_eq!(reader.read(&mut dst, 10_000 + 3 * 256), Read::Aligned);
    assert_signal(&dst, 10_000 + 3 * 256);
}

#[test]
fn after_a_loop_the_reader_still_finds_the_end_of_the_previous_pass() {
    let taps = small();
    let mut publisher = taps.claim(&describe(InstanceId::random(), "src")).unwrap();
    let mut reader = reader_on(&taps, &publisher);
    write_signal(&mut publisher, 200_000, 4096, 256); // up to the loop end at 204 096
    write_signal(&mut publisher, 96_000, 1024, 256); // the source has wrapped to the loop start
    let mut dst = [0.0f32; 256];
    // a reader that has not reached the loop end yet
    assert_eq!(reader.read(&mut dst, 203_000), Read::Aligned);
    assert_signal(&dst, 203_000);
    // and one that has wrapped too
    assert_eq!(reader.read(&mut dst, 96_500), Read::Aligned);
    assert_signal(&dst, 96_500);
    // a block that would run past the loop end is not in either pass
    assert_eq!(reader.read(&mut dst, 204_000), Read::Latest);
    // stopping the transport is a jump too: what was played stays readable
    publisher.write(&[0.25; 256], NO_TIME);
    assert_eq!(reader.read(&mut dst, 96_500), Read::Aligned);
    assert_signal(&dst, 96_500);
    assert_eq!(reader.read(&mut dst, NO_TIME), Read::Latest);
    assert_eq!(dst[0], 0.25);
}

#[test]
fn samples_the_ring_has_overwritten_are_not_served_as_aligned() {
    let taps = small(); // 16 384 frames
    let mut publisher = taps.claim(&describe(InstanceId::random(), "src")).unwrap();
    let mut reader = reader_on(&taps, &publisher);
    write_signal(&mut publisher, 0, 40_000, 512);
    let mut dst = [0.0f32; 256];
    assert_eq!(reader.read(&mut dst, 1000), Read::Latest);
    assert_eq!(reader.read(&mut dst, 40_000 - 16_384 + 100), Read::Latest); // too close to the wrap
    assert_eq!(reader.read(&mut dst, 30_000), Read::Aligned);
    assert_signal(&dst, 30_000);
}

#[test]
fn long_blocks_are_split_and_still_exact() {
    let taps = Taps::private(Config { slots: 2, ring_frames: 1 << 16 }).unwrap();
    let mut publisher = taps.claim(&describe(InstanceId::random(), "src")).unwrap();
    let mut reader = reader_on(&taps, &publisher);
    write_signal(&mut publisher, 5000, 30_000, 30_000); // one write far above the writer's chunk
    let mut dst = vec![0.0f32; 20_000]; // one read far above the reader's chunk
    assert_eq!(reader.read(&mut dst, 6000), Read::Aligned);
    assert_signal(&dst, 6000);
    let mut left = vec![0.0f32; 100];
    let right = vec![1.0f32; 100];
    left[0] = 0.5;
    publisher.write_stereo(&left, &right, NO_TIME);
    let mut mid = [0.0f32; 100];
    assert_eq!(reader.read(&mut mid, NO_TIME), Read::Latest);
    assert_eq!((mid[0], mid[1]), (0.75, 0.5));
}

#[test]
fn a_source_that_stops_writing_goes_stale_and_a_released_one_is_gone() {
    let taps = small();
    let mut publisher = taps.claim(&describe(InstanceId::random(), "src")).unwrap();
    let mut reader = reader_on(&taps, &publisher);
    write_signal(&mut publisher, 0, 4096, 256);
    assert!(taps.sources()[0].active);
    let mut dst = [1.0f32; 128];
    assert_eq!(reader.read(&mut dst, NO_TIME), Read::Latest);
    std::thread::sleep(Duration::from_millis(400));
    // no timeline: "the newest samples" are not now any more
    assert_eq!(reader.read(&mut dst, NO_TIME), Read::Stale);
    assert!(dst.iter().all(|v| *v == 0.0));
    // with a timeline the samples are still the right ones for a while (a host renders ahead in bursts)
    assert_eq!(reader.read(&mut dst, 1000), Read::Aligned);
    std::thread::sleep(Duration::from_millis(900));
    assert_eq!(reader.read(&mut dst, 1000), Read::Stale);
    assert!(!taps.sources()[0].active);

    let old = publisher.source();
    drop(publisher);
    assert_eq!(reader.read(&mut dst, 1000), Read::Gone);
    // the slot is reused by someone else: the old reference must not start reading the newcomer
    let mut other = taps.claim(&describe(InstanceId::random(), "other")).unwrap();
    write_signal(&mut other, 0, 4096, 256);
    assert_eq!(reader.source(), Some(old));
    assert_eq!(reader.read(&mut dst, 1000), Read::Gone);
    assert!(dst.iter().all(|v| *v == 0.0));
    reader.set_source(None);
    assert_eq!(reader.read(&mut dst, 1000), Read::Gone);
}

#[test]
fn a_reader_at_another_sample_rate_gets_silence() {
    let taps = small();
    let mut publisher = taps.claim(&describe(InstanceId::random(), "src")).unwrap();
    write_signal(&mut publisher, 0, 1024, 256);
    let mut reader = Reader::new(&taps, 44100.0);
    reader.set_source(Some(publisher.source()));
    let mut dst = [1.0f32; 64];
    assert_eq!(reader.read(&mut dst, 100), Read::RateMismatch);
    assert!(dst.iter().all(|v| *v == 0.0) && !Read::RateMismatch.is_live());
    publisher.set_sample_rate(44100.0);
    assert_eq!(reader.read(&mut dst, 100), Read::Aligned);
}

#[test]
fn a_target_carries_the_choice_of_source_to_the_reader() {
    let taps = small();
    let id = InstanceId::random();
    let target = Target::new();
    let mut reader = Reader::new(&taps, RATE);
    let mut dst = [0.0f32; 64];
    target.set(id, TAP_IN);
    assert!(!target.refresh(&taps)); // the source is not loaded yet
    reader.follow(&target);
    assert_eq!(reader.read(&mut dst, 0), Read::Gone);

    let mut publisher = taps.claim(&describe(id, "late")).unwrap();
    write_signal(&mut publisher, 0, 1024, 256);
    assert!(target.refresh(&taps));
    reader.follow(&target);
    assert_eq!(reader.read(&mut dst, 500), Read::Aligned);
    assert_signal(&dst, 500);

    // the id round-trips through the text a plugin saves
    let text = id.to_string();
    assert_eq!(text.len(), 32);
    assert_eq!(text.parse::<InstanceId>(), Ok(id));
    assert!("xyz".parse::<InstanceId>().is_err());

    target.set(InstanceId::NONE, TAP_IN);
    reader.follow(&target);
    assert_eq!(reader.read(&mut dst, 500), Read::Gone);
}

#[test]
fn two_threads_every_aligned_read_is_exact() {
    let taps = Taps::private(Config { slots: 2, ring_frames: 1 << 14 }).unwrap();
    let mut publisher = taps.claim(&describe(InstanceId::random(), "src")).unwrap();
    let mut reader = reader_on(&taps, &publisher);
    let stop = AtomicBool::new(false);
    // a failed assertion below must still stop the writer, or the test never ends
    struct StopOnDrop<'a>(&'a AtomicBool);
    impl Drop for StopOnDrop<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }
    let (mut aligned, mut other) = (0u32, 0u32);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let mut time = 1_000_000i64;
            let mut seed = 12345u32;
            while !stop.load(Ordering::Relaxed) {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let n = 32 + (seed >> 20) as usize % 700;
                // now and then the song loops
                if seed % 97 == 0 {
                    // (a jump of a sample or two would count as jitter, so stay clear of that)
                    let to = 1_000_000 + (seed >> 8) as i64 % 50_000;
                    if (to - time).abs() > 1000 {
                        time = to;
                    }
                }
                write_signal(&mut publisher, time, n, n);
                time += n as i64;
            }
        });
        let _stop = StopOnDrop(&stop);
        let mut dst = [0.0f32; 384];
        let mut seed = 777u32;
        let started = std::time::Instant::now();
        while started.elapsed() < Duration::from_millis(600) {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let Some(until) = reader.available_until() else { continue };
            let n = 1 + (seed >> 16) as usize % 384;
            let time = until - (seed >> 4) as i64 % 12_000 - n as i64;
            match reader.read(&mut dst[..n], time) {
                Read::Aligned => {
                    assert_signal(&dst[..n], time);
                    aligned += 1;
                }
                Read::Latest => other += 1,
                // right at the start the source has written less than one read
                Read::Stale if aligned == 0 => other += 1,
                result => panic!("unexpected {result:?}"),
            }
        }
    });
    assert!(aligned > 1000, "only {aligned} aligned reads ({other} not aligned)");
}

#[test]
fn envelope_follows_and_band_limits() {
    let mut env = Envelope::new(RATE);
    env.set_times(1.0, 50.0);
    assert!(env.block(&[1.0; 480]) > 0.99); // 10 ms of full level with a 1 ms attack
    let after_release = env.block(&[0.0; 2400]); // 50 ms of silence with a 50 ms release
    assert!((after_release - (-1.0f32).exp()).abs() < 0.02, "{after_release}");
    assert_eq!(env.block(&[f32::NAN, f32::INFINITY]), env.value());
    assert!(env.value().is_finite());
    let mut out = [0.0f32; 4];
    env.reset();
    env.set_times(0.0, 0.0);
    env.process(&[0.5, -0.25, 0.0, 1.0], &mut out);
    assert_eq!(out, [0.5, 0.25, 0.0, 1.0]);

    // a 60 Hz to 200 Hz band keeps a 100 Hz tone and drops a 5 kHz one
    let tone = |hz: f32| -> Vec<f32> { (0..9600).map(|i| (2.0 * std::f32::consts::PI * hz * i as f32 / RATE).sin()).collect() };
    let peak = |x: &[f32]| x[4800..].iter().fold(0.0f32, |m, v| m.max(v.abs()));
    let (mut low, mut high) = (tone(100.0), tone(5000.0));
    Band::new(RATE, Some(60.0), Some(200.0)).process(&mut low);
    Band::new(RATE, Some(60.0), Some(200.0)).process(&mut high);
    assert!(peak(&low) > 0.7, "{}", peak(&low));
    assert!(peak(&high) < 0.01, "{}", peak(&high));
}

#[test]
fn an_offline_read_waits_for_a_source_that_is_behind() {
    let taps = small();
    let mut publisher = taps.claim(&describe(InstanceId::random(), "src")).unwrap();
    let mut reader = reader_on(&taps, &publisher);
    write_signal(&mut publisher, 0, 1024, 256);
    assert_eq!(reader.ahead_by(512, 256), 0);
    assert_eq!(reader.ahead_by(1000, 256), 232);
    assert_eq!(reader.ahead_by(NO_TIME, 256), 0);
    assert_eq!(reader.source_jumps(), 1); // "no timeline" to "playing" when it started

    let mut dst = [0.0f32; 256];
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(30));
            write_signal(&mut publisher, 1024, 2048, 256);
        });
        // asks for samples the source only writes 30 ms from now
        let (read, timed_out) = reader.read_waiting(&mut dst, 2000, Duration::from_secs(5));
        assert_eq!((read, timed_out), (Read::Aligned, false));
        assert_signal(&dst, 2000);
    });
    assert_eq!(reader.source_jumps(), 1);
    // a source that never gets there: gives up after the wait and takes the newest samples
    let started = std::time::Instant::now();
    let (read, timed_out) = reader.read_waiting(&mut dst, 50_000, Duration::from_millis(40));
    assert_eq!((read, timed_out), (Read::Latest, true));
    assert!(started.elapsed() >= Duration::from_millis(40));
    // nothing to wait for without a timeline
    let started = std::time::Instant::now();
    assert_eq!(reader.read_waiting(&mut dst, NO_TIME, Duration::from_secs(5)), (Read::Latest, false));
    assert!(started.elapsed() < Duration::from_secs(1));
}
