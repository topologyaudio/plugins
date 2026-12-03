//! ij-tap: IronJaw Taps. Any IronJaw plugin can publish its audio and any other can listen to
//! it, with nothing routed in the DAW: a routeless sidechain, or any knob following another
//! track.
//!
//! # How it works
//! One named shared-memory segment per logon session (`Local\IronJawTaps.1`). The first plugin
//! that loads creates it; the others open it. It holds a registry of taps (1024 slots) and one
//! mono ring per tap; a ring only takes memory once its slot has been claimed. Nothing runs in
//! the background and no audio goes through a socket or a pipe. (Parameters, meters and route
//! edits travel over the separate `ij-link` crate; this one is only the audio.)
//!
//! * A plugin that wants to be heard **claims** a slot ([`Taps::claim`]) and gets a
//!   [`Publisher`]. In `process` it writes its block together with the host timeline position of
//!   the block's first sample.
//! * A plugin that wants to listen holds a [`Reader`] and asks for the samples **of its own
//!   timeline position**. Hosts that run tracks ahead of each other by different amounts
//!   (REAPER's anticipative FX, offline renders) then cannot make the key arrive late. Without a
//!   timeline on either side the reader gets the newest samples (within one host block).
//! * A plugin can offer several taps (`TAP_IN` before its processing, `TAP_OUT` after), each
//!   with its own slot.
//! * Sources are found by a 128-bit [`InstanceId`] that the publishing plugin keeps in its saved
//!   state, plus the tap code, so a route survives a project reload. [`Target`] carries "which source" from the
//!   editor or a timer to the audio thread.
//!
//! # Threads
//! [`Publisher::write`], [`Reader::read`], [`Reader::follow`] and everything in [`envelope`] are
//! safe on the audio thread: no locks, no allocation, no system calls. [`Taps::global`],
//! [`Taps::open`], [`Taps::claim`], [`Taps::sources`], [`Taps::sweep`], [`Target::refresh`] and
//! dropping a [`Publisher`] are not: call them from `initialize`, the editor or a timer.
//!
//! # Trust
//! Other processes write this memory. Every index taken from it is masked or range-checked
//! before use, sizes are validated once when the segment is opened and then kept locally, and
//! nothing here can panic on the audio thread because of what another process wrote. The audio
//! itself is whatever the source sent: treat it like any sidechain input (it may hold NaNs).
//!
//! # Limits (version 1)
//! * Mono, at the source's sample rate. A reader at another rate gets silence
//!   ([`Read::RateMismatch`]).
//! * Windows only across processes and across plugin binaries; see `sys.rs`.
//! * A segment made by an elevated host is not visible to a sandboxed one.
mod layout;
mod publisher;
mod reader;
mod sys;

pub mod envelope;

pub use layout::{LAYOUT_MAJOR, LAYOUT_MINOR, NO_TIME};
pub use publisher::Publisher;
pub use reader::{Read, Reader, Target};

use layout::*;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::*};
use std::sync::Arc;
use sys::Segment;

/// Name of the segment every IronJaw plugin uses. The layout's major version is part of it.
pub const GLOBAL_NAME: &str = "IronJawTaps.1";

/// The signal a plugin receives, before its own processing.
pub const TAP_IN: u32 = kind(b"in  ");
/// The signal a plugin sends on, after its own processing.
pub const TAP_OUT: u32 = kind(b"out ");

/// A four-character code for [`Describe::kind`] and [`Describe::tap`], e.g. `kind(b"COHT")`.
pub const fn kind(tag: &[u8; 4]) -> u32 {
    u32::from_le_bytes(*tag)
}
/// The four characters of a product code, for display.
pub fn kind_text(kind: u32) -> String {
    kind.to_le_bytes().iter().map(|&b| if b.is_ascii_graphic() { b as char } else { '.' }).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TapError {
    /// The operating system refused (the Win32 error code).
    Os(u32),
    /// The segment exists but whoever creates it has not finished.
    NotReady,
    /// The segment is not one this build can use.
    Incompatible(&'static str),
    /// Every slot is taken by a running plugin.
    Full,
    BadConfig,
}
impl fmt::Display for TapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TapError::Os(code) => write!(f, "the operating system refused the shared memory (error {code})"),
            TapError::NotReady => write!(f, "the shared memory is still being set up by another plugin"),
            TapError::Incompatible(why) => write!(f, "the shared memory is not usable by this build: {why}"),
            TapError::Full => write!(f, "every link slot is in use"),
            TapError::BadConfig => write!(f, "invalid link sizes"),
        }
    }
}
impl std::error::Error for TapError {}


/// Sizes of a segment. Only the process that creates the segment decides them; everyone else
/// reads them from the header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    pub slots: u32,
    /// Frames per ring: a power of two, at least 8192.
    pub ring_frames: u32,
}
impl Default for Config {
    /// 1024 taps for the whole machine, 65 536 frames each (1.4 s at 48 kHz, 0.34 s at 192 kHz).
    /// That is 268 MB of reserved address space; memory is only used for the slot table (256 KB)
    /// and for the rings that have been claimed (256 KB each).
    fn default() -> Self {
        Self { slots: 1024, ring_frames: 1 << 16 }
    }
}
impl Config {
    fn valid(&self) -> bool {
        (1..=4096).contains(&self.slots) && self.ring_frames.is_power_of_two() && (8192..=1 << 22).contains(&self.ring_frames)
    }
    fn ring_bytes(&self) -> usize {
        self.ring_frames as usize * 4
    }
    /// Where ring 0 starts: after the header and the slot table, on a `RING_ALIGN` boundary.
    fn rings_offset(&self, slot_header_bytes: usize) -> usize {
        (HEADER_BYTES + self.slots as usize * slot_header_bytes).next_multiple_of(RING_ALIGN)
    }
    fn total_bytes(&self, slot_header_bytes: usize) -> usize {
        self.rings_offset(slot_header_bytes) + self.slots as usize * self.ring_bytes()
    }
}

/// Identifies a plugin instance across sessions. The plugin stores it in its state (as the 32
/// hex characters of `to_string()`); zero means "none".
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct InstanceId(pub u128);
impl InstanceId {
    pub const NONE: InstanceId = InstanceId(0);
    /// A new random id. Not for the audio thread.
    pub fn random() -> Self {
        let mut bytes = [0u8; 16];
        if getrandom::fill(&mut bytes).is_err() {
            // no system randomness: time and address are still unique enough to tell instances apart
            let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(1);
            bytes = (t ^ ((&bytes as *const _ as u128) << 64) ^ ((sys::own_pid() as u128) << 96)).to_le_bytes();
        }
        let id = u128::from_le_bytes(bytes);
        InstanceId(if id == 0 { 1 } else { id })
    }
    pub fn is_none(&self) -> bool {
        self.0 == 0
    }
    fn hi(&self) -> u64 {
        (self.0 >> 64) as u64
    }
    fn lo(&self) -> u64 {
        self.0 as u64
    }
    fn from_parts(hi: u64, lo: u64) -> Self {
        InstanceId(((hi as u128) << 64) | lo as u128)
    }
}
impl fmt::Display for InstanceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:032x}", self.0)
    }
}
impl fmt::Debug for InstanceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "InstanceId({self})")
    }
}
impl std::str::FromStr for InstanceId {
    type Err = ();
    fn from_str(s: &str) -> Result<Self, ()> {
        if s.len() != 32 {
            return Err(());
        }
        u128::from_str_radix(s, 16).map(InstanceId).map_err(|_| ())
    }
}

/// A source as the audio thread addresses it: a slot and the generation of its current owner.
/// It stops matching the moment the slot changes hands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceRef {
    pub(crate) slot: u32,
    pub(crate) generation: u32,
}
impl SourceRef {
    pub(crate) fn to_bits(self) -> u64 {
        ((self.slot as u64) << 32) | self.generation as u64
    }
    pub(crate) fn from_bits(bits: u64) -> Self {
        Self { slot: (bits >> 32) as u32, generation: bits as u32 }
    }
}

/// What a plugin says about itself when it claims a slot.
#[derive(Debug, Clone)]
pub struct Describe<'a> {
    /// The id from the plugin's saved state, or `InstanceId::random()` for a new instance.
    pub id: InstanceId,
    /// Which of the instance's signals this is, e.g. `TAP_IN` or `TAP_OUT`. One slot per tap.
    pub tap: u32,
    /// The product, e.g. `kind(b"COHT")`.
    pub kind: u32,
    /// What the user sees in a source list (a track or strip name). Cut to 63 bytes.
    pub name: &'a str,
    pub sample_rate: f32,
}

/// One entry of the source list.
#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    pub source: SourceRef,
    pub id: InstanceId,
    pub tap: u32,
    pub kind: u32,
    pub name: String,
    pub sample_rate: f32,
    pub pid: u32,
    /// Published from this process (the same host, unless the host bridges plugins).
    pub same_process: bool,
    /// Wrote audio within the last half second.
    pub active: bool,
}

struct Inner {
    seg: Segment,
    slots: u32,
    ring_frames: u32,
    slot_header_bytes: usize,
    rings_offset: usize,
    /// Per slot: this process has committed the ring, so its audio thread may touch it.
    ring_ready: Box<[AtomicBool]>,
}

/// A handle on a segment. Cheap to clone; the segment is unmapped when the last clone, publisher
/// and reader are gone.
#[derive(Clone)]
pub struct Taps(Arc<Inner>);

impl Taps {
    /// The segment all IronJaw plugins share, opened once per plugin binary. `None` when it
    /// cannot be used (the reason is in [`Taps::global_error`]); the plugin then simply has no
    /// taps. Not for the audio thread.
    pub fn global() -> Option<&'static Taps> {
        global().as_ref().ok()
    }
    pub fn global_error() -> Option<TapError> {
        global().as_ref().err().copied()
    }

    /// Opens (or creates, with the default sizes) a named segment. For tools and tests; plugins
    /// use [`Taps::global`].
    pub fn open(name: &str) -> Result<Taps, TapError> {
        Self::open_with(name, Config::default())
    }

    /// As [`Taps::open`]; `config` only matters when this call creates the segment.
    pub fn open_with(name: &str, config: Config) -> Result<Taps, TapError> {
        if !config.valid() {
            return Err(TapError::BadConfig);
        }
        #[cfg(windows)]
        {
            let seg = Segment::shared(name, config.total_bytes(SLOT_HEADER_BYTES))?;
            Self::attach(seg, config)
        }
        #[cfg(not(windows))]
        {
            // process-local stand-in: the same name gives the same segment within this binary
            use std::collections::HashMap;
            use std::sync::{Mutex, OnceLock};
            static OPEN: OnceLock<Mutex<HashMap<String, Taps>>> = OnceLock::new();
            let mut open = OPEN.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
            if let Some(taps) = open.get(name) {
                return Ok(taps.clone());
            }
            let taps = Self::private(config)?;
            open.insert(name.to_string(), taps.clone());
            Ok(taps)
        }
    }

    /// A segment only this handle (and its clones) can see: tests, and offline renders that must
    /// not hear the rest of the machine.
    pub fn private(config: Config) -> Result<Taps, TapError> {
        if !config.valid() {
            return Err(TapError::BadConfig);
        }
        let seg = Segment::heap(config.total_bytes(SLOT_HEADER_BYTES))?;
        Self::attach(seg, config)
    }

    /// Writes the header when the memory is new, otherwise waits for whoever is writing it, then
    /// checks that this build can use what is there.
    fn attach(seg: Segment, config: Config) -> Result<Taps, TapError> {
        if seg.len() < HEADER_BYTES {
            return Err(TapError::Incompatible("smaller than a header"));
        }
        seg.commit(0, HEADER_BYTES)?;
        // SAFETY: the first HEADER_BYTES are committed, page aligned, and Header is all atomics.
        let header = unsafe { &*(seg.base() as *const Header) };
        match header.init.compare_exchange(INIT_NEW, INIT_WRITING, SeqCst, SeqCst) {
            Ok(_) => {
                header.magic.store(MAGIC, SeqCst);
                header.major.store(LAYOUT_MAJOR, SeqCst);
                header.minor.store(LAYOUT_MINOR, SeqCst);
                header.header_bytes.store(HEADER_BYTES as u32, SeqCst);
                header.slot_header_bytes.store(SLOT_HEADER_BYTES as u32, SeqCst);
                header.slot_count.store(config.slots, SeqCst);
                header.ring_frames.store(config.ring_frames, SeqCst);
                header.creator_pid.store(sys::own_pid(), SeqCst);
                header.rings_offset.store(config.rings_offset(SLOT_HEADER_BYTES) as u64, SeqCst);
                header.total_bytes.store(config.total_bytes(SLOT_HEADER_BYTES) as u64, SeqCst);
                header.created_ms.store(sys::now_ms(), SeqCst);
                header.init.store(INIT_READY, SeqCst);
            }
            Err(_) => {
                let mut waited = 0;
                while header.init.load(SeqCst) != INIT_READY {
                    if waited >= 2000 {
                        return Err(TapError::NotReady);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(1));
                    waited += 1;
                }
            }
        }
        if header.magic.load(SeqCst) != MAGIC {
            return Err(TapError::Incompatible("not an IronJaw Taps segment"));
        }
        if header.major.load(SeqCst) != LAYOUT_MAJOR {
            return Err(TapError::Incompatible("another layout version"));
        }
        if header.header_bytes.load(SeqCst) as usize != HEADER_BYTES {
            return Err(TapError::Incompatible("header size"));
        }
        let slot_header_bytes = header.slot_header_bytes.load(SeqCst) as usize;
        if !(SLOT_HEADER_BYTES..=65536).contains(&slot_header_bytes) || slot_header_bytes % 8 != 0 {
            return Err(TapError::Incompatible("slot header size"));
        }
        let found = Config { slots: header.slot_count.load(SeqCst), ring_frames: header.ring_frames.load(SeqCst) };
        if !found.valid() {
            return Err(TapError::Incompatible("sizes out of range"));
        }
        let rings_offset = found.rings_offset(slot_header_bytes);
        let total = found.total_bytes(slot_header_bytes);
        if header.rings_offset.load(SeqCst) != rings_offset as u64
            || header.total_bytes.load(SeqCst) != total as u64
            || total > seg.len()
        {
            return Err(TapError::Incompatible("sizes do not match the mapping"));
        }
        // the slot table (every process commits it; the first one gets zeroes, i.e. free slots)
        seg.commit(HEADER_BYTES, found.slots as usize * slot_header_bytes)?;
        Ok(Taps(Arc::new(Inner {
            seg,
            slots: found.slots,
            ring_frames: found.ring_frames,
            slot_header_bytes,
            rings_offset,
            ring_ready: (0..found.slots).map(|_| AtomicBool::new(false)).collect(),
        })))
    }

    pub fn config(&self) -> Config {
        Config { slots: self.0.slots, ring_frames: self.0.ring_frames }
    }
    pub(crate) fn ring_frames(&self) -> u64 {
        self.0.ring_frames as u64
    }

    fn header(&self) -> &Header {
        // SAFETY: checked in `attach`.
        unsafe { &*(self.0.seg.base() as *const Header) }
    }
    /// The slot header, or `None` for an index outside the segment.
    pub(crate) fn slot(&self, index: u32) -> Option<&SlotHeader> {
        if index >= self.0.slots {
            return None;
        }
        // SAFETY: `attach` checked that the slot table lies inside the mapping and committed it;
        // the offset is a multiple of 8 from a page-aligned base; SlotHeader is all atomics.
        Some(unsafe {
            &*(self.0.seg.base().add(HEADER_BYTES + index as usize * self.0.slot_header_bytes) as *const SlotHeader)
        })
    }
    /// Makes the slot's ring usable in this process. Every way of getting a `SourceRef` goes
    /// through here, which is what lets the audio thread touch the ring. Not for the audio thread.
    fn commit_ring(&self, index: u32) -> Result<(), TapError> {
        let Some(ready) = self.0.ring_ready.get(index as usize) else { return Err(TapError::BadConfig) };
        if !ready.load(SeqCst) {
            let bytes = self.config().ring_bytes();
            self.0.seg.commit(self.0.rings_offset + index as usize * bytes, bytes)?;
            ready.store(true, SeqCst);
        }
        Ok(())
    }
    /// The slot's ring: `ring_frames` f32 bit patterns. Index with `i & (ring_frames - 1)`.
    /// `None` until this process has committed it (see `commit_ring`). Audio-thread safe.
    pub(crate) fn ring(&self, index: u32) -> Option<&[AtomicU32]> {
        if !self.0.ring_ready.get(index as usize)?.load(Relaxed) {
            return None;
        }
        // SAFETY: `attach` checked that every ring lies inside the mapping, `commit_ring` made
        // this one accessible, and committed pages stay committed; 4-byte aligned.
        Some(unsafe {
            let at = self.0.seg.base().add(self.0.rings_offset + index as usize * self.config().ring_bytes());
            std::slice::from_raw_parts(at as *const AtomicU32, self.0.ring_frames as usize)
        })
    }
    pub(crate) fn bump_registry(&self) {
        self.header().registry_seq.fetch_add(1, SeqCst);
    }

    /// Changes whenever a source appears, disappears or is renamed. Safe anywhere; an editor can
    /// poll it and call [`Taps::sources`] only when it moved.
    pub fn registry_seq(&self) -> u32 {
        self.header().registry_seq.load(SeqCst)
    }

    /// Claims a slot for a plugin instance. If another running instance already publishes under
    /// the same `describe.id` and tap (a duplicated track, a cloned plugin) the newcomer gets a
    /// fresh id: compare
    /// [`Publisher::id`] with what you passed and save the new one. An instance that offers
    /// several taps claims once per tap, the later ones with the id the first claim returned.
    /// Not for the audio thread.
    pub fn claim(&self, describe: &Describe) -> Result<Publisher, TapError> {
        self.sweep();
        let mut id = if describe.id.is_none() { InstanceId::random() } else { describe.id };
        if self.find(id, describe.tap).is_some() {
            id = InstanceId::random();
        }
        for index in 0..self.0.slots {
            let slot = self.slot(index).ok_or(TapError::Full)?;
            if slot.state.compare_exchange(SLOT_FREE, SLOT_CLAIMING, SeqCst, SeqCst).is_err() {
                continue;
            }
            if let Err(error) = self.commit_ring(index) {
                slot.state.store(SLOT_FREE, SeqCst);
                return Err(error);
            }
            let generation = slot.generation.fetch_add(1, SeqCst).wrapping_add(1);
            slot.owner_pid.store(sys::own_pid(), SeqCst);
            slot.owner_start.store(sys::own_start(), SeqCst);
            slot.kind.store(describe.kind, SeqCst);
            slot.tap.store(describe.tap, SeqCst);
            slot.format.store(FORMAT_MONO_F32, SeqCst);
            slot.id_hi.store(id.hi(), SeqCst);
            slot.id_lo.store(id.lo(), SeqCst);
            slot.sample_rate.store(describe.sample_rate.to_bits(), SeqCst);
            write_name(slot, describe.name);
            slot.claimed_ms.store(sys::now_ms(), SeqCst);
            slot.last_write_ms.store(0, SeqCst);
            slot.map_seq.fetch_add(1, SeqCst);
            slot.cur_offset.store(NO_TIME, SeqCst);
            slot.cur_from.store(0, SeqCst);
            slot.prev_offset.store(NO_TIME, SeqCst);
            slot.prev_from.store(0, SeqCst);
            slot.prev_to.store(0, SeqCst);
            slot.head.store(0, SeqCst);
            slot.jumps.store(0, SeqCst);
            slot.map_seq.fetch_add(1, SeqCst);
            slot.state.store(SLOT_LIVE, SeqCst);
            self.bump_registry();
            return Ok(Publisher::new(self.clone(), SourceRef { slot: index, generation }, id));
        }
        Err(TapError::Full)
    }

    /// Frees the slots whose process is gone (a crashed host never released them). Returns how
    /// many. `claim` and `sources` do this themselves. Not for the audio thread.
    pub fn sweep(&self) -> usize {
        let mut freed = 0;
        // one look per process, not per slot: a host with a hundred strips is one process
        let mut seen: Vec<(u32, u64, bool)> = Vec::new();
        for index in 0..self.0.slots {
            let Some(slot) = self.slot(index) else { break };
            if slot.state.load(SeqCst) != SLOT_LIVE {
                continue;
            }
            let (pid, start) = (slot.owner_pid.load(SeqCst), slot.owner_start.load(SeqCst));
            let alive = match seen.iter().find(|s| (s.0, s.1) == (pid, start)) {
                Some(s) => s.2,
                None => {
                    let alive = sys::owner_alive(pid, start);
                    seen.push((pid, start, alive));
                    alive
                }
            };
            if alive {
                continue;
            }
            // only free it if it still belongs to that dead process
            if slot.state.compare_exchange(SLOT_LIVE, SLOT_CLAIMING, SeqCst, SeqCst).is_ok() {
                if slot.owner_pid.load(SeqCst) == pid && slot.owner_start.load(SeqCst) == start {
                    slot.generation.fetch_add(1, SeqCst);
                    slot.state.store(SLOT_FREE, SeqCst);
                    freed += 1;
                } else {
                    slot.state.store(SLOT_LIVE, SeqCst);
                }
            }
        }
        if freed > 0 {
            self.bump_registry();
        }
        freed
    }

    /// The live source with this id, if any. Lock-free and bounded, but meant for the editor or
    /// a timer; hand the result to the audio thread through a [`Target`].
    pub fn find(&self, id: InstanceId, tap: u32) -> Option<SourceRef> {
        if id.is_none() {
            return None;
        }
        (0..self.0.slots).find_map(|index| {
            let slot = self.slot(index)?;
            if slot.state.load(SeqCst) != SLOT_LIVE || slot.tap.load(SeqCst) != tap || slot.format.load(SeqCst) != FORMAT_MONO_F32 {
                return None;
            }
            let generation = slot.generation.load(SeqCst);
            let found = InstanceId::from_parts(slot.id_hi.load(SeqCst), slot.id_lo.load(SeqCst));
            // the slot may have changed hands while we looked
            (found == id
                && slot.state.load(SeqCst) == SLOT_LIVE
                && slot.generation.load(SeqCst) == generation
                && self.commit_ring(index).is_ok())
            .then_some(SourceRef { slot: index, generation })
        })
    }

    /// Every live source, for a source picker. Not for the audio thread.
    pub fn sources(&self) -> Vec<Source> {
        self.sweep();
        let now = sys::now_ms();
        (0..self.0.slots)
            .filter_map(|index| {
                let slot = self.slot(index)?;
                if slot.state.load(SeqCst) != SLOT_LIVE {
                    return None;
                }
                let generation = slot.generation.load(SeqCst);
                let pid = slot.owner_pid.load(SeqCst);
                let source = Source {
                    source: SourceRef { slot: index, generation },
                    id: InstanceId::from_parts(slot.id_hi.load(SeqCst), slot.id_lo.load(SeqCst)),
                    tap: slot.tap.load(SeqCst),
                    kind: slot.kind.load(SeqCst),
                    name: read_name(slot),
                    sample_rate: f32::from_bits(slot.sample_rate.load(SeqCst)),
                    pid,
                    same_process: pid == sys::own_pid(),
                    active: {
                        let last = slot.last_write_ms.load(SeqCst);
                        last != 0 && now.saturating_sub(last) <= 500
                    },
                };
                (slot.state.load(SeqCst) == SLOT_LIVE
                    && slot.generation.load(SeqCst) == generation
                    && self.commit_ring(index).is_ok())
                .then_some(source)
            })
            .collect()
    }
}

fn global() -> &'static Result<Taps, TapError> {
    static GLOBAL: std::sync::OnceLock<Result<Taps, TapError>> = std::sync::OnceLock::new();
    GLOBAL.get_or_init(|| Taps::open(GLOBAL_NAME))
}

/// Only the owner writes its name (one writer), under the slot's name seqlock.
pub(crate) fn write_name(slot: &SlotHeader, name: &str) {
    let mut end = name.len().min(NAME_BYTES - 1);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    let bytes = &name.as_bytes()[..end];
    slot.name_seq.fetch_add(1, SeqCst);
    for (i, cell) in slot.name.iter().enumerate() {
        cell.store(bytes.get(i).copied().unwrap_or(0), SeqCst);
    }
    slot.name_seq.fetch_add(1, SeqCst);
}

fn read_name(slot: &SlotHeader) -> String {
    let mut bytes = [0u8; NAME_BYTES];
    for _ in 0..16 {
        let before = slot.name_seq.load(SeqCst);
        for (b, cell) in bytes.iter_mut().zip(slot.name.iter()) {
            *b = cell.load(SeqCst);
        }
        if before & 1 == 0 && slot.name_seq.load(SeqCst) == before {
            break;
        }
    }
    let len = bytes.iter().position(|&b| b == 0).unwrap_or(NAME_BYTES);
    String::from_utf8_lossy(&bytes[..len]).into_owned()
}

/// The signal the probe's `ramp` command publishes and the tests check: a value that is
/// different for every timeline sample within about 22 seconds at 48 kHz, exact in an f32.
#[doc(hidden)]
pub fn test_signal(time: i64) -> f32 {
    time.rem_euclid(1 << 20) as f32
}
