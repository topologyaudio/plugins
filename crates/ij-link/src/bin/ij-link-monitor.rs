//! ij-link-monitor: a console hub for trying ij-link without Cohort.
//!
//! Lists instances as they come and go, prints chains, and sends commands. Reads commands from
//! stdin, one per line (type `help`). When stdin ends the monitor quits, so it can be scripted:
//! `wait <ms>` pauses a script.
//!
//! Options: `--dir <folder>` (default: IJ_LINK_DIR or %APPDATA%\IronJaw\link), `--tag <word>`
//! (run as a separate test hub with this tag in its file name), `--watch` (start with watch on).
use ij_link::hub::{Event, Hub, HubOptions, InstanceInfo};
use ij_link::proto::{Route, SetValue};
use std::io::BufRead;
use std::sync::mpsc;
use std::time::{Duration, Instant};

const HELP: &str = "commands:
  list                         instances (number, id, plugin, format)
  show <inst>                  parameters with values, meters, routes
  chains                       which instances share a channel, in signal order
  watch [on|off]               print parameter changes and meters as they happen
  set <inst> <param> <value>   value in real units (a number), n=<0..1> normalised, or text (\"8\", \"4:1\")
  identify <inst>              flash \"linked\" in the instance's editor
  get <inst>                   ask for the full state again
  snapshot <inst>              all parameters in real units
  routes <inst>                incoming routes
  route-set <inst> <json>      replace incoming routes, e.g. [{\"input\":\"sidechain\",\"source\":\"<id>\",\"tap\":\"post\",\"amount\":1}]
  route-clear <inst>
  data <inst> | data-set <inst> <text> | data-clear <inst>
  reset-meters <inst>
  wait <ms>                    pause (for scripts)
  quit
<inst> is the number from `list`, an id or id prefix, or a plugin slug when only one instance has it.";

fn short(id: &str) -> &str {
    &id[..8.min(id.len())]
}

fn line_of(i: &InstanceInfo) -> String {
    format!(
        "#{} {} {} ({}) {} sr={} latency={} params={}{}",
        i.number,
        short(&i.id),
        i.name,
        i.slug,
        if i.api.is_empty() { "-" } else { &i.api },
        i.sample_rate,
        i.latency,
        i.params.len(),
        if i.takes_routes() { " routes" } else { "" }
    )
}

fn name_of(hub: &Hub, id: &str) -> String {
    match hub.instance(id) {
        Some(i) => format!("#{} {} {}", i.number, i.slug, short(&i.id)),
        None => format!("local {}", short(id)),
    }
}

fn print_chains(hub: &Hub) {
    let v = hub.chains();
    if v.chains.is_empty() {
        println!("chains: none");
    }
    for (k, c) in v.chains.iter().enumerate() {
        let names: Vec<String> = c.nodes.iter().map(|n| name_of(hub, n)).collect();
        let held = c.links.iter().any(|l| l.held);
        println!("chain {}: {}  (confidence {:.2}{})", k + 1, names.join(" -> "), c.confidence, if held { ", held while silent" } else { "" });
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut opts = HubOptions { app: "ij-link-monitor".into(), ..Default::default() };
    let mut watch = false;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--dir" if i + 1 < args.len() => {
                opts.dir = Some(args[i + 1].clone().into());
                i += 1;
            }
            "--tag" if i + 1 < args.len() => {
                opts.isolated = Some(args[i + 1].clone());
                i += 1;
            }
            "--watch" => watch = true,
            "--help" | "-h" => {
                println!("ij-link-monitor [--dir <folder>] [--tag <word>] [--watch]\n\n{HELP}");
                return;
            }
            other => {
                eprintln!("unknown option {other}");
                std::process::exit(2);
            }
        }
        i += 1;
    }
    let hub = match Hub::start(opts) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("could not start the hub: {e}");
            std::process::exit(1);
        }
    };
    println!("hub on {}  file {}", hub.address(), hub.file().map(|f| f.display().to_string()).unwrap_or_else(|| "(none)".into()));

    let (tx, rx) = mpsc::channel::<Option<String>>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            match line {
                Ok(l) => {
                    if tx.send(Some(l)).is_err() {
                        return;
                    }
                }
                Err(_) => break,
            }
        }
        let _ = tx.send(None);
    });

    let mut paused_until: Option<Instant> = None;
    let mut queued: std::collections::VecDeque<String> = Default::default();
    let mut input_done = false;
    let mut last_meters = Instant::now();
    loop {
        for e in hub.drain_events() {
            match e {
                Event::Added(id) => {
                    if let Some(i) = hub.instance(&id) {
                        println!("+ {}", line_of(&i));
                    }
                }
                Event::Removed(id) => println!("- {} gone", short(&id)),
                Event::IdChanged { old, new } => println!("~ {} is now {}", short(&old), short(&new)),
                Event::DescriptionChanged(id) => {
                    if let Some(i) = hub.instance(&id) {
                        println!("~ {}", line_of(&i));
                    }
                }
                Event::ChainsChanged => print_chains(&hub),
                Event::StateChanged { id, params } if watch && !params.is_empty() => {
                    if let Some(i) = hub.instance(&id) {
                        let vals: Vec<String> = params.iter().filter_map(|p| i.values.get(p).map(|v| format!("{p}={}", v.s))).collect();
                        let pend = if i.pending.is_empty() { String::new() } else { format!("  (not yet in the host: {})", i.pending.join(", ")) };
                        println!("  #{} {}: {}{}", i.number, i.slug, vals.join("  "), pend);
                    }
                }
                Event::SetResult(r) => {
                    let ok: Vec<String> = r.applied.iter().map(|(k, a)| format!("{k}: {} -> {}", a.prev.s, a.now.s)).collect();
                    let bad: Vec<String> = r.refused.iter().map(|(k, why)| format!("{k}: {why}")).collect();
                    println!(
                        "set #{}: {}{}{}",
                        r.req,
                        ok.join(", "),
                        if bad.is_empty() { String::new() } else { format!("  refused {}", bad.join(", ")) },
                        if r.pending { "  (editor closed: in effect, host told when the editor opens)" } else { "" }
                    );
                }
                Event::Snapshot(s) => println!("snapshot {}: {}", short(&s.id), serde_json::to_string(&s.values).unwrap_or_default()),
                Event::Ack { id, what, ok, error, .. } => {
                    println!("{} {}: {}", what, short(&id), if ok { "ok".to_string() } else { format!("refused: {error}") })
                }
                Event::RoutesChanged(id) => {
                    if let Ok(r) = hub.routes(&id) {
                        println!("routes {}: {}", short(&id), serde_json::to_string(&r).unwrap_or_default());
                    }
                }
                Event::DataChanged(id) => println!("data {}: {:?}", short(&id), hub.hub_data(&id).ok().flatten()),
                Event::Pong { n } => println!("pong {n}"),
                Event::Overflow => println!("(events dropped)"),
                _ => {}
            }
        }
        if watch && last_meters.elapsed() > Duration::from_millis(500) {
            last_meters = Instant::now();
            for i in hub.instances() {
                if !i.meters.is_empty() {
                    let m: Vec<String> = i.meters.iter().map(|(k, v)| format!("{k}={v:.1}")).collect();
                    println!("  #{} {} meters: {}", i.number, i.slug, m.join(" "));
                }
            }
        }
        while let Ok(l) = rx.try_recv() {
            match l {
                Some(l) => queued.push_back(l),
                None => input_done = true,
            }
        }
        if paused_until.is_some_and(|t| Instant::now() < t) {
            std::thread::sleep(Duration::from_millis(20));
            continue;
        }
        paused_until = None;
        if let Some(cmd) = queued.pop_front() {
            match command(&hub, cmd.trim(), &mut watch) {
                Flow::Go => {}
                Flow::Wait(ms) => paused_until = Some(Instant::now() + Duration::from_millis(ms)),
                Flow::Quit => break,
            }
            continue;
        }
        if input_done {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    hub.stop();
    println!("hub stopped");
}

enum Flow {
    Go,
    Wait(u64),
    Quit,
}

fn command(hub: &Hub, line: &str, watch: &mut bool) -> Flow {
    if line.is_empty() || line.starts_with('#') {
        return Flow::Go;
    }
    println!("> {line}");
    let mut parts = line.splitn(2, ' ');
    let cmd = parts.next().unwrap_or("");
    let rest = parts.next().unwrap_or("").trim();
    let target = |s: &str| -> Option<String> {
        let r = hub.resolve(s);
        if r.is_none() {
            println!("no instance matches \"{s}\"");
        }
        r
    };
    let first = rest.split_whitespace().next().unwrap_or("");
    let after_first = rest[first.len()..].trim();
    let report = |r: Result<u64, ij_link::hub::HubError>| {
        if let Err(e) = r {
            println!("error: {e}");
        }
    };
    match cmd {
        "help" => println!("{HELP}"),
        "quit" | "exit" => return Flow::Quit,
        "wait" => return Flow::Wait(rest.parse().unwrap_or(1000)),
        "list" => {
            let l = hub.instances();
            if l.is_empty() {
                println!("no instances");
            }
            for i in l {
                println!("{}", line_of(&i));
            }
        }
        "chains" => print_chains(hub),
        "watch" => {
            *watch = rest != "off";
            println!("watch {}", if *watch { "on" } else { "off" });
        }
        "show" => {
            if let Some(id) = target(first) {
                let i = hub.instance(&id).unwrap();
                println!("{}\n  id {}", line_of(&i), i.id);
                for p in &i.params {
                    let v = i.values.get(&p.id).map(|v| format!("{} (n {:.4}, v {})", v.s, v.n, v.v)).unwrap_or_default();
                    let steps = p.choices.as_ref().map(|c| format!(" [{}]", c.join("|"))).unwrap_or_default();
                    println!("  {:<12} {:<20} {} .. {} {}{}  = {}", p.id, p.name, p.min, p.max, p.unit, steps, v);
                }
                println!("  meters {:?}", i.meters);
                if i.takes_routes() {
                    println!("  inputs {:?}\n  routes {}", i.inputs, serde_json::to_string(&i.routes).unwrap_or_default());
                }
                if !i.pending.is_empty() {
                    println!("  not yet in the host: {}", i.pending.join(", "));
                }
            }
        }
        "set" => {
            let p: Vec<&str> = rest.splitn(3, ' ').collect();
            if p.len() < 3 {
                println!("usage: set <inst> <param> <value>");
            } else if let Some(id) = target(p[0]) {
                let v = p[2].trim();
                let value = if let Some(n) = v.strip_prefix("n=") {
                    n.parse().map(|n| SetValue::Norm { n }).unwrap_or(SetValue::Text(v.into()))
                } else if let Ok(x) = v.parse::<f64>() {
                    SetValue::Plain(x)
                } else {
                    SetValue::Text(v.trim_matches('"').into())
                };
                report(hub.set(&id, &[(p[1].to_string(), value)], "monitor"));
            }
        }
        "identify" => {
            if let Some(id) = target(first) {
                report(hub.identify(&id));
            }
        }
        "get" => {
            if let Some(id) = target(first) {
                report(hub.refresh(&id));
            }
        }
        "snapshot" => {
            if let Some(id) = target(first) {
                report(hub.snapshot(&id));
            }
        }
        "reset-meters" => {
            if let Some(id) = target(first) {
                report(hub.reset_meters(&id));
            }
        }
        "routes" => {
            if let Some(id) = target(first) {
                match hub.routes(&id) {
                    Ok(r) => println!("routes: {}", serde_json::to_string(&r).unwrap_or_default()),
                    Err(e) => println!("error: {e}"),
                }
            }
        }
        "route-set" => {
            if let Some(id) = target(first) {
                match serde_json::from_str::<Vec<Route>>(after_first) {
                    Ok(r) => report(hub.set_routes(&id, r)),
                    Err(e) => println!("error: not a route list: {e}"),
                }
            }
        }
        "route-clear" => {
            if let Some(id) = target(first) {
                report(hub.clear_routes(&id));
            }
        }
        "data" => {
            if let Some(id) = target(first) {
                println!("data: {:?}", hub.hub_data(&id).ok().flatten());
            }
        }
        "data-set" => {
            if let Some(id) = target(first) {
                report(hub.set_hub_data(&id, after_first));
            }
        }
        "data-clear" => {
            if let Some(id) = target(first) {
                report(hub.clear_hub_data(&id));
            }
        }
        _ => println!("unknown command; type help"),
    }
    Flow::Go
}
