//! Stream fingerprints: how the hub learns which plugins sit on the same channel.
//!
//! The host hands one plugin's output, unchanged, to the next plugin on the same channel. So the
//! input stream of plugin B is, sample for sample, the output stream of plugin A. Block edges are
//! not shared (nih-plug can split host blocks, Cohort works in its own chunk size), so the streams
//! are cut into chunks where the content says, not where the blocks end (content-defined chunking):
//!
//! - a gear rolling hash runs over the frames; bit k of it depends only on the last k + 1 frames, so
//!   its top 10 bits depend on the last 64 frames and nothing earlier;
//! - a chunk ends when it is at least [`MIN_CHUNK`] frames long and the top 10 bits of the rolling
//!   hash are zero (about one frame in 1024), or when it reaches [`MAX_CHUNK`] frames;
//! - each chunk gives a 64-bit hash of every channel's raw sample bits in frame order, its length,
//!   and whether it was silent.
//!
//! Two plugins fed the same stream cut at the same frames once their first shared content boundary
//! has passed, whatever slice sizes they are fed in. Cuts forced by the maximum length (long
//! silence, DC) can disagree until the next content boundary; silent chunks never count as evidence.
//! The exact algorithm, with its constants, is in docs/link.md; [`tests::test_vector`] pins it.
//!
//! Audio thread rules: [`Chunker::push`], [`Fingerprinter`] and [`FpRing::push`] never allocate,
//! lock or make a system call. The ring is single producer (one audio thread), single consumer (a
//! background thread), fixed size, and drops new entries when full.
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;

/// Samples with an absolute value at or below this (about -140 dBFS) count as silence.
pub const SILENCE: f32 = 1.0e-7;
const SILENCE_BITS: u32 = 0x33d6_bf95; // 1.0e-7f32.to_bits()
/// Shortest chunk (frames), except at a forced cut.
pub const MIN_CHUNK: u32 = 256;
/// Longest chunk (frames).
pub const MAX_CHUNK: u32 = 8192;
/// A content cut needs these bits of the rolling hash to be zero (the top 10).
pub const CUT_MASK: u64 = 0xffc0_0000_0000_0000;
const PRIME: u64 = 0x0000_0100_0000_01b3;
const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;

/// Flag bit: the chunk counts as evidence for the matcher: every sample finite, not every frame
/// the same, and some sample louder than [`SILENCE`]. (Silence, DC, NaN and infinity never link.)
pub const LOUD: u8 = 1;
/// Flag bit: the chunk belongs to the output stream (clear: input stream).
pub const OUTPUT: u8 = 2;
/// Flag bit: the chunk was cut at [`MAX_CHUNK`], not by its content.
pub const FORCED: u8 = 4;

const fn splitmix(state: u64) -> u64 {
    let mut z = state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// The gear table: entry i is splitmix64 of (i + 1) * 0x9e3779b97f4a7c15.
pub const GEAR: [u64; 256] = {
    let mut t = [0u64; 256];
    let mut i = 0;
    while i < 256 {
        t[i] = splitmix((i as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15));
        i += 1;
    }
    t
};

#[inline]
fn finish(h: u64) -> u64 {
    splitmix(h)
}

/// One finished chunk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chunk {
    pub hash: u64,
    pub len: u32,
    /// some sample louder than [`SILENCE`]
    pub loud: bool,
    pub forced: bool,
    /// loud, every sample finite and not every frame the same: the chunk can link two plugins
    pub evidence: bool,
}

/// Content-defined chunker for one stream (one plugin's input, or its output). Plain state, no
/// heap; feed it channel slices of any length.
#[derive(Clone, Debug)]
pub struct Chunker {
    gear: u64,
    hash: u64,
    len: u32,
    loud: bool,
    finite: bool,
    varies: bool,
    prev_x: u32,
    channels: usize,
}

impl Default for Chunker {
    fn default() -> Self {
        Chunker { gear: 0, hash: OFFSET, len: 0, loud: false, finite: true, varies: false, prev_x: 0, channels: 0 }
    }
}

impl Chunker {
    /// Forget the chunk in progress (after a gap in the stream). The rolling hash re-aligns by itself.
    pub fn restart(&mut self) {
        self.hash = OFFSET;
        self.len = 0;
        self.loud = false;
        self.finite = true;
        self.varies = false;
    }

    /// Feed the next frames: `channels[c][i]` is sample i of channel c. Uses as many frames as
    /// the shortest channel has. Calls `emit` for every chunk that ends inside these frames.
    #[inline]
    pub fn push<S: AsRef<[f32]>>(&mut self, channels: &[S], mut emit: impl FnMut(Chunk)) {
        if channels.is_empty() {
            return;
        }
        if channels.len() != self.channels {
            // a change of channel count is a new stream
            self.restart();
            self.channels = channels.len();
        }
        let frames = channels.iter().map(|c| c.as_ref().len()).min().unwrap_or(0);
        for i in 0..frames {
            let mut x = 0u32;
            for (c, ch) in channels.iter().enumerate() {
                let b = ch.as_ref()[i].to_bits();
                x ^= b.rotate_left((7 * c as u32) & 31);
                self.hash = (self.hash ^ b as u64).wrapping_mul(PRIME);
                self.loud |= (b & 0x7fff_ffff) > SILENCE_BITS;
                self.finite &= (b & 0x7f80_0000) != 0x7f80_0000;
            }
            // "not constant": some frame differs from the frame before it in the chunk
            self.varies |= self.len > 0 && x != self.prev_x;
            self.prev_x = x;
            let byte = (x ^ (x >> 8) ^ (x >> 16) ^ (x >> 24)) as u8;
            self.gear = (self.gear << 1).wrapping_add(GEAR[byte as usize]);
            self.len += 1;
            let content = self.len >= MIN_CHUNK && self.gear & CUT_MASK == 0;
            if content || self.len >= MAX_CHUNK {
                let h = finish(self.hash ^ ((self.len as u64) << 16) ^ self.channels as u64);
                let evidence = self.loud && self.finite && self.varies;
                emit(Chunk { hash: h, len: self.len, loud: self.loud, forced: !content, evidence });
                self.restart();
            }
        }
    }
}

/// One chunk as the hub sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    /// chunk number in its stream (wraps at 2^56)
    pub seq: u64,
    pub hash: u64,
    pub len: u32,
    /// [`LOUD`] | [`OUTPUT`] | [`FORCED`]
    pub flags: u8,
}

impl Entry {
    pub fn is_output(&self) -> bool {
        self.flags & OUTPUT != 0
    }
    pub fn is_loud(&self) -> bool {
        self.flags & LOUD != 0
    }
}

/// Capacity of a ring (chunks): about ten seconds of one stream between two drains.
pub const RING: usize = 1024;

/// Fixed-size single-producer single-consumer ring of chunks. Every field is an atomic, so there
/// is no unsafe code: the producer fills a slot and then publishes it by moving `head`.
pub struct FpRing {
    slots: Box<[[AtomicU64; 3]]>,
    head: AtomicUsize,
    tail: AtomicUsize,
    dropped: AtomicU64,
}

impl Default for FpRing {
    fn default() -> Self {
        Self::new()
    }
}

impl FpRing {
    /// Allocates the ring (call this off the audio thread).
    pub fn new() -> FpRing {
        FpRing {
            slots: (0..RING).map(|_| [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)]).collect(),
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            dropped: AtomicU64::new(0),
        }
    }

    /// Audio thread: record one chunk. Never blocks; drops the entry when the ring is full.
    #[inline]
    pub fn push(&self, e: Entry) {
        let h = self.head.load(Ordering::Relaxed);
        let t = self.tail.load(Ordering::Acquire);
        if h.wrapping_sub(t) >= RING {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let s = &self.slots[h % RING];
        s[0].store((e.seq & ((1 << 56) - 1)) << 8 | e.flags as u64, Ordering::Relaxed);
        s[1].store(e.hash, Ordering::Relaxed);
        s[2].store(e.len as u64, Ordering::Relaxed);
        self.head.store(h.wrapping_add(1), Ordering::Release);
    }

    /// Consumer: take everything recorded so far (oldest first), calling `f` for each entry.
    pub fn drain(&self, mut f: impl FnMut(Entry)) {
        let t = self.tail.load(Ordering::Relaxed);
        let h = self.head.load(Ordering::Acquire);
        let mut i = t;
        while i != h {
            let s = &self.slots[i % RING];
            let a = s[0].load(Ordering::Relaxed);
            f(Entry { seq: a >> 8, hash: s[1].load(Ordering::Relaxed), len: s[2].load(Ordering::Relaxed) as u32, flags: a as u8 });
            i = i.wrapping_add(1);
        }
        self.tail.store(h, Ordering::Release);
    }

    /// Entries dropped because the ring was full.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

/// The audio-thread side of one participant (a plugin instance, or a local node such as a Cohort
/// strip): two chunkers and the ring they write to. Owned by the audio side (`&mut self`).
pub struct Fingerprinter {
    input: Chunker,
    output: Chunker,
    in_seq: u64,
    out_seq: u64,
    active: bool,
    ring: Arc<FpRing>,
}

impl Fingerprinter {
    pub fn new(ring: Arc<FpRing>) -> Fingerprinter {
        Fingerprinter { input: Chunker::default(), output: Chunker::default(), in_seq: 0, out_seq: 0, active: false, ring }
    }

    pub fn ring(&self) -> &Arc<FpRing> {
        &self.ring
    }

    fn wake(&mut self) {
        if !self.active {
            self.input.restart();
            self.output.restart();
            self.active = true;
        }
    }

    /// Audio thread: the frames this participant received (call before processing in place).
    #[inline]
    pub fn input<S: AsRef<[f32]>>(&mut self, channels: &[S]) {
        self.wake();
        let (ring, seq) = (&self.ring, &mut self.in_seq);
        self.input.push(channels, |c| {
            ring.push(Entry { seq: *seq, hash: c.hash, len: c.len, flags: flags(c, 0) });
            *seq += 1;
        });
    }

    /// Audio thread: the frames this participant passed on.
    #[inline]
    pub fn output<S: AsRef<[f32]>>(&mut self, channels: &[S]) {
        self.wake();
        let (ring, seq) = (&self.ring, &mut self.out_seq);
        self.output.push(channels, |c| {
            ring.push(Entry { seq: *seq, hash: c.hash, len: c.len, flags: flags(c, OUTPUT) });
            *seq += 1;
        });
    }

    /// Audio thread: nothing is being fingerprinted this block (no hub). The next `input` /
    /// `output` starts fresh chunks, since the stream had a gap.
    #[inline]
    pub fn idle(&mut self) {
        self.active = false;
    }
}

fn flags(c: Chunk, stream: u8) -> u8 {
    stream | if c.evidence { LOUD } else { 0 } | if c.forced { FORCED } else { 0 }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A fixed pseudo-random stereo signal (xorshift32, seed 0x12345678, uniform in -0.5..0.5,
    /// right channel = the next draw). Also used by the docs' test vector.
    pub fn signal(frames: usize, seed: u32) -> [Vec<f32>; 2] {
        let mut s = seed;
        let mut next = || {
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            (s >> 8) as f32 / (1u32 << 24) as f32 - 0.5
        };
        let mut l = Vec::with_capacity(frames);
        let mut r = Vec::with_capacity(frames);
        for _ in 0..frames {
            l.push(next());
            r.push(next());
        }
        [l, r]
    }

    fn chunks_in_slices(sig: &[Vec<f32>; 2], from: usize, slice: usize) -> Vec<Chunk> {
        let mut c = Chunker::default();
        let mut out = Vec::new();
        let mut i = from;
        while i < sig[0].len() {
            let j = (i + slice).min(sig[0].len());
            c.push(&[&sig[0][i..j], &sig[1][i..j]], |k| out.push(k));
            i = j;
        }
        out
    }

    #[test]
    fn test_vector() {
        // docs/link.md lists these: the first chunks of signal(20000, 0x12345678)
        let sig = signal(20_000, 0x1234_5678);
        let got = chunks_in_slices(&sig, 0, 512);
        let first: Vec<(u32, String)> = got.iter().take(4).map(|c| (c.len, format!("{:016x}", c.hash))).collect();
        assert_eq!(GEAR[0], 0xe220_a839_7b1d_cdaf, "gear table");
        assert_eq!(first, test_vector_expected(), "chunk hashes changed: update docs/link.md only if the change is intended");
        assert!(got.iter().all(|c| c.loud && c.evidence));
    }

    pub fn test_vector_expected() -> Vec<(u32, String)> {
        [(4633, "688ab5153547a4a4"), (2494, "f82434ffc2965e8f"), (712, "edec07f515135a32"), (1460, "de126cfd8f56a876")]
            .iter()
            .map(|(l, h)| (*l, h.to_string()))
            .collect()
    }

    #[test]
    fn slice_size_does_not_matter() {
        let sig = signal(60_000, 99);
        let reference = chunks_in_slices(&sig, 0, 4096);
        assert!(reference.len() > 20, "{}", reference.len());
        let avg = reference.iter().map(|c| c.len as f64).sum::<f64>() / reference.len() as f64;
        assert!((600.0..2500.0).contains(&avg), "average chunk {avg}");
        for slice in [1, 7, 512, 4096, 1000, 333] {
            assert_eq!(chunks_in_slices(&sig, 0, slice), reference, "slice {slice}");
        }
    }

    #[test]
    fn a_listener_that_starts_mid_stream_lines_up() {
        // A's output is B's input; B only starts listening 12345 frames in, with other slice sizes
        let sig = signal(80_000, 7);
        let a = chunks_in_slices(&sig, 0, 512);
        let b = chunks_in_slices(&sig, 12_345, 160);
        // after B's first content boundary, every B chunk is also an A chunk, in order
        let a_set: std::collections::HashSet<u64> = a.iter().map(|c| c.hash).collect();
        let matched = b.iter().filter(|c| a_set.contains(&c.hash)).count();
        assert!(matched + 2 >= b.len(), "{matched} of {} matched", b.len());
        let tail_a: Vec<u64> = a.iter().rev().take(10).map(|c| c.hash).collect();
        let tail_b: Vec<u64> = b.iter().rev().take(10).map(|c| c.hash).collect();
        assert_eq!(tail_a, tail_b);
    }

    #[test]
    fn hash_sees_every_bit_and_channel_and_silence_is_flagged() {
        let sig = signal(20_000, 3);
        let base = chunks_in_slices(&sig, 0, 20_000);
        let mut flipped = sig.clone();
        flipped[1][10] = f32::from_bits(flipped[1][10].to_bits() ^ 1);
        assert_ne!(chunks_in_slices(&flipped, 0, 20_000)[0].hash, base[0].hash);
        let swapped = [sig[1].clone(), sig[0].clone()];
        assert_ne!(chunks_in_slices(&swapped, 0, 20_000)[0].hash, base[0].hash);
        // -0.0 and 0.0 are different bit patterns and hash differently (no normalisation)
        let z = [vec![0.0f32; 9000], vec![0.0f32; 9000]];
        let nz = [vec![-0.0f32; 9000], vec![0.0f32; 9000]];
        let cz = chunks_in_slices(&z, 0, 9000);
        let cnz = chunks_in_slices(&nz, 0, 9000);
        assert!(cz.iter().all(|c| !c.loud && !c.evidence) && cnz.iter().all(|c| !c.loud && !c.evidence));
        assert_ne!(cz[0].hash, cnz[0].hash);
        assert!(cz.iter().all(|c| c.len <= MAX_CHUNK));
        assert_eq!(SILENCE_BITS, SILENCE.to_bits());
    }

    #[test]
    fn dc_nan_and_infinity_are_never_evidence() {
        let n = 20_000;
        let dc = [vec![0.25f32; n], vec![0.25f32; n]];
        let nan = [vec![f32::NAN; n], vec![0.5f32; n]];
        let mut noisy_nan = signal(n, 4);
        noisy_nan[0][5000] = f32::NAN;
        let mut inf = signal(n, 6);
        inf[1][100] = f32::INFINITY;
        for (what, s) in [("dc", dc), ("nan", nan)] {
            let c = chunks_in_slices(&s, 0, 512);
            assert!(!c.is_empty() && c.iter().all(|c| c.loud && !c.evidence), "{what}: {c:?}");
        }
        let c = chunks_in_slices(&noisy_nan, 0, 512);
        assert_eq!(c.iter().filter(|c| !c.evidence).count(), 1, "only the chunk holding the NaN");
        let c = chunks_in_slices(&inf, 0, 512);
        assert!(!c[0].evidence && c[1..].iter().all(|c| c.evidence));
        // a square wave varies, so it is evidence (a constant is not)
        let sq: Vec<f32> = (0..n).map(|i| if (i / 50) % 2 == 0 { 0.5 } else { -0.5 }).collect();
        let c = chunks_in_slices(&[sq.clone(), sq], 0, 512);
        assert!(c.iter().all(|c| c.evidence));
    }

    #[test]
    fn ring_keeps_order_and_drops_when_full() {
        let r = FpRing::new();
        for i in 0..10u64 {
            r.push(Entry { seq: i, hash: i + 100, len: 300, flags: 3 });
        }
        let mut got = Vec::new();
        r.drain(|e| got.push(e));
        assert_eq!(got.len(), 10);
        assert_eq!(got[3], Entry { seq: 3, hash: 103, len: 300, flags: 3 });
        for i in 0..(RING as u64 + 5) {
            r.push(Entry { seq: i, hash: i, len: 1, flags: 0 });
        }
        assert_eq!(r.dropped(), 5);
        let mut n = 0;
        r.drain(|_| n += 1);
        assert_eq!(n, RING);
        r.drain(|_| panic!("empty"));
    }

    #[test]
    fn ring_is_safe_across_threads() {
        let r = Arc::new(FpRing::new());
        let p = r.clone();
        let t = std::thread::spawn(move || {
            for i in 0..200_000u64 {
                p.push(Entry { seq: i, hash: !i, len: i as u32, flags: 1 });
            }
        });
        let mut last = None;
        let mut count = 0u64;
        while !t.is_finished() || count + r.dropped() < 200_000 {
            r.drain(|e| {
                assert_eq!(e.hash, !e.seq);
                assert_eq!(e.len, e.seq as u32);
                if let Some(l) = last {
                    assert!(e.seq > l);
                }
                last = Some(e.seq);
                count += 1;
            });
        }
        t.join().unwrap();
        assert_eq!(count + r.dropped(), 200_000);
    }

    #[test]
    fn fingerprinter_marks_streams_and_restarts_after_a_gap() {
        let ring = Arc::new(FpRing::new());
        let mut f = Fingerprinter::new(ring.clone());
        let sig = signal(30_000, 5);
        for i in (0..30_000).step_by(500) {
            f.input(&[&sig[0][i..i + 500], &sig[1][i..i + 500]]);
            f.output(&[&sig[1][i..i + 500], &sig[0][i..i + 500]]);
        }
        let mut ins = 0;
        let mut outs = 0;
        ring.drain(|e| if e.is_output() { outs += 1 } else { ins += 1 });
        assert!(ins > 10 && outs > 10);
        f.idle();
        f.input(&[&sig[0][..10], &sig[1][..10]]);
        assert_eq!(f.input.len, 10, "a gap starts a fresh chunk");
    }
}
