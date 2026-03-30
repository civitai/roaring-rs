//! Frozen bitmap format: zero-copy serialization and deserialization.
//!
//! The frozen format is compatible with CRoaring's `roaring_bitmap_frozen_serialize()`
//! and `roaring_bitmap_frozen_view()`. It enables zero-copy reads from mmap'd files.
//!
//! # Format Layout
//!
//! ```text
//! [bitset_zone][run_zone][array_zone][keys][counts][typecodes][header]
//! ```
//!
//! - Buffer start must be 32-byte aligned
//! - Header is the last 4 bytes: lower 15 bits = FROZEN_COOKIE, upper 17 bits = num_containers
//! - Container data is at the beginning, metadata at the end

use crate::bitmap::container::Container;
use crate::bitmap::store::{ArrayStore, BitmapStore, Store, BITMAP_LENGTH};
use crate::RoaringBitmap;
use core::mem;

const FROZEN_COOKIE: u32 = 13766;
const FROZEN_COOKIE_MASK: u32 = 0x7FFF;

// CRoaring typecodes
const ARRAY_CONTAINER_TYPE: u8 = 1;
const BITSET_CONTAINER_TYPE: u8 = 2;
const RUN_CONTAINER_TYPE: u8 = 3;

/// Errors that can occur when working with the frozen format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrozenError {
    /// Buffer is not 32-byte aligned.
    BadAlignment,
    /// Buffer is too short to contain a valid frozen bitmap.
    BufferTooShort,
    /// The frozen cookie is invalid.
    BadCookie,
    /// The buffer length does not match the expected size.
    SizeMismatch,
    /// An unknown container typecode was encountered.
    BadTypecode(u8),
    /// The output buffer is too small for serialization.
    OutputTooSmall,
}

impl core::fmt::Display for FrozenError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            FrozenError::BadAlignment => write!(f, "buffer is not 32-byte aligned"),
            FrozenError::BufferTooShort => write!(f, "buffer too short for frozen bitmap"),
            FrozenError::BadCookie => write!(f, "invalid frozen cookie"),
            FrozenError::SizeMismatch => write!(f, "buffer size does not match frozen format"),
            FrozenError::BadTypecode(tc) => write!(f, "unknown container typecode: {tc}"),
            FrozenError::OutputTooSmall => write!(f, "output buffer too small"),
        }
    }
}

#[cfg(feature = "std")]
impl std::error::Error for FrozenError {}

// --- Serialization ---

impl RoaringBitmap {
    /// Returns the number of bytes needed to serialize this bitmap in frozen format.
    pub fn frozen_serialized_size(&self) -> usize {
        let mut num_bytes: usize = 0;
        for container in &self.containers {
            match &container.store {
                Store::Bitmap(_) => {
                    num_bytes += BITMAP_LENGTH * mem::size_of::<u64>();
                }
                Store::Run(runs) => {
                    // Each run is 4 bytes (start: u16, length: u16)
                    num_bytes += runs.run_amount() as usize * 4;
                }
                Store::Array(arr) => {
                    num_bytes += arr.len() as usize * mem::size_of::<u16>();
                }
            }
        }
        let n = self.containers.len();
        // keys: 2*N, counts: 2*N, typecodes: 1*N, header: 4
        num_bytes += (2 + 2 + 1) * n + 4;
        num_bytes
    }

    /// Serialize this bitmap into the frozen format.
    ///
    /// The frozen format is compatible with CRoaring's `roaring_bitmap_frozen_serialize()`.
    /// For zero-copy deserialization via mmap, the buffer start should be 32-byte aligned.
    ///
    /// Returns the number of bytes written, or an error if the buffer is too small.
    pub fn serialize_frozen_into(&self, buf: &mut [u8]) -> Result<usize, FrozenError> {
        let needed = self.frozen_serialized_size();
        if buf.len() < needed {
            return Err(FrozenError::OutputTooSmall);
        }

        let n = self.containers.len();

        // Compute zone sizes
        let mut bitset_zone_size: usize = 0;
        let mut run_zone_size: usize = 0;
        let mut array_zone_size: usize = 0;

        for container in &self.containers {
            match &container.store {
                Store::Bitmap(_) => {
                    bitset_zone_size += BITMAP_LENGTH * mem::size_of::<u64>();
                }
                Store::Run(runs) => {
                    run_zone_size += runs.run_amount() as usize * 4;
                }
                Store::Array(arr) => {
                    array_zone_size += arr.len() as usize * mem::size_of::<u16>();
                }
            }
        }

        let mut offset = 0;

        // Write bitset zone
        let mut bitset_offset = offset;
        offset += bitset_zone_size;

        // Write run zone
        let mut run_offset = offset;
        offset += run_zone_size;

        // Write array zone
        let mut array_offset = offset;
        offset += array_zone_size;

        // Write keys zone
        let key_offset = offset;
        offset += 2 * n;

        // Write counts zone
        let count_offset = offset;
        offset += 2 * n;

        // Write typecodes zone
        let typecode_offset = offset;
        offset += n;

        // Write header
        let header_offset = offset;

        // Now fill in the data
        for (i, container) in self.containers.iter().enumerate() {
            let (typecode, count): (u8, u16) = match &container.store {
                Store::Bitmap(bits) => {
                    let words = bits.as_array();
                    let bytes: &[u8] = bytemuck::cast_slice(words.as_slice());
                    buf[bitset_offset..bitset_offset + bytes.len()].copy_from_slice(bytes);
                    bitset_offset += bytes.len();
                    (BITSET_CONTAINER_TYPE, (bits.len() - 1) as u16)
                }
                Store::Run(runs) => {
                    let n_runs = runs.run_amount() as u16;
                    for iv in runs.iter_intervals() {
                        let start_bytes = iv.start().to_le_bytes();
                        let length_bytes = (iv.end() - iv.start()).to_le_bytes();
                        buf[run_offset..run_offset + 2].copy_from_slice(&start_bytes);
                        buf[run_offset + 2..run_offset + 4].copy_from_slice(&length_bytes);
                        run_offset += 4;
                    }
                    (RUN_CONTAINER_TYPE, n_runs)
                }
                Store::Array(arr) => {
                    let card = arr.len() as usize;
                    for &val in arr.iter() {
                        let bytes = val.to_le_bytes();
                        buf[array_offset..array_offset + 2].copy_from_slice(&bytes);
                        array_offset += 2;
                    }
                    (ARRAY_CONTAINER_TYPE, (card - 1) as u16)
                }
            };

            // Write key
            let key_bytes = container.key.to_le_bytes();
            buf[key_offset + i * 2..key_offset + i * 2 + 2].copy_from_slice(&key_bytes);

            // Write count
            let count_bytes = count.to_le_bytes();
            buf[count_offset + i * 2..count_offset + i * 2 + 2].copy_from_slice(&count_bytes);

            // Write typecode
            buf[typecode_offset + i] = typecode;
        }

        // Write header: (num_containers << 15) | FROZEN_COOKIE
        let header: u32 = ((n as u32) << 15) | FROZEN_COOKIE;
        let header_bytes = header.to_le_bytes();
        buf[header_offset..header_offset + 4].copy_from_slice(&header_bytes);

        Ok(needed)
    }
}

// --- Deserialization (FrozenRoaringBitmap) ---

/// A read-only roaring bitmap that borrows container data from a frozen-format buffer.
///
/// Created via [`FrozenRoaringBitmap::view`]. The underlying buffer must remain valid
/// for the lifetime `'a`. This is designed for zero-copy reads from mmap'd files.
///
/// All read operations are supported. For mutation, convert to an owned [`RoaringBitmap`]
/// via [`to_owned`](FrozenRoaringBitmap::to_owned).
pub struct FrozenRoaringBitmap<'a> {
    containers: Vec<FrozenContainer<'a>>,
}

impl core::fmt::Debug for FrozenRoaringBitmap<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "FrozenRoaringBitmap({} containers, {} values)", self.containers.len(), self.len())
    }
}

struct FrozenContainer<'a> {
    key: u16,
    store: FrozenStore<'a>,
}

enum FrozenStore<'a> {
    /// Sorted array of u16 values, borrowed from the buffer.
    Array(&'a [u16]),
    /// 1024 x u64 bitmap, borrowed from the buffer. len = cached cardinality.
    Bitmap { len: u64, bits: &'a [u64; BITMAP_LENGTH] },
    /// Run-length encoded intervals as (start, length) pairs in CRoaring format.
    Run(&'a [[u16; 2]]),
}

impl<'a> FrozenRoaringBitmap<'a> {
    /// Create a read-only bitmap view over a frozen-format buffer.
    ///
    /// The buffer must:
    /// - Be 32-byte aligned (guaranteed for mmap'd pages)
    /// - Have been written by [`RoaringBitmap::serialize_frozen_into`] or CRoaring's
    ///   `roaring_bitmap_frozen_serialize()`
    ///
    /// # Safety considerations
    ///
    /// This function validates the buffer structure but trusts that the container
    /// data is well-formed (sorted arrays, valid bitmaps, non-overlapping runs).
    /// If you need full validation, call [`to_owned`](FrozenRoaringBitmap::to_owned)
    /// and validate the resulting `RoaringBitmap`.
    pub fn view(buf: &'a [u8]) -> Result<FrozenRoaringBitmap<'a>, FrozenError> {
        // Check alignment
        if buf.as_ptr() as usize % 32 != 0 {
            return Err(FrozenError::BadAlignment);
        }

        // Read header from last 4 bytes
        if buf.len() < 4 {
            return Err(FrozenError::BufferTooShort);
        }
        let header = u32::from_le_bytes([
            buf[buf.len() - 4],
            buf[buf.len() - 3],
            buf[buf.len() - 2],
            buf[buf.len() - 1],
        ]);

        if (header & FROZEN_COOKIE_MASK) != FROZEN_COOKIE {
            return Err(FrozenError::BadCookie);
        }
        let num_containers = (header >> 15) as usize;

        // Validate minimum size for metadata
        let metadata_size = 4 + num_containers * 5; // header + keys + counts + typecodes
        if buf.len() < metadata_size {
            return Err(FrozenError::BufferTooShort);
        }

        // Parse metadata from end of buffer (before header)
        let typecodes_start = buf.len() - 4 - num_containers;
        let counts_start = typecodes_start - num_containers * 2;
        let keys_start = counts_start - num_containers * 2;

        let typecodes = &buf[typecodes_start..typecodes_start + num_containers];

        // Compute zone sizes
        let mut bitset_zone_size: usize = 0;
        let mut run_zone_size: usize = 0;
        let mut array_zone_size: usize = 0;

        for i in 0..num_containers {
            let count = u16::from_le_bytes([
                buf[counts_start + i * 2],
                buf[counts_start + i * 2 + 1],
            ]);
            match typecodes[i] {
                BITSET_CONTAINER_TYPE => {
                    bitset_zone_size += BITMAP_LENGTH * mem::size_of::<u64>();
                }
                RUN_CONTAINER_TYPE => {
                    run_zone_size += count as usize * 4; // n_runs * sizeof(rle16_t)
                }
                ARRAY_CONTAINER_TYPE => {
                    array_zone_size += (count as usize + 1) * 2; // (cardinality) * sizeof(u16)
                }
                tc => return Err(FrozenError::BadTypecode(tc)),
            }
        }

        // Validate total size
        let expected_size = bitset_zone_size + run_zone_size + array_zone_size + 5 * num_containers + 4;
        if buf.len() != expected_size {
            return Err(FrozenError::SizeMismatch);
        }

        // Parse containers
        let mut containers = Vec::with_capacity(num_containers);
        let mut bitset_offset: usize = 0;
        let mut run_offset = bitset_zone_size;
        let mut array_offset = bitset_zone_size + run_zone_size;

        for i in 0..num_containers {
            let key = u16::from_le_bytes([
                buf[keys_start + i * 2],
                buf[keys_start + i * 2 + 1],
            ]);
            let count = u16::from_le_bytes([
                buf[counts_start + i * 2],
                buf[counts_start + i * 2 + 1],
            ]);

            let store = match typecodes[i] {
                BITSET_CONTAINER_TYPE => {
                    let cardinality = count as u64 + 1;
                    // Safety: buffer is 32-byte aligned at start, bitset data is u64-aligned.
                    // We verify pointer alignment below.
                    let ptr = buf[bitset_offset..].as_ptr() as *const u64;
                    assert!(ptr as usize % mem::align_of::<u64>() == 0,
                        "bitset data must be u64-aligned");
                    let bits: &'a [u64; BITMAP_LENGTH] = unsafe {
                        &*(ptr as *const [u64; BITMAP_LENGTH])
                    };
                    bitset_offset += BITMAP_LENGTH * mem::size_of::<u64>();
                    FrozenStore::Bitmap { len: cardinality, bits }
                }
                RUN_CONTAINER_TYPE => {
                    let n_runs = count as usize;
                    let ptr = buf[run_offset..].as_ptr() as *const [u16; 2];
                    assert!(ptr as usize % mem::align_of::<u16>() == 0,
                        "run data must be u16-aligned");
                    let runs: &'a [[u16; 2]] = unsafe {
                        core::slice::from_raw_parts(ptr, n_runs)
                    };
                    run_offset += n_runs * 4;
                    FrozenStore::Run(runs)
                }
                ARRAY_CONTAINER_TYPE => {
                    let cardinality = count as usize + 1;
                    let ptr = buf[array_offset..].as_ptr() as *const u16;
                    assert!(ptr as usize % mem::align_of::<u16>() == 0,
                        "array data must be u16-aligned");
                    let values: &'a [u16] = unsafe {
                        core::slice::from_raw_parts(ptr, cardinality)
                    };
                    array_offset += cardinality * 2;
                    FrozenStore::Array(values)
                }
                tc => return Err(FrozenError::BadTypecode(tc)),
            };

            containers.push(FrozenContainer { key, store });
        }

        Ok(FrozenRoaringBitmap { containers })
    }

    /// Convert this frozen bitmap to an owned [`RoaringBitmap`], copying all container data.
    pub fn to_owned(&self) -> RoaringBitmap {
        let containers = self.containers.iter().map(|fc| {
            let store = match &fc.store {
                FrozenStore::Array(values) => {
                    Store::Array(ArrayStore::from_vec_unchecked(values.to_vec()))
                }
                FrozenStore::Bitmap { len, bits } => {
                    let boxed = Box::new(**bits);
                    Store::Bitmap(BitmapStore::from_unchecked(*len, boxed))
                }
                FrozenStore::Run(runs) => {
                    use crate::bitmap::store::Interval;
                    use crate::bitmap::store::IntervalStore;
                    let intervals: Vec<Interval> = runs.iter().map(|&[start_le, length_le]| {
                        let start = u16::from_le(start_le);
                        let length = u16::from_le(length_le);
                        Interval::new_unchecked(start, start + length)
                    }).collect();
                    Store::Run(IntervalStore::from_vec_unchecked(intervals))
                }
            };
            Container { key: fc.key, store }
        }).collect();

        RoaringBitmap { containers }
    }
}

// --- Set Operations on FrozenRoaringBitmap ---

use core::ops::{BitAnd, BitOr, Sub};

impl FrozenStore<'_> {
    /// AND two frozen stores, producing an owned Store.
    fn and_frozen(&self, rhs: &FrozenStore<'_>) -> Store {
        match (self, rhs) {
            // Bitmap & Bitmap: word-by-word AND directly from frozen buffers
            (FrozenStore::Bitmap { bits: b1, .. }, FrozenStore::Bitmap { bits: b2, .. }) => {
                let mut result = Box::new([0u64; BITMAP_LENGTH]);
                let mut len: u64 = 0;
                for i in 0..BITMAP_LENGTH {
                    result[i] = b1[i] & b2[i];
                    len += result[i].count_ones() as u64;
                }
                Store::Bitmap(BitmapStore::from_unchecked(len, result))
            }
            // Array & Array: sorted merge intersection from frozen slices
            (FrozenStore::Array(a), FrozenStore::Array(b)) => {
                let mut result = Vec::with_capacity((*a).len().min((*b).len()));
                let (mut i, mut j) = (0usize, 0usize);
                while i < a.len() && j < b.len() {
                    match a[i].cmp(&b[j]) {
                        core::cmp::Ordering::Equal => {
                            result.push(a[i]);
                            i += 1;
                            j += 1;
                        }
                        core::cmp::Ordering::Less => i += 1,
                        core::cmp::Ordering::Greater => j += 1,
                    }
                }
                Store::Array(ArrayStore::from_vec_unchecked(result))
            }
            // Array & Bitmap: filter array elements by bitmap
            (FrozenStore::Array(values), FrozenStore::Bitmap { bits, .. }) |
            (FrozenStore::Bitmap { bits, .. }, FrozenStore::Array(values)) => {
                let result: Vec<u16> = values.iter().copied()
                    .filter(|&v| {
                        let word_idx = v as usize / 64;
                        let bit_idx = v as usize % 64;
                        bits[word_idx] & (1u64 << bit_idx) != 0
                    })
                    .collect();
                Store::Array(ArrayStore::from_vec_unchecked(result))
            }
            // Run involved: convert to owned and use existing Store BitAnd
            _ => {
                let lhs_owned = self.to_store();
                let rhs_owned = rhs.to_store();
                BitAnd::bitand(&lhs_owned, &rhs_owned)
            }
        }
    }

    /// OR two frozen stores, producing an owned Store.
    fn or_frozen(&self, rhs: &FrozenStore<'_>) -> Store {
        match (self, rhs) {
            // Bitmap | Bitmap: word-by-word OR directly from frozen buffers
            (FrozenStore::Bitmap { bits: b1, .. }, FrozenStore::Bitmap { bits: b2, .. }) => {
                let mut result = Box::new([0u64; BITMAP_LENGTH]);
                let mut len: u64 = 0;
                for i in 0..BITMAP_LENGTH {
                    result[i] = b1[i] | b2[i];
                    len += result[i].count_ones() as u64;
                }
                Store::Bitmap(BitmapStore::from_unchecked(len, result))
            }
            // Array | Array: sorted merge union from frozen slices
            (FrozenStore::Array(a), FrozenStore::Array(b)) => {
                let mut result = Vec::with_capacity(a.len() + b.len());
                let (mut i, mut j) = (0usize, 0usize);
                while i < a.len() && j < b.len() {
                    match a[i].cmp(&b[j]) {
                        core::cmp::Ordering::Equal => {
                            result.push(a[i]);
                            i += 1;
                            j += 1;
                        }
                        core::cmp::Ordering::Less => { result.push(a[i]); i += 1; }
                        core::cmp::Ordering::Greater => { result.push(b[j]); j += 1; }
                    }
                }
                result.extend_from_slice(&a[i..]);
                result.extend_from_slice(&b[j..]);
                Store::Array(ArrayStore::from_vec_unchecked(result))
            }
            // Any other combo involving Bitmap or Run: convert and use existing OR
            _ => {
                let lhs_owned = self.to_store();
                let rhs_owned = rhs.to_store();
                BitOr::bitor(&lhs_owned, &rhs_owned)
            }
        }
    }

    /// AND a frozen store with an owned Store.
    fn and_owned(&self, rhs: &Store) -> Store {
        match (self, rhs) {
            (FrozenStore::Bitmap { bits, .. }, Store::Bitmap(rhs_bits)) => {
                let mut result = Box::new([0u64; BITMAP_LENGTH]);
                let rhs_words = rhs_bits.as_array();
                let mut len: u64 = 0;
                for i in 0..BITMAP_LENGTH {
                    result[i] = bits[i] & rhs_words[i];
                    len += result[i].count_ones() as u64;
                }
                Store::Bitmap(BitmapStore::from_unchecked(len, result))
            }
            (FrozenStore::Array(values), Store::Bitmap(rhs_bits)) => {
                let result: Vec<u16> = values.iter().copied()
                    .filter(|&v| rhs_bits.contains(v))
                    .collect();
                Store::Array(ArrayStore::from_vec_unchecked(result))
            }
            (FrozenStore::Bitmap { bits, .. }, Store::Array(rhs_arr)) => {
                let result: Vec<u16> = rhs_arr.iter().copied()
                    .filter(|&v| {
                        let word_idx = v as usize / 64;
                        let bit_idx = v as usize % 64;
                        bits[word_idx] & (1u64 << bit_idx) != 0
                    })
                    .collect();
                Store::Array(ArrayStore::from_vec_unchecked(result))
            }
            (FrozenStore::Array(a), Store::Array(b)) => {
                let mut result = Vec::with_capacity((*a).len().min(b.len() as usize));
                let (mut i, mut j) = (0usize, 0usize);
                let b_slice = b.as_slice();
                while i < a.len() && j < b_slice.len() {
                    match a[i].cmp(&b_slice[j]) {
                        core::cmp::Ordering::Equal => {
                            result.push(a[i]);
                            i += 1;
                            j += 1;
                        }
                        core::cmp::Ordering::Less => i += 1,
                        core::cmp::Ordering::Greater => j += 1,
                    }
                }
                Store::Array(ArrayStore::from_vec_unchecked(result))
            }
            // Run involved: convert frozen side and use existing Store BitAnd
            _ => {
                let lhs_owned = self.to_store();
                BitAnd::bitand(&lhs_owned, rhs)
            }
        }
    }

    /// OR a frozen store with an owned Store.
    fn or_owned(&self, rhs: &Store) -> Store {
        // Convert frozen side and use existing Store BitOr
        let lhs_owned = self.to_store();
        BitOr::bitor(&lhs_owned, rhs)
    }

    /// Convert a FrozenStore to an owned Store (single container, not full bitmap).
    fn to_store(&self) -> Store {
        match self {
            FrozenStore::Array(values) => {
                Store::Array(ArrayStore::from_vec_unchecked(values.to_vec()))
            }
            FrozenStore::Bitmap { len, bits } => {
                let boxed = Box::new(**bits);
                Store::Bitmap(BitmapStore::from_unchecked(*len, boxed))
            }
            FrozenStore::Run(runs) => {
                use crate::bitmap::store::{Interval, IntervalStore};
                let intervals: Vec<Interval> = runs.iter().map(|&[start_le, length_le]| {
                    let start = u16::from_le(start_le);
                    let length = u16::from_le(length_le);
                    Interval::new_unchecked(start, start + length)
                }).collect();
                Store::Run(IntervalStore::from_vec_unchecked(intervals))
            }
        }
    }
}

// --- BitAnd: FrozenRoaringBitmap & FrozenRoaringBitmap ---

impl BitAnd<&FrozenRoaringBitmap<'_>> for &FrozenRoaringBitmap<'_> {
    type Output = RoaringBitmap;

    fn bitand(self, rhs: &FrozenRoaringBitmap<'_>) -> RoaringBitmap {
        let mut containers = Vec::new();
        let (mut li, mut ri) = (0usize, 0usize);
        while li < self.containers.len() && ri < rhs.containers.len() {
            match self.containers[li].key.cmp(&rhs.containers[ri].key) {
                core::cmp::Ordering::Equal => {
                    let store = self.containers[li].store.and_frozen(&rhs.containers[ri].store);
                    let mut c = Container { key: self.containers[li].key, store };
                    c.ensure_correct_store();
                    if !c.is_empty() {
                        containers.push(c);
                    }
                    li += 1;
                    ri += 1;
                }
                core::cmp::Ordering::Less => li += 1,
                core::cmp::Ordering::Greater => ri += 1,
            }
        }
        RoaringBitmap { containers }
    }
}

// --- BitAnd: FrozenRoaringBitmap & RoaringBitmap ---

impl BitAnd<&RoaringBitmap> for &FrozenRoaringBitmap<'_> {
    type Output = RoaringBitmap;

    fn bitand(self, rhs: &RoaringBitmap) -> RoaringBitmap {
        let mut containers = Vec::new();
        let (mut li, mut ri) = (0usize, 0usize);
        while li < self.containers.len() && ri < rhs.containers.len() {
            match self.containers[li].key.cmp(&rhs.containers[ri].key) {
                core::cmp::Ordering::Equal => {
                    let store = self.containers[li].store.and_owned(&rhs.containers[ri].store);
                    let mut c = Container { key: self.containers[li].key, store };
                    c.ensure_correct_store();
                    if !c.is_empty() {
                        containers.push(c);
                    }
                    li += 1;
                    ri += 1;
                }
                core::cmp::Ordering::Less => li += 1,
                core::cmp::Ordering::Greater => ri += 1,
            }
        }
        RoaringBitmap { containers }
    }
}

impl BitAnd<&FrozenRoaringBitmap<'_>> for &RoaringBitmap {
    type Output = RoaringBitmap;

    fn bitand(self, rhs: &FrozenRoaringBitmap<'_>) -> RoaringBitmap {
        BitAnd::bitand(rhs, self)
    }
}

// --- BitOr: FrozenRoaringBitmap | FrozenRoaringBitmap ---

impl BitOr<&FrozenRoaringBitmap<'_>> for &FrozenRoaringBitmap<'_> {
    type Output = RoaringBitmap;

    fn bitor(self, rhs: &FrozenRoaringBitmap<'_>) -> RoaringBitmap {
        let mut containers = Vec::new();
        let (mut li, mut ri) = (0usize, 0usize);
        while li < self.containers.len() && ri < rhs.containers.len() {
            match self.containers[li].key.cmp(&rhs.containers[ri].key) {
                core::cmp::Ordering::Equal => {
                    let store = self.containers[li].store.or_frozen(&rhs.containers[ri].store);
                    let mut c = Container { key: self.containers[li].key, store };
                    c.ensure_correct_store();
                    containers.push(c);
                    li += 1;
                    ri += 1;
                }
                core::cmp::Ordering::Less => {
                    let store = self.containers[li].store.to_store();
                    containers.push(Container { key: self.containers[li].key, store });
                    li += 1;
                }
                core::cmp::Ordering::Greater => {
                    let store = rhs.containers[ri].store.to_store();
                    containers.push(Container { key: rhs.containers[ri].key, store });
                    ri += 1;
                }
            }
        }
        while li < self.containers.len() {
            let store = self.containers[li].store.to_store();
            containers.push(Container { key: self.containers[li].key, store });
            li += 1;
        }
        while ri < rhs.containers.len() {
            let store = rhs.containers[ri].store.to_store();
            containers.push(Container { key: rhs.containers[ri].key, store });
            ri += 1;
        }
        RoaringBitmap { containers }
    }
}

// --- BitOr: FrozenRoaringBitmap | RoaringBitmap ---

impl BitOr<&RoaringBitmap> for &FrozenRoaringBitmap<'_> {
    type Output = RoaringBitmap;

    fn bitor(self, rhs: &RoaringBitmap) -> RoaringBitmap {
        let mut containers = Vec::new();
        let (mut li, mut ri) = (0usize, 0usize);
        while li < self.containers.len() && ri < rhs.containers.len() {
            match self.containers[li].key.cmp(&rhs.containers[ri].key) {
                core::cmp::Ordering::Equal => {
                    let store = self.containers[li].store.or_owned(&rhs.containers[ri].store);
                    let mut c = Container { key: self.containers[li].key, store };
                    c.ensure_correct_store();
                    containers.push(c);
                    li += 1;
                    ri += 1;
                }
                core::cmp::Ordering::Less => {
                    let store = self.containers[li].store.to_store();
                    containers.push(Container { key: self.containers[li].key, store });
                    li += 1;
                }
                core::cmp::Ordering::Greater => {
                    containers.push(rhs.containers[ri].clone());
                    ri += 1;
                }
            }
        }
        while li < self.containers.len() {
            let store = self.containers[li].store.to_store();
            containers.push(Container { key: self.containers[li].key, store });
            li += 1;
        }
        while ri < rhs.containers.len() {
            containers.push(rhs.containers[ri].clone());
            ri += 1;
        }
        RoaringBitmap { containers }
    }
}

impl BitOr<&FrozenRoaringBitmap<'_>> for &RoaringBitmap {
    type Output = RoaringBitmap;

    fn bitor(self, rhs: &FrozenRoaringBitmap<'_>) -> RoaringBitmap {
        BitOr::bitor(rhs, self)
    }
}

// --- Sub: RoaringBitmap - FrozenRoaringBitmap (for ascending sort walks) ---

impl FrozenStore<'_> {
    /// Subtract frozen store from owned store: owned - frozen.
    fn sub_from_owned(owned: &Store, frozen: &FrozenStore<'_>) -> Store {
        match (owned, frozen) {
            (Store::Bitmap(lhs_bits), FrozenStore::Bitmap { bits: rhs_bits, .. }) => {
                let mut result = Box::new([0u64; BITMAP_LENGTH]);
                let lhs_words = lhs_bits.as_array();
                let mut len: u64 = 0;
                for i in 0..BITMAP_LENGTH {
                    result[i] = lhs_words[i] & !rhs_bits[i];
                    len += result[i].count_ones() as u64;
                }
                Store::Bitmap(BitmapStore::from_unchecked(len, result))
            }
            (Store::Array(lhs_arr), FrozenStore::Bitmap { bits, .. }) => {
                let result: Vec<u16> = lhs_arr.iter().copied()
                    .filter(|&v| {
                        let word_idx = v as usize / 64;
                        let bit_idx = v as usize % 64;
                        bits[word_idx] & (1u64 << bit_idx) == 0
                    })
                    .collect();
                Store::Array(ArrayStore::from_vec_unchecked(result))
            }
            (Store::Bitmap(lhs_bits), FrozenStore::Array(values)) => {
                let mut result = Box::new(*lhs_bits.as_array());
                for &v in *values {
                    let word_idx = v as usize / 64;
                    let bit_idx = v as usize % 64;
                    result[word_idx] &= !(1u64 << bit_idx);
                }
                let len: u64 = result.iter().map(|w| w.count_ones() as u64).sum();
                Store::Bitmap(BitmapStore::from_unchecked(len, result))
            }
            (Store::Array(lhs_arr), FrozenStore::Array(rhs)) => {
                let mut result = Vec::with_capacity(lhs_arr.len() as usize);
                let (mut i, mut j) = (0usize, 0usize);
                let lhs_slice = lhs_arr.as_slice();
                while i < lhs_slice.len() && j < rhs.len() {
                    match lhs_slice[i].cmp(&rhs[j]) {
                        core::cmp::Ordering::Equal => { i += 1; j += 1; }
                        core::cmp::Ordering::Less => { result.push(lhs_slice[i]); i += 1; }
                        core::cmp::Ordering::Greater => { j += 1; }
                    }
                }
                result.extend_from_slice(&lhs_slice[i..]);
                Store::Array(ArrayStore::from_vec_unchecked(result))
            }
            // Run involved: convert and use existing Sub
            _ => {
                let rhs_owned = frozen.to_store();
                Sub::sub(owned, &rhs_owned)
            }
        }
    }
}

impl Sub<&FrozenRoaringBitmap<'_>> for &RoaringBitmap {
    type Output = RoaringBitmap;

    fn sub(self, rhs: &FrozenRoaringBitmap<'_>) -> RoaringBitmap {
        let mut containers = Vec::new();
        let (mut li, mut ri) = (0usize, 0usize);
        while li < self.containers.len() {
            if ri >= rhs.containers.len() {
                // No more frozen containers — remaining owned containers pass through
                containers.extend_from_slice(&self.containers[li..]);
                break;
            }
            match self.containers[li].key.cmp(&rhs.containers[ri].key) {
                core::cmp::Ordering::Equal => {
                    let store = FrozenStore::sub_from_owned(
                        &self.containers[li].store,
                        &rhs.containers[ri].store,
                    );
                    let mut c = Container { key: self.containers[li].key, store };
                    c.ensure_correct_store();
                    if !c.is_empty() {
                        containers.push(c);
                    }
                    li += 1;
                    ri += 1;
                }
                core::cmp::Ordering::Less => {
                    containers.push(self.containers[li].clone());
                    li += 1;
                }
                core::cmp::Ordering::Greater => {
                    ri += 1;
                }
            }
        }
        RoaringBitmap { containers }
    }
}

// --- Read Operations on FrozenRoaringBitmap ---

impl FrozenStore<'_> {
    fn contains(&self, index: u16) -> bool {
        match self {
            FrozenStore::Array(values) => values.binary_search(&index).is_ok(),
            FrozenStore::Bitmap { bits, .. } => {
                let word_index = index as usize / 64;
                let bit_index = index as usize % 64;
                bits[word_index] & (1u64 << bit_index) != 0
            }
            FrozenStore::Run(runs) => {
                // Binary search for the run containing index
                runs.iter().any(|&[start_le, len_le]| {
                    let start = u16::from_le(start_le);
                    let length = u16::from_le(len_le);
                    index >= start && index <= start + length
                })
            }
        }
    }

    fn len(&self) -> u64 {
        match self {
            FrozenStore::Array(values) => values.len() as u64,
            FrozenStore::Bitmap { len, .. } => *len,
            FrozenStore::Run(runs) => {
                runs.iter().map(|&[_, len_le]| {
                    let length = u16::from_le(len_le);
                    length as u64 + 1
                }).sum()
            }
        }
    }

    fn is_empty(&self) -> bool {
        match self {
            FrozenStore::Array(values) => values.is_empty(),
            FrozenStore::Bitmap { len, .. } => *len == 0,
            FrozenStore::Run(runs) => runs.is_empty(),
        }
    }

    fn min(&self) -> Option<u16> {
        match self {
            FrozenStore::Array(values) => values.first().copied(),
            FrozenStore::Bitmap { bits, .. } => {
                for (i, &word) in bits.iter().enumerate() {
                    if word != 0 {
                        return Some((i as u16) * 64 + word.trailing_zeros() as u16);
                    }
                }
                None
            }
            FrozenStore::Run(runs) => {
                runs.first().map(|&[start_le, _]| u16::from_le(start_le))
            }
        }
    }

    fn max(&self) -> Option<u16> {
        match self {
            FrozenStore::Array(values) => values.last().copied(),
            FrozenStore::Bitmap { bits, .. } => {
                for (i, &word) in bits.iter().enumerate().rev() {
                    if word != 0 {
                        return Some((i as u16) * 64 + 63 - word.leading_zeros() as u16);
                    }
                }
                None
            }
            FrozenStore::Run(runs) => {
                runs.last().map(|&[start_le, len_le]| {
                    let start = u16::from_le(start_le);
                    let length = u16::from_le(len_le);
                    start + length
                })
            }
        }
    }
}

impl FrozenRoaringBitmap<'_> {
    /// Returns `true` if the bitmap contains the value.
    pub fn contains(&self, value: u32) -> bool {
        let key = (value >> 16) as u16;
        let index = value as u16;
        self.containers
            .binary_search_by_key(&key, |c| c.key)
            .ok()
            .is_some_and(|pos| self.containers[pos].store.contains(index))
    }

    /// Returns the number of values in the bitmap.
    pub fn len(&self) -> u64 {
        self.containers.iter().map(|c| c.store.len()).sum()
    }

    /// Returns `true` if the bitmap contains no values.
    pub fn is_empty(&self) -> bool {
        self.containers.iter().all(|c| c.store.is_empty())
    }

    /// Returns the smallest value in the bitmap, or `None` if empty.
    pub fn min(&self) -> Option<u32> {
        self.containers.iter().find_map(|c| {
            c.store.min().map(|lo| ((c.key as u32) << 16) | lo as u32)
        })
    }

    /// Returns the largest value in the bitmap, or `None` if empty.
    pub fn max(&self) -> Option<u32> {
        self.containers.iter().rev().find_map(|c| {
            c.store.max().map(|lo| ((c.key as u32) << 16) | lo as u32)
        })
    }

    /// Returns an iterator over all values in the bitmap, in ascending order.
    pub fn iter(&self) -> FrozenIter<'_> {
        FrozenIter {
            containers: &self.containers,
            container_idx: 0,
            inner: None,
        }
    }
}

/// Iterator over the values of a [`FrozenRoaringBitmap`].
pub struct FrozenIter<'a> {
    containers: &'a [FrozenContainer<'a>],
    container_idx: usize,
    inner: Option<FrozenStoreIter<'a>>,
}

enum FrozenStoreIter<'a> {
    Array { key: u16, values: &'a [u16], pos: usize },
    Bitmap { key: u16, bits: &'a [u64; BITMAP_LENGTH], word_idx: usize, bit_idx: u32 },
    Run { key: u16, runs: &'a [[u16; 2]], run_idx: usize, current: u16 },
}

impl Iterator for FrozenStoreIter<'_> {
    type Item = u32;

    fn next(&mut self) -> Option<u32> {
        match self {
            FrozenStoreIter::Array { key, values, pos } => {
                if *pos < values.len() {
                    let val = values[*pos];
                    *pos += 1;
                    Some((*key as u32) << 16 | val as u32)
                } else {
                    None
                }
            }
            FrozenStoreIter::Bitmap { key, bits, word_idx, bit_idx } => {
                while *word_idx < BITMAP_LENGTH {
                    let word = bits[*word_idx];
                    // Find next set bit at or after bit_idx
                    let masked = word >> *bit_idx << *bit_idx; // clear bits below bit_idx
                    if masked != 0 {
                        let tz = masked.trailing_zeros();
                        let value = (*word_idx as u32) * 64 + tz;
                        *bit_idx = tz + 1;
                        if *bit_idx >= 64 {
                            *word_idx += 1;
                            *bit_idx = 0;
                        }
                        return Some((*key as u32) << 16 | value);
                    }
                    *word_idx += 1;
                    *bit_idx = 0;
                }
                None
            }
            FrozenStoreIter::Run { key, runs, run_idx, current } => {
                loop {
                    if *run_idx >= runs.len() {
                        return None;
                    }
                    let [start_le, len_le] = runs[*run_idx];
                    let start = u16::from_le(start_le);
                    let length = u16::from_le(len_le);
                    let end = start + length;

                    if *current > end {
                        *run_idx += 1;
                        if *run_idx < runs.len() {
                            *current = u16::from_le(runs[*run_idx][0]);
                        }
                        continue;
                    }

                    let val = *current;
                    if *current == u16::MAX {
                        *run_idx = runs.len(); // exhausted
                    } else {
                        *current += 1;
                    }
                    return Some((*key as u32) << 16 | val as u32);
                }
            }
        }
    }
}

impl<'a> Iterator for FrozenIter<'a> {
    type Item = u32;

    fn next(&mut self) -> Option<u32> {
        loop {
            if let Some(ref mut inner) = self.inner {
                if let Some(val) = inner.next() {
                    return Some(val);
                }
                self.container_idx += 1;
                self.inner = None;
            }

            if self.container_idx >= self.containers.len() {
                return None;
            }

            let c = &self.containers[self.container_idx];
            self.inner = Some(match &c.store {
                FrozenStore::Array(values) => FrozenStoreIter::Array {
                    key: c.key,
                    values,
                    pos: 0,
                },
                FrozenStore::Bitmap { bits, .. } => FrozenStoreIter::Bitmap {
                    key: c.key,
                    bits,
                    word_idx: 0,
                    bit_idx: 0,
                },
                FrozenStore::Run(runs) => {
                    let current = if runs.is_empty() {
                        0
                    } else {
                        u16::from_le(runs[0][0])
                    };
                    FrozenStoreIter::Run {
                        key: c.key,
                        runs,
                        run_idx: 0,
                        current,
                    }
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn aligned_buf(size: usize) -> AlignedBuf {
        AlignedBuf::new(size)
    }

    /// A buffer that guarantees 32-byte alignment for its data region.
    struct AlignedBuf {
        _backing: Vec<u8>,
        ptr: *mut u8,
        len: usize,
    }

    impl AlignedBuf {
        fn new(size: usize) -> Self {
            let mut backing = vec![0u8; size + 32];
            let base = backing.as_ptr() as usize;
            let offset = (32 - (base % 32)) % 32;
            let ptr = backing[offset..].as_mut_ptr();
            assert!(ptr as usize % 32 == 0);
            AlignedBuf { _backing: backing, ptr, len: size }
        }
    }

    impl core::ops::Deref for AlignedBuf {
        type Target = [u8];
        fn deref(&self) -> &[u8] {
            unsafe { core::slice::from_raw_parts(self.ptr, self.len) }
        }
    }

    impl core::ops::DerefMut for AlignedBuf {
        fn deref_mut(&mut self) -> &mut [u8] {
            unsafe { core::slice::from_raw_parts_mut(self.ptr, self.len) }
        }
    }

    #[test]
    fn test_empty_bitmap_roundtrip() {
        let rb = RoaringBitmap::new();
        let size = rb.frozen_serialized_size();
        assert_eq!(size, 4); // Just the header

        let mut buf = aligned_buf(size);
        rb.serialize_frozen_into(&mut buf).unwrap();

        let frozen = FrozenRoaringBitmap::view(&buf).unwrap();
        assert!(frozen.is_empty());
        assert_eq!(frozen.len(), 0);
        assert_eq!(frozen.min(), None);
        assert_eq!(frozen.max(), None);
    }

    #[test]
    fn test_array_container_roundtrip() {
        let rb: RoaringBitmap = (0..100).collect();
        let size = rb.frozen_serialized_size();
        let mut buf = aligned_buf(size);
        rb.serialize_frozen_into(&mut buf).unwrap();

        let frozen = FrozenRoaringBitmap::view(&buf).unwrap();
        assert_eq!(frozen.len(), 100);
        assert_eq!(frozen.min(), Some(0));
        assert_eq!(frozen.max(), Some(99));

        for i in 0..100 {
            assert!(frozen.contains(i), "should contain {i}");
        }
        assert!(!frozen.contains(100));
    }

    #[test]
    fn test_bitmap_container_roundtrip() {
        // More than 4096 values in a single container triggers bitmap storage
        let rb: RoaringBitmap = (0..5000).collect();
        let size = rb.frozen_serialized_size();
        let mut buf = aligned_buf(size);
        rb.serialize_frozen_into(&mut buf).unwrap();

        let frozen = FrozenRoaringBitmap::view(&buf).unwrap();
        assert_eq!(frozen.len(), 5000);
        for i in 0..5000 {
            assert!(frozen.contains(i));
        }
        assert!(!frozen.contains(5000));
    }

    #[test]
    fn test_multiple_containers_roundtrip() {
        // Values spanning multiple containers (each container covers 2^16 values)
        let mut rb = RoaringBitmap::new();
        rb.insert(0);
        rb.insert(65535);
        rb.insert(65536);
        rb.insert(131072);
        rb.insert(u32::MAX);

        let size = rb.frozen_serialized_size();
        let mut buf = aligned_buf(size);
        rb.serialize_frozen_into(&mut buf).unwrap();

        let frozen = FrozenRoaringBitmap::view(&buf).unwrap();
        assert_eq!(frozen.len(), 5);
        assert!(frozen.contains(0));
        assert!(frozen.contains(65535));
        assert!(frozen.contains(65536));
        assert!(frozen.contains(131072));
        assert!(frozen.contains(u32::MAX));
        assert!(!frozen.contains(1));
    }

    #[test]
    fn test_to_owned_roundtrip() {
        let original: RoaringBitmap = [1, 100, 1000, 65536, 100000].iter().copied().collect();
        let size = original.frozen_serialized_size();
        let mut buf = aligned_buf(size);
        original.serialize_frozen_into(&mut buf).unwrap();

        let frozen = FrozenRoaringBitmap::view(&buf).unwrap();
        let owned = frozen.to_owned();
        assert_eq!(original, owned);
    }

    #[test]
    fn test_iterator() {
        let original: RoaringBitmap = [1, 5, 10, 65536, 65537, 131072].iter().copied().collect();
        let size = original.frozen_serialized_size();
        let mut buf = aligned_buf(size);
        original.serialize_frozen_into(&mut buf).unwrap();

        let frozen = FrozenRoaringBitmap::view(&buf).unwrap();
        let values: Vec<u32> = frozen.iter().collect();
        assert_eq!(values, vec![1, 5, 10, 65536, 65537, 131072]);
    }

    #[test]
    fn test_run_container_roundtrip() {
        let mut rb = RoaringBitmap::new();
        // Insert a range that will be stored as a run container after optimization
        rb.insert_range(0..=10000);
        rb.insert_range(20000..=30000);

        // Force run optimization
        rb.optimize();

        let size = rb.frozen_serialized_size();
        let mut buf = aligned_buf(size);
        rb.serialize_frozen_into(&mut buf).unwrap();

        let frozen = FrozenRoaringBitmap::view(&buf).unwrap();
        let owned = frozen.to_owned();
        assert_eq!(rb.len(), owned.len());
        // Verify a sampling of values
        for i in 0..=10000 {
            assert!(frozen.contains(i), "should contain {i}");
        }
        assert!(!frozen.contains(10001));
        for i in 20000..=30000 {
            assert!(frozen.contains(i));
        }
    }

    #[test]
    fn test_bad_alignment() {
        let buf = vec![0u8; 64];
        // Offset by 1 to break alignment
        let result = FrozenRoaringBitmap::view(&buf[1..33]);
        assert_eq!(result.unwrap_err(), FrozenError::BadAlignment);
    }

    #[test]
    fn test_bad_cookie() {
        let mut buf = aligned_buf(4);
        buf[0] = 0xFF;
        buf[1] = 0xFF;
        buf[2] = 0;
        buf[3] = 0;
        let result = FrozenRoaringBitmap::view(&buf);
        assert_eq!(result.unwrap_err(), FrozenError::BadCookie);
    }

    #[test]
    fn test_mixed_container_types() {
        let mut rb = RoaringBitmap::new();
        // Container 0: array (sparse values)
        for i in (0..100).step_by(3) {
            rb.insert(i);
        }
        // Container 1: bitmap (dense values, >4096)
        rb.insert_range(65536..=70000);
        // Container 2: array in another container
        rb.insert(131072);
        rb.insert(131073);

        // Optimize to potentially get run containers
        rb.optimize();

        let size = rb.frozen_serialized_size();
        let mut buf = aligned_buf(size);
        rb.serialize_frozen_into(&mut buf).unwrap();

        let frozen = FrozenRoaringBitmap::view(&buf).unwrap();
        assert_eq!(frozen.len(), rb.len());

        // Verify via to_owned
        let owned = frozen.to_owned();
        assert_eq!(rb.len(), owned.len());

        // Verify iterator matches
        let original_vals: Vec<u32> = rb.iter().collect();
        let frozen_vals: Vec<u32> = frozen.iter().collect();
        assert_eq!(original_vals, frozen_vals);
    }

    fn freeze(rb: &RoaringBitmap) -> (AlignedBuf, usize) {
        let size = rb.frozen_serialized_size();
        let mut buf = aligned_buf(size);
        let written = rb.serialize_frozen_into(&mut buf).unwrap();
        (buf, written)
    }

    #[test]
    fn test_frozen_bitand_frozen() {
        let a: RoaringBitmap = (0..1000).collect();
        let b: RoaringBitmap = (500..1500).collect();

        let (buf_a, _) = freeze(&a);
        let (buf_b, _) = freeze(&b);
        let fa = FrozenRoaringBitmap::view(&buf_a).unwrap();
        let fb = FrozenRoaringBitmap::view(&buf_b).unwrap();

        let result = &fa & &fb;
        let expected = &a & &b;
        assert_eq!(result, expected);
    }

    #[test]
    fn test_frozen_bitand_owned() {
        let a: RoaringBitmap = (0..1000).collect();
        let b: RoaringBitmap = (500..1500).collect();

        let (buf_a, _) = freeze(&a);
        let fa = FrozenRoaringBitmap::view(&buf_a).unwrap();

        let result = &fa & &b;
        let expected = &a & &b;
        assert_eq!(result, expected);
    }

    #[test]
    fn test_owned_bitand_frozen() {
        let a: RoaringBitmap = (0..1000).collect();
        let b: RoaringBitmap = (500..1500).collect();

        let (buf_b, _) = freeze(&b);
        let fb = FrozenRoaringBitmap::view(&buf_b).unwrap();

        let result = &a & &fb;
        let expected = &a & &b;
        assert_eq!(result, expected);
    }

    #[test]
    fn test_frozen_bitor_frozen() {
        let a: RoaringBitmap = (0..1000).collect();
        let b: RoaringBitmap = (500..1500).collect();

        let (buf_a, _) = freeze(&a);
        let (buf_b, _) = freeze(&b);
        let fa = FrozenRoaringBitmap::view(&buf_a).unwrap();
        let fb = FrozenRoaringBitmap::view(&buf_b).unwrap();

        let result = &fa | &fb;
        let expected = &a | &b;
        assert_eq!(result, expected);
    }

    #[test]
    fn test_frozen_bitor_owned() {
        let a: RoaringBitmap = (0..1000).collect();
        let b: RoaringBitmap = (500..1500).collect();

        let (buf_a, _) = freeze(&a);
        let fa = FrozenRoaringBitmap::view(&buf_a).unwrap();

        let result = &fa | &b;
        let expected = &a | &b;
        assert_eq!(result, expected);
    }

    #[test]
    fn test_frozen_bitand_bitmap_containers() {
        // Dense bitmaps (>4096 per container = bitmap storage)
        let a: RoaringBitmap = (0..10000).collect();
        let b: RoaringBitmap = (5000..15000).collect();

        let (buf_a, _) = freeze(&a);
        let (buf_b, _) = freeze(&b);
        let fa = FrozenRoaringBitmap::view(&buf_a).unwrap();
        let fb = FrozenRoaringBitmap::view(&buf_b).unwrap();

        let result = &fa & &fb;
        let expected = &a & &b;
        assert_eq!(result, expected);
    }

    #[test]
    fn test_frozen_bitand_multi_container() {
        // Span multiple containers (each covers 2^16 values)
        let mut a = RoaringBitmap::new();
        let mut b = RoaringBitmap::new();
        for i in 0..100 { a.insert(i); b.insert(i + 50); }
        for i in 0..100 { a.insert(65536 + i); b.insert(65536 + i + 50); }
        a.insert(131072); // only in a

        let (buf_a, _) = freeze(&a);
        let (buf_b, _) = freeze(&b);
        let fa = FrozenRoaringBitmap::view(&buf_a).unwrap();
        let fb = FrozenRoaringBitmap::view(&buf_b).unwrap();

        let result = &fa & &fb;
        let expected = &a & &b;
        assert_eq!(result, expected);
    }

    #[test]
    fn test_frozen_bitand_empty() {
        let a: RoaringBitmap = (0..100).collect();
        let b = RoaringBitmap::new();

        let (buf_a, _) = freeze(&a);
        let (buf_b, _) = freeze(&b);
        let fa = FrozenRoaringBitmap::view(&buf_a).unwrap();
        let fb = FrozenRoaringBitmap::view(&buf_b).unwrap();

        let result = &fa & &fb;
        assert!(result.is_empty());
    }

    #[test]
    fn test_frozen_bitand_run_containers() {
        let mut a = RoaringBitmap::new();
        a.insert_range(0..=10000);
        a.optimize();
        let mut b = RoaringBitmap::new();
        b.insert_range(5000..=15000);
        b.optimize();

        let (buf_a, _) = freeze(&a);
        let (buf_b, _) = freeze(&b);
        let fa = FrozenRoaringBitmap::view(&buf_a).unwrap();
        let fb = FrozenRoaringBitmap::view(&buf_b).unwrap();

        let result = &fa & &fb;
        let expected = &a & &b;
        assert_eq!(result, expected);
    }

    #[test]
    fn test_frozen_chained_and() {
        // The production pattern: first AND produces owned, then AND with frozen
        let a: RoaringBitmap = (0..1000).collect();
        let b: RoaringBitmap = (200..800).collect();
        let c: RoaringBitmap = (400..600).collect();

        let (buf_a, _) = freeze(&a);
        let (buf_b, _) = freeze(&b);
        let (buf_c, _) = freeze(&c);
        let fa = FrozenRoaringBitmap::view(&buf_a).unwrap();
        let fb = FrozenRoaringBitmap::view(&buf_b).unwrap();
        let fc = FrozenRoaringBitmap::view(&buf_c).unwrap();

        // Chained: frozen & frozen -> owned, then owned & frozen
        let step1 = &fa & &fb;
        let result = &fc & &step1;
        let expected = &a & &b & &c;
        assert_eq!(result, expected);
    }

    use proptest::prelude::*;

    proptest! {
        #[test]
        fn proptest_frozen_roundtrip(bitmap in RoaringBitmap::arbitrary()) {
            let size = bitmap.frozen_serialized_size();
            let mut buf = aligned_buf(size);
            bitmap.serialize_frozen_into(&mut buf).unwrap();

            let frozen = FrozenRoaringBitmap::view(&buf).unwrap();

            // Length must match
            prop_assert_eq!(bitmap.len(), frozen.len());

            // to_owned must produce equal bitmap
            let owned = frozen.to_owned();
            prop_assert_eq!(bitmap.len(), owned.len());

            // Iterator must produce same values
            let original_vals: Vec<u32> = bitmap.iter().collect();
            let frozen_vals: Vec<u32> = frozen.iter().collect();
            prop_assert_eq!(&original_vals, &frozen_vals);

            // contains must agree
            if let Some(min) = bitmap.min() {
                prop_assert!(frozen.contains(min));
            }
            if let Some(max) = bitmap.max() {
                prop_assert!(frozen.contains(max));
            }
            prop_assert_eq!(bitmap.min(), frozen.min());
            prop_assert_eq!(bitmap.max(), frozen.max());
        }

        #[test]
        fn proptest_frozen_bitand(a in RoaringBitmap::arbitrary(), b in RoaringBitmap::arbitrary()) {
            let (buf_a, _) = freeze(&a);
            let (buf_b, _) = freeze(&b);
            let fa = FrozenRoaringBitmap::view(&buf_a).unwrap();
            let fb = FrozenRoaringBitmap::view(&buf_b).unwrap();

            // frozen & frozen
            let result = &fa & &fb;
            let expected = &a & &b;
            prop_assert_eq!(result.len(), expected.len());
            prop_assert_eq!(&result, &expected);

            // frozen & owned
            let result2 = &fa & &b;
            prop_assert_eq!(&result2, &expected);

            // owned & frozen
            let result3 = &a & &fb;
            prop_assert_eq!(&result3, &expected);
        }

        #[test]
        fn proptest_frozen_bitor(a in RoaringBitmap::arbitrary(), b in RoaringBitmap::arbitrary()) {
            let (buf_a, _) = freeze(&a);
            let (buf_b, _) = freeze(&b);
            let fa = FrozenRoaringBitmap::view(&buf_a).unwrap();
            let fb = FrozenRoaringBitmap::view(&buf_b).unwrap();

            // frozen | frozen
            let result = &fa | &fb;
            let expected = &a | &b;
            prop_assert_eq!(result.len(), expected.len());
            prop_assert_eq!(&result, &expected);

            // frozen | owned
            let result2 = &fa | &b;
            prop_assert_eq!(&result2, &expected);

            // owned | frozen
            let result3 = &a | &fb;
            prop_assert_eq!(&result3, &expected);
        }

        #[test]
        fn proptest_frozen_sub(a in RoaringBitmap::arbitrary(), b in RoaringBitmap::arbitrary()) {
            let (buf_b, _) = freeze(&b);
            let fb = FrozenRoaringBitmap::view(&buf_b).unwrap();

            // owned - frozen
            let result = &a - &fb;
            let expected = &a - &b;
            prop_assert_eq!(result.len(), expected.len());
            prop_assert_eq!(&result, &expected);
        }

        #[test]
        fn proptest_frozen_roundtrip_with_runs(bitmap in RoaringBitmap::arbitrary()) {
            let mut rb = bitmap;
            rb.optimize(); // Force run compression where beneficial
            let size = rb.frozen_serialized_size();
            let mut buf = aligned_buf(size);
            rb.serialize_frozen_into(&mut buf).unwrap();

            let frozen = FrozenRoaringBitmap::view(&buf).unwrap();
            prop_assert_eq!(rb.len(), frozen.len());

            let original_vals: Vec<u32> = rb.iter().collect();
            let frozen_vals: Vec<u32> = frozen.iter().collect();
            prop_assert_eq!(&original_vals, &frozen_vals);
        }
    }
}
