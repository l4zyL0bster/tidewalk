//! The six descriptor record stores of the title's table fillers, as the heap
//! hooks need them: their places in the image, so that
//! `tidewalk_loader::heap_sites::sites` can hook them like the others.
//!
//! The donor kept these in the file of renderer port #2
//! (`TIDEWALK_PORT_DESCRIPTORS=1`), which patches the same stores to mark the
//! slots they write. That port is not here, and neither is its patcher: with
//! the heap hooks (`TIDEWALK_HEAP_HOOKS=1`) the same stores are hooked to
//! write through our view and note their slots instead, so only the table of
//! places comes over. What is said below of the stores is what `heap_sites`
//! relies on.
//!
//! Purpose: hooks the six record stores of the title's descriptor table fillers.
//! Rows hold the window's place, length and BLAKE3-64 (low eight bytes of its
//! BLAKE3-256, little-endian). Guard: the site is taken only when the mapped
//! bytes hash to the recorded digest; otherwise it is skipped and reported.

use crate::heap_sites::Tls;

/// One record store to hook. Purpose: hook target; applied only when its window digest matches.
pub struct Site {
    pub window: usize,
    pub store: usize,
    pub store_len: u8,
    pub len: u16,
    pub digest: u64,
    pub tls: &'static [Tls],
}

/// Purpose: the six stores for the known build; applied only when each digest matches.
#[rustfmt::skip]
pub const SITES: [Site; 6] = [
    // Purpose: graphics fill store 1; applied only when its window digest matches.
    Site { window: 0x4d9f04f, store: 10, store_len: 5, len: 21, digest: 0x24aaddbb91f5d641, tls: &[] },
    // Purpose: graphics fill store 2; applied only when its window digest matches.
    Site { window: 0x4d9f10d, store: 10, store_len: 5, len: 22, digest: 0x01c469e424969744, tls: &[] },
    // Purpose: graphics fill store 3; applied only when its window digest matches.
    Site { window: 0x4d9f19c, store: 12, store_len: 6, len: 26, digest: 0x5d1242630e29f130, tls: &[] },
    // Purpose: compute fill store 1; applied only when its window digest matches.
    Site { window: 0x4eec95d, store: 11, store_len: 6, len: 23, digest: 0x4873c890f037004c, tls: &[] },
    // Purpose: compute fill store 2; applied only when its window digest matches.
    Site { window: 0x4eeca08, store: 10, store_len: 6, len: 22, digest: 0xdafe62094030da4e, tls: &[] },
    // Purpose: compute fill store 3; applied only when its window digest matches.
    Site { window: 0x4eeca82, store: 11, store_len: 6, len: 24, digest: 0xccfe4b9b6cb8f5b1, tls: &[] },
];
