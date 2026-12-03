//! Two and three processes on one named segment: the reason the crate exists.
#![cfg(windows)]
use ij_tap::{kind, test_signal, Config, Describe, InstanceId, Read, Reader, Taps, NO_TIME, TAP_IN};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn probe() -> Command {
    Command::new(env!("CARGO_BIN_EXE_ij-tap-probe"))
}
fn unique_name(tag: &str) -> String {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    format!("IronJawTaps.test.{tag}.{}.{nanos}", std::process::id())
}
struct KillOnDrop(Child);
impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn wait_for<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let started = Instant::now();
    loop {
        if let Some(value) = check() {
            return value;
        }
        assert!(started.elapsed() < Duration::from_secs(15), "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn another_process_publishes_and_this_one_reads_its_timeline() {
    let name = unique_name("read");
    let taps = Taps::open_with(&name, Config { slots: 16, ring_frames: 1 << 16 }).unwrap();
    let id = InstanceId::random();
    let child = probe()
        .args(["ramp", "--segment", &name, "--id", &id.to_string(), "--start", "1000000", "--seconds", "30", "--name", "Child ramp"])
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id();
    let mut child = KillOnDrop(child);

    let source = wait_for("the child's source", || taps.find(id, TAP_IN));
    let listed = taps.sources();
    assert_eq!(listed.len(), 1);
    assert_eq!((listed[0].name.as_str(), listed[0].pid, listed[0].same_process, listed[0].kind), ("Child ramp", pid, false, kind(b"PROB")));

    let mut reader = Reader::new(&taps, 48000.0);
    reader.set_source(Some(source));
    wait_for("some audio", || reader.available_until().filter(|until| *until > 1_000_000 + 8192));
    let mut dst = [0.0f32; 256];
    for i in 0..300 {
        let until = reader.available_until().unwrap();
        let time = until - 300 - (i * 37) % 6000;
        assert_eq!(reader.read(&mut dst, time), Read::Aligned, "read {i} at {time}, source at {until}");
        for (k, v) in dst.iter().enumerate() {
            assert_eq!(*v, test_signal(time + k as i64));
        }
        if i % 50 == 0 {
            std::thread::sleep(Duration::from_millis(3));
        }
    }
    // a reader half a second ahead of the source gets the newest samples and is told how far ahead it is
    let until = reader.available_until().unwrap();
    assert_eq!(reader.read(&mut dst, until + 24_000), Read::Latest);
    assert!(reader.shortfall() > 20_000, "{}", reader.shortfall());
    assert_eq!(reader.read(&mut dst, NO_TIME), Read::Latest);

    // a third process sees the same registry
    let out = probe().args(["list", "--segment", &name]).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("Child ramp") && text.contains(&id.to_string()) && text.contains("1 of 16 slots"), "{text}");

    // the child dies without releasing its slot (a crashed host)
    child.0.kill().unwrap();
    child.0.wait().unwrap();
    assert_eq!(taps.find(id, TAP_IN), Some(source), "nothing has swept yet");
    assert_eq!(taps.sweep(), 1);
    assert!(taps.sources().is_empty());
    assert_eq!(reader.read(&mut dst, NO_TIME), Read::Gone);
    assert!(dst.iter().all(|v| *v == 0.0));
    // and the slot is usable again
    let again = taps.claim(&Describe { id, tap: TAP_IN, kind: kind(b"TEST"), name: "again", sample_rate: 48000.0 }).unwrap();
    assert_eq!(again.id(), id);
}

#[test]
fn this_process_publishes_and_another_one_hears_it() {
    let name = unique_name("write");
    let taps = Taps::open_with(&name, Config { slots: 16, ring_frames: 1 << 14 }).unwrap();
    let mut publisher = taps
        .claim(&Describe { id: InstanceId::random(), tap: TAP_IN, kind: kind(b"TEST"), name: "Parent tone", sample_rate: 48000.0 })
        .unwrap();
    let watcher = probe()
        .args(["watch", "parent", "--segment", &name, "--seconds", "1.2"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    // half scale, written at roughly real time while the watcher runs
    let block = [0.5f32; 480];
    let started = Instant::now();
    while started.elapsed() < Duration::from_millis(2500) {
        publisher.write(&block, NO_TIME);
        std::thread::sleep(Duration::from_millis(10));
    }
    let out = watcher.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{text}");
    assert!(text.contains("watching Parent tone"), "{text}");
    assert!(text.contains("Latest") && text.contains("-6.0 dB"), "{text}");
}

#[test]
fn whoever_opens_second_takes_the_sizes_that_are_there() {
    let name = unique_name("sizes");
    let small = Config { slots: 4, ring_frames: 1 << 13 };
    let first = Taps::open_with(&name, small).unwrap();
    let _held = first.claim(&Describe { id: InstanceId::random(), tap: TAP_IN, kind: kind(b"TEST"), name: "held", sample_rate: 48000.0 }).unwrap();
    let second = Taps::open(&name).unwrap(); // asks for the defaults
    assert_eq!(second.config(), small);
    assert_eq!(second.sources().len(), 1);
    // the default segment: a thousand slots cost address space, not memory, and open fast
    let big = Taps::open(&unique_name("default")).unwrap();
    assert_eq!(big.config(), Config::default());
    assert_eq!(big.config().slots, 1024);
    let last = (0..1024)
        .map(|i| big.claim(&Describe { id: InstanceId::random(), tap: TAP_IN, kind: kind(b"TEST"), name: "x", sample_rate: 48000.0 }).map(|p| (i, p)))
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(last.len(), 1024);
    assert_eq!(big.sources().len(), 1024);
}
