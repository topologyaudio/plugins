//! The listening side.
use crate::layout::*;
use crate::publisher::WRITE_CHUNK;
use crate::{sys, InstanceId, Taps, SourceRef};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::*};

/// A read is split into pieces of at most this many frames.
const READ_CHUNK: usize = 4096;
/// Timeline-aligned reads are served while the source wrote within this long. Longer than any
/// gap a host leaves while it renders tracks ahead; short enough that a source that stopped
/// publishing does not come back as a ghost when the song loops.
const ALIGNED_STALE_MS: u64 = 1000;
/// Without a timeline the newest samples are only "now" if the source is writing right now.
const LATEST_STALE_MS: u64 = 250;
/// Without a timeline a run of reads is continuous (every sample once, in order) while the reader
/// stays within this many frames of the write position; otherwise it jumps to the newest samples.
/// The first such read after an aligned one, or after a change of source, starts at the newest.
const LATEST_SLACK: u64 = 8192;

const NO_SOURCE: u64 = u64::MAX;

/// What a read delivered. Anything after `Latest` means the buffer was zeroed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Read {
    /// Exactly the samples of the requested timeline position.
    Aligned,
    /// The source is live but those samples were not there (no timeline on one side, or this
    /// reader runs ahead of the source, see [`Reader::shortfall`]): the newest samples instead.
    Latest,
    /// The source is registered but is not writing (bypassed, muted by the host, stopped).
    Stale,
    /// The source runs at another sample rate.
    RateMismatch,
    /// No source, or it is gone.
    Gone,
}
impl Read {
    /// The buffer holds audio from the source.
    pub fn is_live(self) -> bool {
        self <= Read::Latest
    }
}

/// Reads one source. Lives on the audio thread.
pub struct Reader {
    taps: Taps,
    source: Option<SourceRef>,
    rate_bits: u32,
    read_pos: u64,
    /// The next "newest samples" read starts at the newest samples (after an aligned read or a
    /// change of source) and does not carry on from `read_pos`.
    resync: bool,
    shortfall: u32,
}

impl Reader {
    /// `sample_rate` is the rate of the plugin that listens.
    pub fn new(taps: &Taps, sample_rate: f32) -> Self {
        Self { taps: taps.clone(), source: None, rate_bits: sample_rate.to_bits(), read_pos: 0, resync: true, shortfall: 0 }
    }
    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        self.rate_bits = sample_rate.to_bits();
    }
    pub fn source(&self) -> Option<SourceRef> {
        self.source
    }
    /// Audio-thread safe.
    pub fn set_source(&mut self, source: Option<SourceRef>) {
        if source != self.source {
            self.source = source;
            self.read_pos = 0;
            self.resync = true;
            self.shortfall = 0;
        }
    }
    /// Takes over what a [`Target`] currently points at. Call at the top of `process`.
    pub fn follow(&mut self, target: &Target) {
        self.set_source(target.current());
    }

    /// After a `Latest` read with a timeline on both sides: how many frames this reader was ahead
    /// of the source, i.e. how much more lookahead (or host delay) an aligned read would have
    /// needed. 0 when unknown or not short.
    pub fn shortfall(&self) -> u32 {
        self.shortfall
    }

    /// The timeline position just past the newest sample the source has written, if it has a
    /// timeline. Audio-thread safe; for meters and tests.
    pub fn available_until(&self) -> Option<i64> {
        let slot = self.live_slot()?;
        let head = slot.head.load(Acquire);
        let maps = read_maps(slot)?;
        (maps.cur_offset != NO_TIME && head >= maps.cur_from).then(|| maps.cur_offset.wrapping_add(head as i64))
    }

    /// How many times the source's timeline has jumped since it was claimed (loops, seeks, starts, stops).
    /// Audio-thread safe; for diagnostics.
    pub fn source_jumps(&self) -> u64 {
        self.live_slot().map_or(0, |slot| slot.jumps.load(Relaxed))
    }

    fn live_slot(&self) -> Option<&SlotHeader> {
        live_slot(&self.taps, self.source?)
    }

    /// Fills `dst` with the source's audio for the timeline position `time` (the position of
    /// `dst[0]`, already moved back by the caller's own lookahead; `NO_TIME` when the transport
    /// is stopped or the host gives no position). Audio-thread safe.
    ///
    /// Returns the weakest result over the block, see [`Read`].
    pub fn read(&mut self, dst: &mut [f32], time: i64) -> Read {
        if dst.len() <= READ_CHUNK {
            return self.read_chunk(dst, time);
        }
        let mut worst = Read::Aligned;
        let mut at = time;
        for chunk in dst.chunks_mut(READ_CHUNK) {
            worst = worst.max(self.read_chunk(chunk, at));
            if at != NO_TIME {
                at = at.wrapping_add(chunk.len() as i64);
            }
        }
        worst
    }

    /// How many frames short the source is of a read of `need` frames at `time` (0 = the samples are there,
    /// or there is no saying: no timeline on one side, another mapping, no source). Audio-thread safe.
    pub fn ahead_by(&self, time: i64, need: usize) -> u32 {
        let Some(slot) = self.live_slot() else { return 0 };
        if time == NO_TIME {
            return 0;
        }
        let head = slot.head.load(Acquire);
        match aligned_index(slot, head, need as u64, time, self.taps.ring_frames()) {
            Ok(_) => 0,
            Err(frames) => frames,
        }
    }

    /// As [`Reader::read`], for offline renders only: when the source has not got as far as this read yet,
    /// waits for it, at most `max_wait`. A host that renders tracks in turns of many blocks (REAPER does)
    /// otherwise makes the key late by however far this track happens to be ahead. **Blocks: never call it
    /// when the host processes in real time.** Returns the read and whether the wait ran out.
    pub fn read_waiting(&mut self, dst: &mut [f32], time: i64, max_wait: std::time::Duration) -> (Read, bool) {
        let mut timed_out = false;
        if self.ahead_by(time, dst.len()) > 0 {
            let started = std::time::Instant::now();
            while self.ahead_by(time, dst.len()) > 0 {
                if started.elapsed() >= max_wait {
                    timed_out = true;
                    break;
                }
                std::thread::yield_now();
            }
        }
        (self.read(dst, time), timed_out)
    }

    fn read_chunk(&mut self, dst: &mut [f32], time: i64) -> Read {
        self.shortfall = 0;
        let result = self.try_read(dst, time);
        if !result.is_live() {
            dst.fill(0.0);
        }
        result
    }

    fn try_read(&mut self, dst: &mut [f32], time: i64) -> Read {
        // borrow the segment and the reader's own position separately
        let Reader { taps, source, rate_bits, read_pos, resync, shortfall } = self;
        let Some(source) = *source else { return Read::Gone };
        let (Some(slot), Some(ring)) = (live_slot(taps, source), taps.ring(source.slot)) else { return Read::Gone };
        if slot.sample_rate.load(Relaxed) != *rate_bits {
            return Read::RateMismatch;
        }
        let last_write = slot.last_write_ms.load(Relaxed);
        let age = if last_write == 0 { u64::MAX } else { sys::now_ms().saturating_sub(last_write) };
        let ring_frames = taps.ring_frames();
        let mask = ring.len() - 1;
        let need = dst.len() as u64;
        // the head first: the mappings read after it are then valid for everything below it
        let head = slot.head.load(Acquire);
        let still_ours = |slot: &SlotHeader| slot.state.load(Acquire) == SLOT_LIVE && slot.generation.load(Acquire) == source.generation;

        if time != NO_TIME && age <= ALIGNED_STALE_MS {
            match aligned_index(slot, head, need, time, ring_frames) {
                Ok(index) => {
                    for (i, d) in dst.iter_mut().enumerate() {
                        *d = f32::from_bits(ring[(index.wrapping_add(i as u64) as usize) & mask].load(Relaxed));
                    }
                    // the writer must not have come round to these samples while we copied
                    let after = slot.head.load(Acquire);
                    if after.wrapping_sub(index) <= ring_frames - WRITE_CHUNK as u64 {
                        if !still_ours(slot) {
                            return Read::Gone;
                        }
                        *read_pos = index.wrapping_add(need);
                        *resync = true;
                        return Read::Aligned;
                    }
                }
                Err(frames) => *shortfall = frames,
            }
        }

        // the newest samples
        if age > LATEST_STALE_MS || head < need {
            return Read::Stale;
        }
        let available = head.wrapping_sub(*read_pos);
        if *resync || *read_pos > head || available < need || available > need + LATEST_SLACK {
            *read_pos = head - need;
            *resync = false;
        }
        for (i, d) in dst.iter_mut().enumerate() {
            *d = f32::from_bits(ring[(read_pos.wrapping_add(i as u64) as usize) & mask].load(Relaxed));
        }
        *read_pos = read_pos.wrapping_add(need);
        if !still_ours(slot) {
            return Read::Gone;
        }
        Read::Latest
    }
}

fn live_slot(taps: &Taps, source: SourceRef) -> Option<&SlotHeader> {
    let slot = taps.slot(source.slot)?;
    (slot.state.load(Acquire) == SLOT_LIVE && slot.generation.load(Acquire) == source.generation).then_some(slot)
}

struct Maps {
    cur_offset: i64,
    cur_from: u64,
    prev_offset: i64,
    prev_from: u64,
    prev_to: u64,
}

/// The two timeline mappings, read consistently; `None` while the writer keeps changing them.
fn read_maps(slot: &SlotHeader) -> Option<Maps> {
    for _ in 0..4 {
        let before = slot.map_seq.load(SeqCst);
        if before & 1 != 0 {
            std::hint::spin_loop();
            continue;
        }
        let maps = Maps {
            cur_offset: slot.cur_offset.load(SeqCst),
            cur_from: slot.cur_from.load(SeqCst),
            prev_offset: slot.prev_offset.load(SeqCst),
            prev_from: slot.prev_from.load(SeqCst),
            prev_to: slot.prev_to.load(SeqCst),
        };
        if slot.map_seq.load(SeqCst) == before {
            return Some(maps);
        }
    }
    None
}

/// The ring index of timeline sample `time`, when the `need` frames from there are in the ring.
/// Otherwise the number of frames the reader is ahead of the source (0 when that is unknown).
fn aligned_index(slot: &SlotHeader, head: u64, need: u64, time: i64, ring_frames: u64) -> Result<u64, u32> {
    let Some(maps) = read_maps(slot) else { return Err(0) };
    // never closer to the wrap than two writer chunks
    let reach = ring_frames - 2 * WRITE_CHUNK as u64;
    let mut shortfall = 0u32;
    // `head` was read before the mappings, so it may be older than a jump that happened in
    // between: the current mapping then starts above it and the previous one applies.
    if maps.cur_offset != NO_TIME && head >= maps.cur_from {
        let index = time.wrapping_sub(maps.cur_offset);
        if index >= 0 && index as u64 >= maps.cur_from {
            let index = index as u64;
            match index.checked_add(need) {
                Some(end) if end <= head => {
                    return if head - index <= reach { Ok(index) } else { Err(0) };
                }
                Some(end) => shortfall = (end - head).min(u32::MAX as u64) as u32,
                None => {}
            }
        }
    }
    if maps.prev_offset != NO_TIME {
        let index = time.wrapping_sub(maps.prev_offset);
        let to = maps.prev_to.min(head);
        if index >= 0 && index as u64 >= maps.prev_from {
            let index = index as u64;
            if index.checked_add(need).is_some_and(|end| end <= to) && head - index <= reach {
                return Ok(index);
            }
        }
    }
    Err(shortfall)
}

/// "Which source does this plugin listen to", shared between the editor (or a timer) and the
/// audio thread. Keep it in an `Arc` next to the plugin's parameters.
///
/// The editor calls [`Target::set`] when the user picks a source; a timer or the editor calls
/// [`Target::refresh`] now and then (a few times a second is plenty), which is what notices a
/// source that appears after this plugin loaded or that came back under a new slot. The audio
/// thread calls [`Reader::follow`].
pub struct Target {
    id_hi: AtomicU64,
    id_lo: AtomicU64,
    tap: AtomicU32,
    resolved: AtomicU64,
}
impl Default for Target {
    fn default() -> Self {
        Self { id_hi: AtomicU64::new(0), id_lo: AtomicU64::new(0), tap: AtomicU32::new(crate::TAP_IN), resolved: AtomicU64::new(NO_SOURCE) }
    }
}
impl Target {
    pub fn new() -> Self {
        Self::default()
    }
    /// The wanted source (`InstanceId::NONE` for none) and which of its taps. Call
    /// [`Target::refresh`] afterwards.
    pub fn set(&self, id: InstanceId, tap: u32) {
        self.tap.store(tap, SeqCst);
        self.id_hi.store((id.0 >> 64) as u64, SeqCst);
        self.id_lo.store(id.0 as u64, SeqCst);
        self.resolved.store(NO_SOURCE, SeqCst);
    }
    pub fn id(&self) -> InstanceId {
        InstanceId(((self.id_hi.load(SeqCst) as u128) << 64) | self.id_lo.load(SeqCst) as u128)
    }
    pub fn tap(&self) -> u32 {
        self.tap.load(SeqCst)
    }
    /// Looks the wanted source up again. Returns whether it is there. Not for the audio thread.
    pub fn refresh(&self, taps: &Taps) -> bool {
        let (id, tap) = (self.id(), self.tap());
        let found = taps.find(id, tap);
        // the user may have picked another source while we looked
        if (self.id(), self.tap()) == (id, tap) {
            self.resolved.store(found.map_or(NO_SOURCE, SourceRef::to_bits), SeqCst);
        }
        found.is_some()
    }
    /// Audio-thread safe.
    pub fn current(&self) -> Option<SourceRef> {
        match self.resolved.load(Relaxed) {
            NO_SOURCE => None,
            bits => Some(SourceRef::from_bits(bits)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{kind, Config, Describe, InstanceId, TAP_IN};

    /// Another process can write anything into the stream fields. Whatever is there, a read
    /// must come back (no panic, no overflow in a debug build) with finite-length work.
    #[test]
    fn wild_values_in_the_shared_fields_cannot_break_a_read() {
        let taps = Taps::private(Config { slots: 2, ring_frames: 1 << 13 }).unwrap();
        let publisher = taps
            .claim(&Describe { id: InstanceId::random(), tap: TAP_IN, kind: kind(b"TEST"), name: "x", sample_rate: 48000.0 })
            .unwrap();
        let slot = taps.slot(publisher.source().slot).unwrap();
        let mut reader = Reader::new(&taps, 48000.0);
        reader.set_source(Some(publisher.source()));
        let mut seed = 0x1234_5678_9abc_def0u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            // mostly extreme values, sometimes small ones
            match seed % 7 {
                0 => 0,
                1 => u64::MAX,
                2 => i64::MAX as u64,
                3 => i64::MIN as u64,
                4 => seed % 20_000,
                5 => u64::MAX - seed % 20_000,
                _ => seed,
            }
        };
        let mut dst = [0.0f32; 700];
        for _ in 0..200_000 {
            slot.head.store(next(), SeqCst);
            slot.cur_offset.store(next() as i64, SeqCst);
            slot.cur_from.store(next(), SeqCst);
            slot.prev_offset.store(next() as i64, SeqCst);
            slot.prev_from.store(next(), SeqCst);
            slot.prev_to.store(next(), SeqCst);
            slot.last_write_ms.store(if next() % 3 == 0 { next() } else { sys::now_ms() }, SeqCst);
            let n = (next() % 700) as usize;
            let time = if next() % 5 == 0 { NO_TIME } else { next() as i64 };
            let result = reader.read(&mut dst[..n], time);
            let _ = (reader.available_until(), reader.shortfall());
            if !result.is_live() {
                assert!(dst[..n].iter().all(|v| *v == 0.0));
            }
        }
    }
}
