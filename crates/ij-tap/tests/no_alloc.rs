//! The audio-thread calls must not allocate or free (hosts and nih-plug's
//! `assert_process_allocs` treat that as a bug).
use ij_tap::envelope::{Band, Envelope};
use ij_tap::{kind, Config, Describe, InstanceId, Read, Reader, Taps, Target, NO_TIME, TAP_IN};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};

thread_local! {
    static ARMED: Cell<bool> = const { Cell::new(false) };
}
static CALLS: AtomicUsize = AtomicUsize::new(0);

struct Counting;
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if ARMED.with(|a| a.get()) {
            CALLS.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if ARMED.with(|a| a.get()) {
            CALLS.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.dealloc(ptr, layout) }
    }
}
#[global_allocator]
static ALLOCATOR: Counting = Counting;

#[test]
fn write_read_follow_and_envelope_do_not_touch_the_allocator() {
    let taps = Taps::private(Config { slots: 4, ring_frames: 1 << 14 }).unwrap();
    let id = InstanceId::random();
    let mut publisher = taps.claim(&Describe { id, tap: TAP_IN, kind: kind(b"TEST"), name: "src", sample_rate: 48000.0 }).unwrap();
    let target = Target::new();
    target.set(id, TAP_IN);
    assert!(target.refresh(&taps));
    let mut reader = Reader::new(&taps, 48000.0);
    let mut envelope = Envelope::new(48000.0);
    let mut band = Band::new(48000.0, Some(40.0), Some(180.0));
    let block = [0.25f32; 512];
    let mut key = [0.0f32; 512];
    let mut results = [Read::Gone; 4];

    ARMED.with(|a| a.set(true));
    let mut time = 48_000i64;
    for round in 0..200 {
        publisher.write(&block, if round % 50 == 20 { NO_TIME } else { time });
        publisher.write_stereo(&block, &block, time + 512);
        reader.follow(&target);
        results[0] = reader.read(&mut key, time);
        results[1] = reader.read(&mut key, time + 100_000);
        results[2] = reader.read(&mut key, NO_TIME);
        band.process(&mut key);
        envelope.block(&key);
        let _ = (reader.shortfall(), reader.available_until(), target.current());
        time += 1024;
    }
    ARMED.with(|a| a.set(false));

    assert_eq!(CALLS.load(Ordering::Relaxed), 0);
    assert_eq!(results[..3], [Read::Aligned, Read::Latest, Read::Latest]);
    assert!(envelope.value() > 0.0);
}
