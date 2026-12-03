//! Client and hub talking over real named pipes, with unique pipe names and temporary discovery
//! folders (never %APPDATA%).
use ij_link::client::{Description, Info, Link, Runtime, RuntimeConfig, SetOutcome, Source};
use ij_link::hub::{Event, Hub, HubError, HubOptions};
use ij_link::proto::{self, ParamInfo, ParamKind, ParamValue, Route, RouteInput, SetValue};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn tmp_dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("ij-link-it-{name}-{}-{}", std::process::id(), &ij_link::new_uuid()[..6]));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn runtime(dir: &PathBuf) -> Arc<Runtime> {
    Runtime::new(RuntimeConfig { dir: Some(dir.clone()), enabled: true, scan_interval: Duration::from_millis(100), tick: Duration::from_millis(50) })
}

fn hub(dir: &PathBuf, tag: &str) -> Arc<Hub> {
    Hub::start(HubOptions { dir: Some(dir.clone()), app: "test hub".into(), isolated: Some(tag.into()), ..Default::default() }).unwrap()
}

fn wait_until(what: &str, secs: f64, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs_f64(secs);
    while Instant::now() < end {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for {what}");
}

/// A plugin with a 0..10 "gain" and a three-way "mode".
struct Fake {
    vals: Mutex<[f32; 2]>,
    inputs: Vec<RouteInput>,
    routes: Mutex<Vec<Route>>,
    identified: AtomicU32,
    resets: AtomicU32,
}

impl Fake {
    fn new(routes: bool) -> Arc<Fake> {
        Arc::new(Fake {
            vals: Mutex::new([0.5, 0.0]),
            inputs: if routes { vec![RouteInput { key: "sidechain".into(), name: "Sidechain".into(), max_sources: Some(2) }] } else { vec![] },
            routes: Mutex::new(Vec::new()),
            identified: AtomicU32::new(0),
            resets: AtomicU32::new(0),
        })
    }
    fn pv(&self, i: usize, n: f32) -> ParamValue {
        let v = if i == 0 { n * 10.0 } else { (n * 2.0).round() };
        ParamValue { n, v, s: self.display(i, n) }
    }
}

impl Source for Fake {
    fn schema(&self) -> Vec<ParamInfo> {
        vec![
            ParamInfo { id: "gain".into(), name: "Gain".into(), unit: " dB".into(), kind: ParamKind::Float, default: 0.5, default_v: 5.0, min: 0.0, max: 10.0, steps: None, choices: None, automatable: true, hidden: false },
            ParamInfo {
                id: "mode".into(),
                name: "Mode".into(),
                unit: String::new(),
                kind: ParamKind::Enum,
                default: 0.0,
                default_v: 0.0,
                min: 0.0,
                max: 2.0,
                steps: Some(2),
                choices: Some(vec!["Soft".into(), "Hard".into(), "Off".into()]),
                automatable: true,
                hidden: false,
            },
        ]
    }
    fn sample(&self, out: &mut Vec<(f32, f32)>) {
        let v = *self.vals.lock().unwrap();
        out.push((v[0], v[0] * 10.0));
        out.push((v[1], (v[1] * 2.0).round()));
    }
    fn display(&self, i: usize, n: f32) -> String {
        if i == 0 {
            format!("{:.1} dB", n * 10.0)
        } else {
            ["Soft", "Hard", "Off"][(n * 2.0).round() as usize].to_string()
        }
    }
    fn meters(&self, out: &mut Vec<(String, f32)>) {
        out.push(("out_peak_db".into(), -6.0));
        out.push(("gr_db".into(), 1.5));
    }
    fn reset_meters(&self) {
        self.resets.fetch_add(1, Ordering::Relaxed);
    }
    fn set(&self, values: &[(usize, SetValue)], _label: &str) -> SetOutcome {
        let mut out = SetOutcome::default();
        let mut v = self.vals.lock().unwrap();
        for (i, val) in values {
            let n = match (i, val) {
                (0, SetValue::Plain(x)) => (*x / 10.0) as f32,
                (1, SetValue::Plain(x)) => (*x / 2.0) as f32,
                (_, SetValue::Norm { n }) => *n as f32,
                (1, SetValue::Text(t)) => match ["Soft", "Hard", "Off"].iter().position(|c| c == t) {
                    Some(k) => k as f32 / 2.0,
                    None => {
                        out.results.push((*i, Err("bad_text")));
                        continue;
                    }
                },
                _ => {
                    out.results.push((*i, Err("bad_text")));
                    continue;
                }
            };
            let mut n = n.clamp(0.0, 1.0);
            if *i == 1 {
                n = (n * 2.0).round() / 2.0;
            }
            let prev = self.pv(*i, v[*i]);
            v[*i] = n;
            out.results.push((*i, Ok((prev, self.pv(*i, n)))));
        }
        out
    }
    fn identify(&self) {
        self.identified.fetch_add(1, Ordering::Relaxed);
    }
    fn description(&self) -> Description {
        Description { api: "test".into(), sample_rate: 48000.0, latency: 48, host_track: None }
    }
    fn route_inputs(&self) -> Vec<RouteInput> {
        self.inputs.clone()
    }
    fn routes(&self) -> Vec<Route> {
        self.routes.lock().unwrap().clone()
    }
    fn set_routes(&self, r: Vec<Route>) -> Result<(), String> {
        *self.routes.lock().unwrap() = r;
        Ok(())
    }
}

fn link(source: Arc<Fake>, slug: &str) -> Link {
    Link::new(Info { slug: slug.into(), name: format!("Test {slug}"), version: "1.0".into() }, source)
}

fn events_until(hub: &Hub, what: &str, secs: f64, mut f: impl FnMut(&Event) -> bool) -> Event {
    let end = Instant::now() + Duration::from_secs_f64(secs);
    while Instant::now() < end {
        for e in hub.drain_events() {
            if f(&e) {
                return e;
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("timed out waiting for {what}");
}

#[test]
fn client_and_hub_talk_over_a_pipe() {
    let dir = tmp_dir("talk");
    let h = hub(&dir, "talk");
    let rt = runtime(&dir);
    let src = Fake::new(false);
    let l = link(src.clone(), "fake");
    l.start_in(&rt);
    let id = l.id();
    wait_until("instance listed", 5.0, || h.instance(&id).is_some_and(|i| i.values.len() == 2));
    let info = h.instance(&id).unwrap();
    assert_eq!(info.slug, "fake");
    assert_eq!(info.params.len(), 2);
    assert_eq!(info.params[1].choices.as_ref().unwrap()[2], "Off");
    assert_eq!((info.sample_rate, info.latency, info.api.as_str()), (48000.0, 48, "test"));
    assert_eq!(info.pid, std::process::id());
    assert!(!info.takes_routes());
    assert!(l.linked());

    // a batch set, answered with previous and applied values (clamped and snapped)
    h.drain_events();
    let t0 = Instant::now();
    let req = h.set(&id, &[("gain".into(), SetValue::Plain(12.0)), ("mode".into(), SetValue::Text("Hard".into()))], "test").unwrap();
    let Event::SetResult(r) = events_until(&h, "set result", 3.0, |e| matches!(e, Event::SetResult(r) if r.req == req)) else { unreachable!() };
    assert!(t0.elapsed() < Duration::from_millis(500), "set took {:?}", t0.elapsed());
    assert_eq!(r.applied["gain"].prev.v, 5.0);
    assert_eq!(r.applied["gain"].now.v, 10.0, "clamped");
    assert_eq!(r.applied["mode"].now.s, "Hard");
    wait_until("state reflects set", 2.0, || h.instance(&id).unwrap().values["gain"].v == 10.0);
    assert!(matches!(h.set(&id, &[("nope".into(), SetValue::Plain(1.0))], ""), Err(HubError::UnknownParams(_))));
    let req = h.set(&id, &[("mode".into(), SetValue::Text("Loud".into()))], "").unwrap();
    let Event::SetResult(r) = events_until(&h, "refusal", 3.0, |e| matches!(e, Event::SetResult(r) if r.req == req)) else { unreachable!() };
    assert_eq!(r.refused["mode"], "bad_text");

    // the person moves a control in the plugin: the hub hears within about 50 ms
    h.drain_events();
    let t0 = Instant::now();
    src.vals.lock().unwrap()[0] = 0.25;
    events_until(&h, "change notification", 2.0, |e| matches!(e, Event::StateChanged { params, .. } if params.contains(&"gain".to_string())));
    assert!(t0.elapsed() < Duration::from_millis(250), "notification took {:?}", t0.elapsed());

    // identify, meters, snapshot, restore, hub data
    h.identify(&id).unwrap();
    wait_until("identify", 2.0, || src.identified.load(Ordering::Relaxed) == 1);
    wait_until("meters", 2.0, || h.instance(&id).unwrap().meters.get("gr_db") == Some(&1.5));
    h.reset_meters(&id).unwrap();
    wait_until("reset meters", 2.0, || src.resets.load(Ordering::Relaxed) == 1);
    let req = h.snapshot(&id).unwrap();
    let Event::Snapshot(s) = events_until(&h, "snapshot", 3.0, |e| matches!(e, Event::Snapshot(s) if s.req == req)) else { unreachable!() };
    assert_eq!(s.values["gain"], 2.5);
    src.vals.lock().unwrap()[0] = 0.9;
    h.restore(&id, &s.values, None, "back").unwrap();
    wait_until("restore", 2.0, || src.vals.lock().unwrap()[0] == 0.25);
    h.set_hub_data(&id, r#"{"name":"Lead vox"}"#).unwrap();
    wait_until("hub data stored in the plugin", 2.0, || l.hub_data().as_deref() == Some(r#"{"name":"Lead vox"}"#));
    wait_until("hub data reported", 2.0, || h.hub_data(&id).unwrap().is_some());
    assert!(matches!(h.set_hub_data(&id, &"x".repeat(proto::MAX_HUB_DATA + 1)), Err(HubError::TooLarge(_))));
    h.clear_hub_data(&id).unwrap();
    wait_until("hub data cleared", 2.0, || l.hub_data().is_none());

    // closing the plugin removes it, and its thread ends promptly
    let t0 = Instant::now();
    drop(l);
    let took = t0.elapsed();
    assert!(took < Duration::from_millis(200), "join took {took:?}");
    assert!(!rt.running());
    wait_until("instance removed", 2.0, || h.instance(&id).is_none());
    h.stop();
    assert!(!dir.join(format!("hub-{}-talk.json", std::process::id())).exists(), "hub file removed");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reconnects_after_the_hub_restarts() {
    let dir = tmp_dir("restart");
    let rt = runtime(&dir);
    let l = link(Fake::new(false), "fake");
    l.start_in(&rt);
    // no hub yet: idle
    std::thread::sleep(Duration::from_millis(300));
    assert!(!l.linked());
    let h = hub(&dir, "r1");
    wait_until("first hub", 5.0, || h.instance(&l.id()).is_some());
    h.stop();
    drop(h);
    wait_until("unlinked", 3.0, || !l.linked());
    let h2 = hub(&dir, "r2");
    wait_until("second hub", 5.0, || h2.instance(&l.id()).is_some());
    assert!(l.linked());
    drop(l);
    wait_until("gone from second hub", 2.0, || h2.instances().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

fn monitor(dir: &PathBuf, tag: &str) -> std::process::Child {
    std::process::Command::new(env!("CARGO_BIN_EXE_ij-link-monitor"))
        .args(["--dir", dir.to_str().unwrap(), "--tag", tag])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap()
}

#[test]
fn two_hubs_in_other_processes_leave_the_client_unconnected_and_its_own_process_hub_wins() {
    let dir = tmp_dir("two");
    let mut a = monitor(&dir, "a");
    let mut b = monitor(&dir, "b");
    wait_until("two hub files", 10.0, || ij_link::discovery::scan(&dir).len() == 2);
    let rt = runtime(&dir);
    let l = link(Fake::new(false), "fake");
    l.start_in(&rt);
    std::thread::sleep(Duration::from_millis(600));
    assert!(!l.linked(), "two unrelated hubs: the client must not guess");
    // a hub in the client's own process is preferred over both
    let h = hub(&dir, "own");
    wait_until("own hub", 5.0, || h.instance(&l.id()).is_some());
    // with one other hub only, the client would take it: stop ours and one monitor
    drop(l);
    h.stop();
    let _ = a.kill();
    let _ = a.wait();
    wait_until("one hub left", 5.0, || ij_link::discovery::scan(&dir).len() == 1);
    let l = link(Fake::new(false), "fake");
    l.start_in(&rt);
    wait_until("linked to the only hub", 5.0, || l.linked());
    drop(l);
    let _ = b.kill();
    let _ = b.wait();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn one_process_hub_per_process() {
    let dir = tmp_dir("single");
    let opts = HubOptions { dir: Some(dir.clone()), ..Default::default() };
    let a = Hub::start(opts.clone()).unwrap();
    let b = Hub::start(opts.clone()).unwrap();
    assert!(Arc::ptr_eq(&a, &b), "a second start returns the running hub");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "one hub file, one pipe");
    drop(a);
    drop(b);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "file removed with the last owner");
    let c = Hub::start(opts).unwrap();
    assert!(c.is_running());
    drop(c);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn prompt_shutdown_while_idle_and_while_connected() {
    let dir = tmp_dir("shutdown");
    let rt = runtime(&dir);
    let l = link(Fake::new(false), "fake");
    l.start_in(&rt);
    std::thread::sleep(Duration::from_millis(150));
    let t0 = Instant::now();
    drop(l);
    assert!(t0.elapsed() < Duration::from_millis(200), "idle join took {:?}", t0.elapsed());
    assert!(!rt.running());

    let h = hub(&dir, "sd");
    let l = link(Fake::new(false), "fake");
    l.start_in(&rt);
    wait_until("connected", 5.0, || h.instance(&l.id()).is_some());
    for _ in 0..3 {
        let t0 = Instant::now();
        let l2 = link(Fake::new(false), "fake");
        l2.start_in(&rt);
        drop(l2);
        assert!(t0.elapsed() < Duration::from_millis(200));
    }
    let t0 = Instant::now();
    drop(l);
    assert!(t0.elapsed() < Duration::from_millis(200), "connected join took {:?}", t0.elapsed());
    assert!(!rt.running());
    let t0 = Instant::now();
    h.stop();
    assert!(t0.elapsed() < Duration::from_millis(1000), "hub stop took {:?}", t0.elapsed());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn duplicate_ids_are_resolved_in_process_and_by_the_hub() {
    let dir = tmp_dir("dup");
    let h = hub(&dir, "dup");
    // two instances in one binary: the second takes the first one's saved id and is re-rolled
    let rt = runtime(&dir);
    let a = link(Fake::new(false), "fake");
    a.start_in(&rt);
    let b = link(Fake::new(false), "fake");
    b.start_in(&rt);
    let saved = a.id();
    assert!(b.id_in_use(&saved));
    b.set_id(&saved);
    assert_ne!(b.id(), saved, "re-rolled in process");
    wait_until("a and b listed", 5.0, || h.instance(&a.id()).is_some() && h.instance(&b.id()).is_some());
    // two binaries (separate runtimes, separate connections) with one id: the hub reports a clash
    let rt2 = runtime(&dir);
    let c = link(Fake::new(false), "other");
    c.set_id(&saved);
    let gen = c.id_generation();
    c.start_in(&rt2);
    wait_until("clash resolved", 5.0, || c.id_generation() > gen && h.instance(&c.id()).is_some());
    assert_ne!(c.id(), saved);
    wait_until("three distinct instances", 3.0, || h.instances().len() == 3);
    assert_eq!(h.instance(&saved).unwrap().slug, "fake");

    // an id change from the plugin (ij-tap handed it a fresh one) renames in place
    let before = h.instance(&b.id()).unwrap().number;
    let old = b.id();
    let fresh = proto::format_instance_id(0x1234_5678_9abc_def0_0fed_cba9_8765_4321);
    h.drain_events();
    assert!(b.set_id(&fresh));
    assert!(!b.set_id("not-an-id"));
    events_until(&h, "id changed", 3.0, |e| matches!(e, Event::IdChanged { old: o, new } if *o == old && *new == fresh));
    assert_eq!(h.instance(&fresh).unwrap().number, before, "same instance, not a new plugin");
    assert!(h.instance(&old).is_none());
    drop((a, b, c));
    let _ = std::fs::remove_dir_all(&dir);
}

fn route(input: &str, source: &str, amount: f64) -> Route {
    serde_json::from_value(serde_json::json!({ "input": input, "source": source, "tap": "post", "band": {"lo_hz": 80, "hi_hz": 400}, "amount": amount, "future": 1 })).unwrap()
}

#[test]
fn routes_go_to_plugins_that_take_them_and_are_checked() {
    let dir = tmp_dir("routes");
    let h = hub(&dir, "routes");
    let rt = runtime(&dir);
    let dst_src = Fake::new(true);
    let dst = link(dst_src.clone(), "dest");
    let plain = link(Fake::new(false), "plain");
    dst.start_in(&rt);
    plain.start_in(&rt);
    wait_until("both", 5.0, || h.instance(&dst.id()).is_some() && h.instance(&plain.id()).is_some());
    assert!(h.instance(&dst.id()).unwrap().takes_routes());
    assert_eq!(h.routes(&dst.id()).unwrap(), vec![]);

    // a plugin without the capability: refused with a clear error
    let e = h.set_routes(&plain.id(), vec![route("sidechain", &dst.id(), 1.0)]).unwrap_err();
    assert_eq!(e, HubError::NoRoutes);
    assert_eq!(e.to_string(), "this plugin takes no routes");

    // malformed routes are refused before anything is sent
    for bad in [route("sidechain", "xyz", 1.0), route("sidechain", &plain.id(), 1.5), route("detector", &plain.id(), 0.5)] {
        assert!(matches!(h.set_routes(&dst.id(), vec![bad]), Err(HubError::Invalid(_))));
    }
    let three = vec![route("sidechain", &plain.id(), 1.0), route("sidechain", &dst.id(), 0.5), route("sidechain", &proto::format_instance_id(7), 0.5)];
    assert!(matches!(h.set_routes(&dst.id(), three), Err(HubError::Invalid(m)) if m.contains("at most 2")));

    // a good list: stored by the plugin, reported back, extra fields kept
    h.drain_events();
    let good = vec![route("sidechain", &plain.id(), 0.75), route("sidechain", &proto::format_instance_id(9), 1.0)];
    let req = h.set_routes(&dst.id(), good.clone()).unwrap();
    events_until(&h, "ack", 3.0, |e| matches!(e, Event::Ack { req: r, ok: true, .. } if *r == req));
    wait_until("routes reported", 2.0, || h.routes(&dst.id()).unwrap() == good);
    assert_eq!(dst_src.routes.lock().unwrap().len(), 2);
    assert_eq!(dst_src.routes.lock().unwrap()[0].extra.get("future"), Some(&serde_json::json!(1)));
    // the plugin changes its routes itself and publishes them
    dst_src.routes.lock().unwrap().pop();
    dst.routes_changed();
    wait_until("plugin's own change", 2.0, || h.routes(&dst.id()).unwrap().len() == 1);
    // a tap code is four characters, space padded: carried byte for byte, never trimmed
    let mut padded = route("sidechain", &plain.id(), 1.0);
    padded.tap = "in  ".into();
    let req = h.set_routes(&dst.id(), vec![padded.clone()]).unwrap();
    events_until(&h, "ack padded", 3.0, |e| matches!(e, Event::Ack { req: r, ok: true, .. } if *r == req));
    wait_until("padded route listed", 2.0, || h.routes(&dst.id()).unwrap() == vec![padded.clone()]);
    assert_eq!(dst_src.routes.lock().unwrap()[0].tap.as_bytes(), b"in  ");
    assert_eq!(h.routes(&dst.id()).unwrap()[0].tap.as_bytes(), b"in  ");
    h.clear_routes(&dst.id()).unwrap();
    wait_until("cleared", 2.0, || h.routes(&dst.id()).unwrap().is_empty());
    drop((dst, plain));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_misbehaving_peer_is_dropped_and_others_keep_working() {
    use ij_link::transport::{platform, ReadStatus};
    let dir = tmp_dir("bad");
    let h = hub(&dir, "bad");
    let rt = runtime(&dir);
    let good = link(Fake::new(false), "good");
    good.start_in(&rt);
    wait_until("good", 5.0, || h.instance(&good.id()).is_some());
    // a peer that sends an over-long line is disconnected
    let mut c = platform().connect(h.address()).unwrap();
    c.write_all(b"{\"t\":\"hello\",\"v\":1,\"pid\":1}\n", Duration::from_secs(1)).unwrap();
    let junk = vec![b'x'; proto::MAX_LINE + 10];
    let _ = c.write_all(&junk, Duration::from_secs(2));
    let mut buf = Vec::new();
    let end = Instant::now() + Duration::from_secs(3);
    let mut closed = false;
    while Instant::now() < end {
        match c.read_some(&mut buf, Duration::from_millis(100), None) {
            Err(_) => {
                closed = true;
                break;
            }
            Ok(ReadStatus::Data(_)) | Ok(_) => {}
        }
    }
    assert!(closed, "the hub kept a peer that sent an over-long line");
    // a peer that skips hello, and one that sends garbage and invalid ids, get nothing registered
    let mut c2 = platform().connect(h.address()).unwrap();
    let bad_inst = format!("{{\"t\":\"instance\",\"id\":\"../x\",\"serial\":1,\"slug\":\"x\",\"name\":\"x\",\"version\":\"1\",\"params\":[]}}\n");
    let _ = c2.write_all(b"{\"t\":\"hello\",\"v\":1,\"pid\":1}\nnot json\n[1]\n", Duration::from_secs(1));
    let _ = c2.write_all(bad_inst.as_bytes(), Duration::from_secs(1));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(h.instances().len(), 1);
    // the good plugin still works
    let req = h.set(&good.id(), &[("gain".into(), SetValue::Norm { n: 0.1 })], "").unwrap();
    events_until(&h, "set after bad peers", 3.0, |e| matches!(e, Event::SetResult(r) if r.req == req));
    drop(good);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_plugin_and_a_local_strip_form_a_chain() {
    let dir = tmp_dir("chain");
    let h = hub(&dir, "chain");
    let rt = runtime(&dir);
    let l = link(Fake::new(false), "fake");
    l.start_in(&rt);
    wait_until("linked", 5.0, || l.linked());
    let strip_id = proto::format_instance_id(0xc0ffee);
    let strip = h.local_node(&strip_id).unwrap();
    let mut plug_fp = l.fingerprinter();
    let mut strip_fp = strip.fingerprinter();
    // plugin output feeds the strip; blocks of different sizes on each side
    let mut s = 1u32;
    let mut noise = || {
        s ^= s << 13;
        s ^= s >> 17;
        s ^= s << 5;
        (s >> 8) as f32 / (1u32 << 24) as f32 - 0.5
    };
    let total = 48_000 * 4;
    let x: Vec<f32> = (0..total).map(|_| noise()).collect();
    let y: Vec<f32> = x.iter().map(|v| v * 0.5).collect();
    let z: Vec<f32> = y.iter().map(|v| v * 0.5).collect();
    for k in (0..total).step_by(480) {
        plug_fp.input(&[&x[k..k + 480], &x[k..k + 480]]);
        plug_fp.output(&[&y[k..k + 480], &y[k..k + 480]]);
    }
    for k in (0..total).step_by(512) {
        let e = (k + 512).min(total);
        strip_fp.input(&[&y[k..e], &y[k..e]]);
        strip_fp.output(&[&z[k..e], &z[k..e]]);
    }
    wait_until("chain", 5.0, || {
        let v = h.chains();
        v.chains.iter().any(|c| c.nodes == vec![l.id(), strip_id.clone()])
    });
    let v = h.chains();
    assert_eq!(v.locals.len(), 1);
    assert_eq!(v.locals[0].position, 1);
    drop(strip);
    wait_until("strip gone", 2.0, || h.chains().locals.is_empty());
    drop(l);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_flooding_peer_cannot_stall_the_embedder() {
    use ij_link::transport::platform;
    let dir = tmp_dir("flood");
    let h = hub(&dir, "flood");
    let mut c = platform().connect(h.address()).unwrap();
    let id = ij_link::new_uuid();
    let hello = "{\"t\":\"hello\",\"v\":1,\"pid\":1}\n".to_string();
    let inst = format!("{{\"t\":\"instance\",\"id\":\"{id}\",\"serial\":1,\"slug\":\"flood\",\"name\":\"x\",\"version\":\"1\",\"params\":[]}}\n");
    c.write_all(format!("{hello}{inst}").as_bytes(), Duration::from_secs(1)).unwrap();
    wait_until("flood instance", 3.0, || h.instance(&id).is_some());
    // 512 chunks with one hash per line, as fast as the pipe takes them
    let entries: Vec<String> = (0..512).map(|i| format!("[{i},\"000000000000002a\",300,3]")).collect();
    let line = format!("{{\"t\":\"fp\",\"items\":[{{\"id\":\"{id}\",\"b\":[{}]}}]}}\n", entries.join(","));
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let s2 = stop.clone();
    let flooder = std::thread::spawn(move || {
        let mut sent = 0usize;
        while !s2.load(Ordering::Relaxed) {
            if c.write_all(line.as_bytes(), Duration::from_secs(1)).is_err() {
                break;
            }
            sent += 512;
        }
        sent
    });
    // meanwhile the embedder's calls stay fast
    let mut worst = Duration::ZERO;
    let end = Instant::now() + Duration::from_secs(3);
    while Instant::now() < end {
        let calls: [&dyn Fn(); 3] = [&|| drop(h.instances()), &|| drop(h.chains()), &|| drop(h.drain_events())];
        for f in calls {
            let t = Instant::now();
            f();
            worst = worst.max(t.elapsed());
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    stop.store(true, Ordering::Relaxed);
    let sent = flooder.join().unwrap();
    let size = h.matcher_size();
    eprintln!("flood: {sent} chunks sent, matcher holds {size} entries, slowest embedder call {worst:?}");
    assert!(sent > 100_000, "the flood was too small to mean anything: {sent}");
    assert!(size < 60_000, "matcher size {size}");
    assert!(worst < Duration::from_millis(20), "an embedder call took {worst:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_connection_that_never_says_hello_is_closed() {
    use ij_link::transport::platform;
    let dir = tmp_dir("hello");
    let h = hub(&dir, "hello");
    let mut c = platform().connect(h.address()).unwrap();
    let t0 = Instant::now();
    let mut buf = Vec::new();
    let closed = loop {
        match c.read_some(&mut buf, Duration::from_millis(200), None) {
            Err(_) => break true,
            Ok(_) if t0.elapsed() > Duration::from_secs(5) => break false,
            Ok(_) => {}
        }
    };
    assert!(closed && t0.elapsed() < Duration::from_secs(4), "closed {closed} after {:?}", t0.elapsed());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_hub_file_whose_pipe_belongs_to_another_process_is_refused() {
    let dir = tmp_dir("owner");
    let real = hub(&dir, "owner");
    // a second folder whose only hub file names the real pipe but claims another (live) process
    let fake_dir = tmp_dir("owner-fake");
    let other = ij_link::discovery::ancestors(std::process::id())[0];
    let f = ij_link::discovery::HubFile { v: 1, pid: other, pipe: real.address().to_string(), app: "fake".into(), version: "1".into(), started: 1.0 };
    ij_link::discovery::write_hub_file(&fake_dir, &ij_link::discovery::file_name(other, None), &f).unwrap();
    let rt = runtime(&fake_dir);
    let l = link(Fake::new(false), "fake");
    l.start_in(&rt);
    std::thread::sleep(Duration::from_millis(800));
    assert!(!l.linked(), "connected to a pipe that is not owned by the process named in the file");
    assert!(real.instances().is_empty());
    drop(l);
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&fake_dir);
}

#[test]
fn unloading_never_waits_for_a_stalled_folder() {
    let dir = tmp_dir("stall");
    let rt = runtime(&dir);
    rt.test_stall_scans(1500);
    let l = link(Fake::new(false), "fake");
    l.start_in(&rt);
    std::thread::sleep(Duration::from_millis(100)); // the thread is now inside a 1.5 s "folder scan"
    let t0 = Instant::now();
    drop(l);
    let took = t0.elapsed();
    assert!(took < Duration::from_millis(300), "drop waited {took:?}");
    assert!(!rt.running());
    assert_eq!(rt.live_threads(), 1, "the stuck thread finishes on its own");
    // a new instance meanwhile gets a new thread
    let l2 = link(Fake::new(false), "fake");
    l2.start_in(&rt);
    assert!(rt.running());
    // the stuck one ends by itself (releasing its pin on the module) once the scan returns
    wait_until("detached thread ended", 5.0, || rt.live_threads() <= 1);
    rt.test_stall_scans(0);
    drop(l2);
    wait_until("all threads ended", 5.0, || rt.live_threads() == 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn every_request_is_answered_even_over_the_rate_and_presets_are_not_throttled() {
    let dir = tmp_dir("busy");
    let h = hub(&dir, "busy");
    let rt = runtime(&dir);
    // a preset across 40 instances: one batch set each, all applied
    let links: Vec<Link> = (0..40).map(|_| link(Fake::new(false), "fake")).collect();
    for l in &links {
        l.start_in(&rt);
    }
    wait_until("40 instances", 5.0, || h.instances().len() == 40);
    h.drain_events();
    let mut reqs = std::collections::BTreeSet::new();
    for l in &links {
        reqs.insert(h.set(&l.id(), &[("gain".into(), SetValue::Norm { n: 0.3 }), ("mode".into(), SetValue::Norm { n: 1.0 })], "preset").unwrap());
    }
    let end = Instant::now() + Duration::from_secs(5);
    while !reqs.is_empty() && Instant::now() < end {
        for e in h.drain_events() {
            match e {
                Event::SetResult(r) => {
                    reqs.remove(&r.req);
                }
                Event::Ack { what, .. } if what == "busy" => panic!("a preset was throttled"),
                _ => {}
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(reqs.is_empty(), "{} sets unanswered", reqs.len());
    // far over the rate on one instance: each request gets a result or an explicit "busy"
    let id = links[0].id();
    let mut pending = std::collections::BTreeSet::new();
    let mut refused_busy = 0;
    for k in 0..3500 {
        match h.set(&id, &[("gain".into(), SetValue::Norm { n: (k % 100) as f64 / 100.0 })], "") {
            Ok(r) => {
                pending.insert(r);
            }
            Err(HubError::Busy) => refused_busy += 1,
            Err(e) => panic!("{e}"),
        }
    }
    let (mut results, mut busy) = (0, 0);
    let end = Instant::now() + Duration::from_secs(10);
    while !pending.is_empty() && Instant::now() < end {
        for e in h.drain_events() {
            match e {
                Event::SetResult(r) if pending.remove(&r.req) => results += 1,
                Event::Ack { req, what, .. } if what == "busy" && pending.remove(&req) => busy += 1,
                _ => {}
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    eprintln!("3500 sets: {results} applied, {busy} answered busy, {refused_busy} refused by the hub queue");
    assert!(pending.is_empty(), "{} requests got no answer", pending.len());
    assert!(busy > 0, "the burst did not reach the rate limit");
    drop(links);
    let _ = std::fs::remove_dir_all(&dir);
}
