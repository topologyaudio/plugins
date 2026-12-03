//! The bytes of the shared segment. This is a contract between every IronJaw plugin build that
//! is loaded at the same time, old and new, so:
//!
//! * a field never moves and never changes meaning;
//! * new fields go into the reserved space and are announced by a higher `LAYOUT_MINOR`
//!   (readers treat a zero in a field they know as "not provided");
//! * anything else is a new `LAYOUT_MAJOR`, which also changes the segment's name, so two majors
//!   never meet in one segment.
//!
//! Nothing in the segment is a pointer: every process maps it at a different address. Every
//! field is an atomic, so reading while another process writes is defined behaviour.
//!
//! ```text
//! [ Header, HEADER_BYTES ][ slot_count x SlotHeader, slot_header_bytes each ] ...padding...
//! [ at rings_offset: slot_count rings, each ring_frames x f32 bits ]
//! ```
//!
//! The segment is reserved address space. The header and the slot table are committed by every
//! process that opens it; a ring is committed when its slot is first claimed and by every process
//! before it reads that ring (committing twice is harmless, and memory is never given back while
//! the segment lives). So an unused slot costs 256 bytes, not a ring.
use std::sync::atomic::{AtomicI64, AtomicU32, AtomicU64, AtomicU8};

pub const MAGIC: u64 = u64::from_le_bytes(*b"IJTAPS\0\0");
pub const LAYOUT_MAJOR: u32 = 1;
pub const LAYOUT_MINOR: u32 = 0;

pub const HEADER_BYTES: usize = 4096;
pub const SLOT_HEADER_BYTES: usize = 256;
pub const NAME_BYTES: usize = 64;
/// Rings start on a multiple of this (the Windows allocation granularity; a multiple of any page size).
pub const RING_ALIGN: usize = 65536;

/// "No timeline": the transport is stopped or the host gives no position.
pub const NO_TIME: i64 = i64::MIN;

// Header::init
pub const INIT_NEW: u32 = 0;
pub const INIT_WRITING: u32 = 1;
pub const INIT_READY: u32 = 2;

// SlotHeader::state
pub const SLOT_FREE: u32 = 0;
pub const SLOT_CLAIMING: u32 = 1;
pub const SLOT_LIVE: u32 = 2;

// SlotHeader::format
/// One f32 sample (as bits) per ring cell.
pub const FORMAT_MONO_F32: u32 = 0;

#[repr(C)]
pub struct Header {
    pub magic: AtomicU64,
    pub init: AtomicU32,
    pub major: AtomicU32,
    pub minor: AtomicU32,
    pub header_bytes: AtomicU32,
    pub slot_header_bytes: AtomicU32,
    pub slot_count: AtomicU32,
    /// Frames per ring, a power of two.
    pub ring_frames: AtomicU32,
    pub creator_pid: AtomicU32,
    pub total_bytes: AtomicU64,
    pub created_ms: AtomicU64,
    /// Goes up on every claim, release and rename: a cheap "did the source list change?".
    pub registry_seq: AtomicU32,
    pub _pad: AtomicU32,
    /// Byte offset of ring 0, a multiple of `RING_ALIGN`.
    pub rings_offset: AtomicU64,
}

#[repr(C)]
pub struct SlotHeader {
    // ---- identity: written by the owner, never from its audio thread ---------------------
    pub state: AtomicU32,
    /// Goes up every time the slot gets a new owner. A reader holds (slot, generation).
    pub generation: AtomicU32,
    pub owner_pid: AtomicU32,
    /// Four-character product code, see `kind()`.
    pub kind: AtomicU32,
    pub id_hi: AtomicU64,
    pub id_lo: AtomicU64,
    /// f32 bits.
    pub sample_rate: AtomicU32,
    /// Seqlock over `name` (odd while it is being written).
    pub name_seq: AtomicU32,
    /// UTF-8, zero padded.
    pub name: [AtomicU8; NAME_BYTES],
    pub claimed_ms: AtomicU64,
    /// Creation time of the owning process, so a recycled process id is not mistaken for it.
    pub owner_start: AtomicU64,
    /// Which of the instance's signals this is: a four-character code such as `in  ` or `out `.
    pub tap: AtomicU32,
    /// What the ring holds, see `FORMAT_*`.
    pub format: AtomicU32,

    // ---- stream: written by the owner's audio thread (byte 128 onward) -------------------
    /// Frames written since the claim. Ring index i lives at `i & (ring_frames - 1)`.
    pub head: AtomicU64,
    /// Seqlock over the two timeline mappings below (odd while they change).
    pub map_seq: AtomicU32,
    pub _pad: AtomicU32,
    /// Current mapping: timeline sample t sits at ring index `t - cur_offset`, for indexes in
    /// `cur_from .. head`. `NO_TIME` when the owner has no timeline.
    pub cur_offset: AtomicI64,
    pub cur_from: AtomicU64,
    /// The mapping before the last jump (loop, seek, stop), for indexes in `prev_from .. prev_to`:
    /// a reader that has not reached the jump yet still finds its samples.
    pub prev_offset: AtomicI64,
    pub prev_from: AtomicU64,
    pub prev_to: AtomicU64,
    /// Machine-wide millisecond clock at the last write (see `clock::now_ms`).
    pub last_write_ms: AtomicU64,
    /// How many times the timeline mapping has changed since the claim (loops, seeks, starts and stops; a host
    /// whose positions do not advance with the audio shows up here as a count that keeps climbing).
    pub jumps: AtomicU64,
    pub _reserved1: [AtomicU64; 7],
}

const _: () = assert!(std::mem::size_of::<Header>() == 72);
const _: () = assert!(std::mem::size_of::<Header>() <= HEADER_BYTES);
const _: () = assert!(std::mem::size_of::<SlotHeader>() == SLOT_HEADER_BYTES);
const _: () = assert!(std::mem::offset_of!(SlotHeader, head) == 128);
const _: () = assert!(std::mem::align_of::<SlotHeader>() == 8);
