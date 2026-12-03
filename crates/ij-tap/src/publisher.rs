//! The writing side: one plugin instance, one slot, one ring.
use crate::layout::*;
use crate::{sys, write_name, InstanceId, Taps, SourceRef};
use std::sync::atomic::Ordering::*;

/// The writer publishes in pieces of at most this many frames, so a reader always knows how
/// close to the write position it may read.
pub(crate) const WRITE_CHUNK: usize = 1024;
/// A host position that moves by this many frames less or more than the block length is taken
/// as rounding, not as a jump.
const JITTER_FRAMES: i64 = 2;

/// A claimed slot. Dropping it releases the slot (not on the audio thread: keep the publisher
/// in the plugin and let the plugin's own teardown drop it).
pub struct Publisher {
    taps: Taps,
    source: SourceRef,
    id: InstanceId,
    // the writer's own copy of what it last stored (it is the only writer)
    head: u64,
    cur_offset: i64,
    cur_from: u64,
}

impl Publisher {
    pub(crate) fn new(taps: Taps, source: SourceRef, id: InstanceId) -> Self {
        Self { taps, source, id, head: 0, cur_offset: NO_TIME, cur_from: 0 }
    }

    /// The id this instance is published under. Save it in the plugin state.
    pub fn id(&self) -> InstanceId {
        self.id
    }
    pub fn source(&self) -> SourceRef {
        self.source
    }

    /// Publishes one block. `time` is the host timeline position, in samples, of `mono[0]` while
    /// the transport is playing, and `NO_TIME` otherwise (stopped, or the host gives none).
    /// Audio-thread safe.
    pub fn write(&mut self, mono: &[f32], time: i64) {
        self.write_with(mono.len(), time, |i| mono[i]);
    }

    /// As [`Publisher::write`] for a stereo block: publishes the mid signal, (L + R) / 2.
    pub fn write_stereo(&mut self, left: &[f32], right: &[f32], time: i64) {
        let n = left.len().min(right.len());
        self.write_with(n, time, |i| 0.5 * (left[i] + right[i]));
    }

    fn write_with(&mut self, n: usize, time: i64, sample: impl Fn(usize) -> f32) {
        let (Some(slot), Some(ring)) = (self.taps.slot(self.source.slot), self.taps.ring(self.source.slot)) else { return };
        let mask = ring.len() - 1;

        // where this block sits on the timeline: has the transport jumped (loop, seek, start, stop)?
        let offset = if time == NO_TIME { NO_TIME } else { time.wrapping_sub(self.head as i64) };
        let continuous = match (offset, self.cur_offset) {
            (NO_TIME, NO_TIME) => true,
            (NO_TIME, _) | (_, NO_TIME) => false,
            (new, old) => new.wrapping_sub(old).unsigned_abs() <= JITTER_FRAMES as u64,
        };
        if !continuous {
            slot.map_seq.fetch_add(1, SeqCst); // odd: readers wait
            slot.prev_offset.store(self.cur_offset, SeqCst);
            slot.prev_from.store(self.cur_from, SeqCst);
            slot.prev_to.store(self.head, SeqCst);
            slot.cur_offset.store(offset, SeqCst);
            slot.cur_from.store(self.head, SeqCst);
            slot.map_seq.fetch_add(1, SeqCst);
            slot.jumps.fetch_add(1, Relaxed);
            self.cur_offset = offset;
            self.cur_from = self.head;
        }

        let mut done = 0;
        while done < n {
            let count = (n - done).min(WRITE_CHUNK);
            for i in 0..count {
                let index = (self.head.wrapping_add(i as u64) as usize) & mask;
                ring[index].store(sample(done + i).to_bits(), Relaxed);
            }
            self.head = self.head.wrapping_add(count as u64);
            slot.head.store(self.head, Release); // publishes the samples above
            done += count;
        }
        slot.last_write_ms.store(sys::now_ms(), Relaxed);
    }

    /// Changes the name shown in source lists. Not for the audio thread.
    pub fn set_name(&self, name: &str) {
        if let Some(slot) = self.taps.slot(self.source.slot) {
            write_name(slot, name);
            self.taps.bump_registry();
        }
    }

    /// Call when the host changes the sample rate. Not for the audio thread.
    pub fn set_sample_rate(&self, sample_rate: f32) {
        if let Some(slot) = self.taps.slot(self.source.slot) {
            slot.sample_rate.store(sample_rate.to_bits(), SeqCst);
        }
    }
}

impl Drop for Publisher {
    fn drop(&mut self) {
        let Some(slot) = self.taps.slot(self.source.slot) else { return };
        // release only what is still ours
        if slot.generation.load(SeqCst) == self.source.generation
            && slot.owner_pid.load(SeqCst) == sys::own_pid()
            && slot.state.compare_exchange(SLOT_LIVE, SLOT_CLAIMING, SeqCst, SeqCst).is_ok()
        {
            slot.generation.fetch_add(1, SeqCst);
            slot.state.store(SLOT_FREE, SeqCst);
            self.taps.bump_registry();
        }
    }
}
