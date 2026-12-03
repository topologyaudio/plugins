//! The "Link" key source: instead of the sidechain input, listen to another IronJaw plugin's tap (see crates/ij-tap).
//! Nothing is routed in the DAW; the user picks the source in the editor and the choice is saved with the project.
//!
//! Timing: the key is read at this plugin's own timeline position minus `delay`, and the main signal is delayed by
//! the same amount (reported to the host as latency). That gives the source `delay` frames to have written its
//! block, which covers a host that runs this plugin before the source inside one buffer. While the transport is
//! stopped, or when the source is further behind than that, the newest key samples are used instead.
use ij_tap::{InstanceId, Read, Reader, Source, Taps, Target, NO_TIME, TAP_IN};
use nih_plug::params::persist::PersistentField;
use std::sync::atomic::{AtomicI64, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

/// The longest link delay, in frames; shorter when the host's largest buffer is.
pub const MAX_DELAY: usize = 2048;
/// How long an offline read waits for the source to render the samples it needs.
const OFFLINE_WAIT: std::time::Duration = std::time::Duration::from_millis(25);
/// "Much faster than real time": this many times.
const FAST_FACTOR: f64 = 2.5;

/// What the audio thread last saw, for the editor.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    /// Link is not the selected key source.
    Off,
    NoSource,
    Aligned,
    /// Live, but not on the timeline: the frames this plugin was ahead of the source (0 = no timeline).
    Latest(u32),
    Stale,
    RateMismatch,
}

struct Inner {
    target: Target,
    /// what the user picked, as last seen in the source list (shown while the source is not loaded)
    name: Mutex<String>,
    status: AtomicU32,
    shortfall: AtomicU32,
    /// blocks read as aligned / as newest samples / as silence since the plugin was initialized (IJ_TAP_LOG)
    counts: [AtomicU64; 3],
    worst_shortfall: AtomicU32,
    // diagnostics for IJ_TAP_LOG: how this plugin's own host positions and the source's behave
    timed_blocks: AtomicU64,
    own_jumps: AtomicU64,
    source_jumps: AtomicU64,
    /// frames the source is ahead of what this plugin asks for (negative = behind), range since the last log line
    lead_min: AtomicI64,
    lead_max: AtomicI64,
    block_max: AtomicU32,
    delay: AtomicU32,
    offline: AtomicU32,
    waits_timed_out: AtomicU64,
}

/// The saved choice of source plus the hand-off to the audio thread. A persisted field of the plugin's parameters;
/// clones share one state.
#[derive(Clone)]
pub struct LinkChoice {
    inner: Arc<Inner>,
}

impl Default for LinkChoice {
    fn default() -> Self {
        Self {
            inner: Arc::new(Inner {
                target: Target::new(),
                name: Mutex::new(String::new()),
                status: AtomicU32::new(0),
                shortfall: AtomicU32::new(0),
                counts: Default::default(),
                worst_shortfall: AtomicU32::new(0),
                timed_blocks: AtomicU64::new(0),
                own_jumps: AtomicU64::new(0),
                source_jumps: AtomicU64::new(0),
                lead_min: AtomicI64::new(i64::MAX),
                lead_max: AtomicI64::new(i64::MIN),
                block_max: AtomicU32::new(0),
                delay: AtomicU32::new(0),
                offline: AtomicU32::new(0),
                waits_timed_out: AtomicU64::new(0),
            }),
        }
    }
}

impl LinkChoice {
    pub fn target(&self) -> &Target {
        &self.inner.target
    }
    /// The picked source's name, empty when nothing is picked.
    pub fn name(&self) -> String {
        self.inner.name.lock().map(|n| n.clone()).unwrap_or_default()
    }
    pub fn picked(&self) -> Option<(InstanceId, u32)> {
        let id = self.inner.target.id();
        (!id.is_none()).then(|| (id, self.inner.target.tap()))
    }
    /// The user picked a source (editor thread).
    pub fn choose(&self, source: &Source) {
        if let Ok(mut name) = self.inner.name.lock() {
            *name = source.name.clone();
        }
        self.inner.target.set(source.id, source.tap);
        self.refresh();
    }
    pub fn clear(&self) {
        if let Ok(mut name) = self.inner.name.lock() {
            name.clear();
        }
        self.inner.target.set(InstanceId::NONE, TAP_IN);
    }
    /// Looks the picked source up again: it may have loaded after this plugin, or come back in another slot.
    /// Not for the audio thread.
    pub fn refresh(&self) {
        if let Some(taps) = Taps::global() {
            self.inner.target.refresh(taps);
        }
    }
    pub fn status(&self) -> Status {
        let short = self.inner.shortfall.load(Relaxed);
        match self.inner.status.load(Relaxed) {
            1 => Status::NoSource,
            2 => Status::Aligned,
            3 => Status::Latest(short),
            4 => Status::Stale,
            5 => Status::RateMismatch,
            _ => Status::Off,
        }
    }
    fn set_status(&self, status: Status) {
        let (code, short) = match status {
            Status::Off => (0, 0),
            Status::NoSource => (1, 0),
            Status::Aligned => (2, 0),
            Status::Latest(short) => (3, short),
            Status::Stale => (4, 0),
            Status::RateMismatch => (5, 0),
        };
        self.inner.shortfall.store(short, Relaxed);
        self.inner.status.store(code, Relaxed);
        match status {
            Status::Aligned => self.inner.counts[0].fetch_add(1, Relaxed),
            Status::Latest(_) => self.inner.counts[1].fetch_add(1, Relaxed),
            Status::Off => 0,
            _ => self.inner.counts[2].fetch_add(1, Relaxed),
        };
        self.inner.worst_shortfall.fetch_max(short, Relaxed);
    }
    /// One line for the IJ_TAP_LOG file.
    fn log_line(&self) -> String {
        let c = &self.inner.counts;
        let i = &self.inner;
        let (lead_min, lead_max) = (i.lead_min.swap(i64::MAX, Relaxed), i.lead_max.swap(i64::MIN, Relaxed));
        let lead = if lead_min > lead_max { "none".to_string() } else { format!("{lead_min}..{lead_max}") };
        format!(
            "inst={:p} delay={} offline={} waits_timed_out={} source={:?} status={:?} aligned_blocks={} latest_blocks={} silent_blocks={} worst_shortfall={} timed_blocks={} own_jumps={} source_jumps={} source_lead={} block_max={}",
            Arc::as_ptr(&self.inner),
            i.delay.load(Relaxed),
            i.offline.load(Relaxed),
            i.waits_timed_out.load(Relaxed),
            self.name(),
            self.status(),
            c[0].load(Relaxed),
            c[1].load(Relaxed),
            c[2].load(Relaxed),
            i.worst_shortfall.load(Relaxed),
            i.timed_blocks.load(Relaxed),
            i.own_jumps.load(Relaxed),
            i.source_jumps.load(Relaxed),
            lead,
            i.block_max.swap(0, Relaxed)
        )
    }
}

/// Saved as `1|<id, 32 hex>|<tap code, 8 hex>|<name>`; anything else loads as "nothing picked".
impl<'a> PersistentField<'a, String> for LinkChoice {
    fn set(&self, new_value: String) {
        let mut parts = new_value.splitn(4, '|');
        let parsed = match (parts.next(), parts.next(), parts.next(), parts.next()) {
            (Some("1"), Some(id), Some(tap), Some(name)) => match (id.parse::<InstanceId>(), u32::from_str_radix(tap, 16)) {
                (Ok(id), Ok(tap)) => Some((id, tap, name)),
                _ => None,
            },
            _ => None,
        };
        match parsed {
            Some((id, tap, name)) if !id.is_none() => {
                if let Ok(mut n) = self.inner.name.lock() {
                    *n = name.chars().take(64).collect();
                }
                self.inner.target.set(id, tap);
            }
            _ => self.clear(),
        }
    }
    fn map<F, R>(&self, f: F) -> R
    where
        F: Fn(&String) -> R,
    {
        let text = match self.picked() {
            Some((id, tap)) => format!("1|{id}|{tap:08x}|{}", self.name()),
            None => String::new(),
        };
        f(&text)
    }
}

/// The audio thread's half: the reader, one block of key, and the delay that lines the main signal up with it.
pub struct LinkKey {
    choice: LinkChoice,
    reader: Option<Reader>,
    key: Vec<f32>,
    delay_l: Vec<f32>,
    delay_r: Vec<f32>,
    delay_pos: usize,
    delay: usize,
    was_on: bool,
    /// the host renders offline (faster or slower than real time): a read may wait for the source
    offline: bool,
    /// blocks to go before an offline read may wait again, after a wait that ran out
    no_wait_for: u32,
    /// The host is getting through audio much faster than real time (measured over the last tenth of a second of
    /// audio, which no host playing in real time keeps up). Not every host says when it renders offline (REAPER
    /// does not tell a CLAP plugin), so this stands in for `offline`; it takes that tenth of a second to notice.
    fast: bool,
    speed_since: Option<std::time::Instant>,
    speed_frames: u64,
    sample_rate: f32,
    /// where the next block starts if the host's position just carries on (`NO_TIME` = unknown)
    expected_time: i64,
    /// frames until the next background refresh is asked for
    refresh_in: i64,
    refresh_every: i64,
}

impl LinkKey {
    pub fn new(choice: LinkChoice) -> Self {
        Self {
            choice,
            reader: None,
            key: Vec::new(),
            delay_l: Vec::new(),
            delay_r: Vec::new(),
            delay_pos: 0,
            delay: 0,
            was_on: false,
            offline: false,
            no_wait_for: 0,
            fast: false,
            speed_since: None,
            speed_frames: 0,
            sample_rate: 48_000.0,
            expected_time: NO_TIME,
            refresh_in: 0,
            refresh_every: 12_000,
        }
    }

    /// Host initialization (not the audio thread).
    pub fn prepare(&mut self, sample_rate: f32, max_block: usize, offline: bool) {
        self.offline = offline;
        self.no_wait_for = 0;
        self.fast = false;
        self.speed_since = None;
        self.sample_rate = sample_rate.max(1.0);
        self.choice.inner.offline.store(offline as u32, Relaxed);
        let max_block = max_block.max(64);
        self.delay = max_block.min(MAX_DELAY);
        self.choice.inner.delay.store(self.delay as u32, Relaxed);
        self.key = vec![0.0; max_block];
        self.delay_l = vec![0.0; self.delay];
        self.delay_r = vec![0.0; self.delay];
        self.delay_pos = 0;
        self.refresh_every = (sample_rate as i64 / 4).max(1);
        self.refresh_in = 0;
        match (&mut self.reader, Taps::global()) {
            (Some(reader), _) => reader.set_sample_rate(sample_rate),
            (None, Some(taps)) => self.reader = Some(Reader::new(taps, sample_rate)),
            (None, None) => {}
        }
        self.choice.refresh();
    }

    pub fn reset(&mut self) {
        self.delay_l.fill(0.0);
        self.delay_r.fill(0.0);
    }

    /// Frames of extra latency while Link is the key source.
    pub fn delay(&self) -> usize {
        self.delay
    }

    /// Reads the block's key. `on` = Link is the selected source; `time` = the host timeline sample of the block's
    /// first frame, or `NO_TIME`. Returns true when a background refresh is due. Audio thread.
    pub fn begin_block(&mut self, on: bool, frames: usize, time: i64) -> bool {
        if on && !self.was_on {
            self.reset();
        }
        self.was_on = on;
        if !on {
            self.choice.set_status(Status::Off);
            return false;
        }
        let frames = frames.min(self.key.len());
        // how fast is the host going? (a clock read, no system call)
        let now = std::time::Instant::now();
        match self.speed_since {
            None => {
                self.speed_since = Some(now);
                self.speed_frames = 0;
            }
            Some(since) => {
                self.speed_frames += frames as u64;
                if self.speed_frames as f32 >= self.sample_rate * 0.1 {
                    let audio = self.speed_frames as f64 / self.sample_rate as f64;
                    self.fast = audio > FAST_FACTOR * now.duration_since(since).as_secs_f64();
                    self.speed_since = Some(now);
                    self.speed_frames = 0;
                }
            }
        }
        self.choice.inner.offline.store(self.offline as u32 + 2 * self.fast as u32, Relaxed);
        let key = &mut self.key[..frames];
        let status = match self.reader.as_mut() {
            None => {
                key.fill(0.0);
                Status::NoSource
            }
            Some(reader) => {
                reader.follow(self.choice.target());
                let key_time = if time == NO_TIME { NO_TIME } else { time.wrapping_sub(self.delay as i64) };
                // diagnostics
                let d = &self.choice.inner;
                d.block_max.fetch_max(frames as u32, Relaxed);
                d.source_jumps.store(reader.source_jumps(), Relaxed);
                if time != NO_TIME {
                    d.timed_blocks.fetch_add(1, Relaxed);
                    if self.expected_time != NO_TIME && time != self.expected_time {
                        d.own_jumps.fetch_add(1, Relaxed);
                    }
                    if let Some(until) = reader.available_until() {
                        let lead = until.wrapping_sub(key_time.wrapping_add(frames as i64));
                        d.lead_min.fetch_min(lead, Relaxed);
                        d.lead_max.fetch_max(lead, Relaxed);
                    }
                }
                self.expected_time = if time == NO_TIME { NO_TIME } else { time.wrapping_add(frames as i64) };
                // In an offline render the source's track may simply not have been rendered this far yet:
                // wait for it (briefly, and not again for a while if it does not come).
                let read = if (self.offline || self.fast) && self.no_wait_for == 0 {
                    let (read, timed_out) = reader.read_waiting(key, key_time, OFFLINE_WAIT);
                    if timed_out {
                        self.no_wait_for = 200;
                        d.waits_timed_out.fetch_add(1, Relaxed);
                    }
                    read
                } else {
                    self.no_wait_for = self.no_wait_for.saturating_sub(1);
                    reader.read(key, key_time)
                };
                match read {
                    Read::Aligned => Status::Aligned,
                    Read::Latest => Status::Latest(reader.shortfall()),
                    Read::Stale => Status::Stale,
                    Read::RateMismatch => Status::RateMismatch,
                    Read::Gone => Status::NoSource,
                }
            }
        };
        self.choice.set_status(status);
        self.refresh_in -= frames as i64;
        if self.refresh_in <= 0 {
            self.refresh_in = self.refresh_every;
            return true;
        }
        false
    }

    /// The key sample of frame `i` of the block `begin_block` read.
    #[inline]
    pub fn key(&self, i: usize) -> f32 {
        self.key.get(i).copied().unwrap_or(0.0)
    }

    /// Delays one frame of the main signal by `delay()` frames.
    #[inline]
    pub fn delay_main(&mut self, x: [f32; 2]) -> [f32; 2] {
        if self.delay == 0 {
            return x;
        }
        let out = [self.delay_l[self.delay_pos], self.delay_r[self.delay_pos]];
        self.delay_l[self.delay_pos] = x[0];
        self.delay_r[self.delay_pos] = x[1];
        self.delay_pos += 1;
        if self.delay_pos >= self.delay {
            self.delay_pos = 0;
        }
        out
    }
}

/// What the plugin's background thread does for the link (asked for by the audio thread a few times a second).
pub fn background_refresh(choice: &LinkChoice) {
    // Developer aid for scripted host tests: with IJ_TAP_PICK=<source name>, an instance with nothing picked
    // picks the first source of that name (what a click in the editor does).
    if choice.picked().is_none() {
        if let Some(wanted) = std::env::var_os("IJ_TAP_PICK") {
            let wanted = wanted.to_string_lossy();
            if let Some(source) = list_sources().iter().find(|s| s.name == wanted) {
                choice.choose(source);
            }
        }
    }
    choice.refresh();
    // Developer aid: with IJ_TAP_LOG=<file> every instance appends its link statistics there.
    if let Some(path) = std::env::var_os("IJ_TAP_LOG") {
        use std::io::Write;
        if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(file, "{}", choice.log_line());
        }
    }
}

/// The sources the picker offers, by name. Not for the audio thread.
pub fn list_sources() -> Vec<Source> {
    let mut sources = Taps::global().map(|t| t.sources()).unwrap_or_default();
    sources.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.id.0.cmp(&b.id.0)));
    sources
}

/// Changes when the source list may have.
pub fn registry_seq() -> u32 {
    Taps::global().map(|t| t.registry_seq()).unwrap_or(0)
}
