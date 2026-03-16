# Frozen Format Design for roaring-rs

## Problem Statement

We need to support zero-copy deserialization of roaring bitmaps from mmap'd buffers. This requires:

1. Container data types that can borrow from an external buffer OR own their data
2. All read operations must work transparently on both borrowed and owned data
3. Mutation triggers copy-on-write (CoW) to owned data
4. The mmap handle must outlive all borrowed bitmaps (lifetime safety)
5. Serialization to the frozen format for writing

## Design Option A: Enum-Based Store with Borrowed Variants

Add borrowed variants to the existing `Store` enum:

```rust
enum Store {
    Array(ArrayStore),
    Bitmap(BitmapStore),
    Run(IntervalStore),
    // New frozen variants:
    FrozenArray(FrozenArrayStore),
    FrozenBitmap(FrozenBitmapStore),
    FrozenRun(FrozenRunStore),
}
```

**Pros:** No lifetime parameter on RoaringBitmap, clear separation.
**Cons:** Doubles the match arms in every operation (currently ~50 match blocks). 3x3=9 cross-type combinations become 6x6=36. Completely impractical.

**Verdict: Rejected.**

## Design Option B: Cow-Based Data Within Existing Store Types

Make each store type internally use Cow-like storage:

```rust
enum BitmapData<'a> {
    Owned(Box<[u64; 1024]>),
    Borrowed(&'a [u64; 1024]),
}

struct BitmapStore<'a> {
    len: u64,
    bits: BitmapData<'a>,
}
```

**Pros:** All existing match arms work unchanged. Read operations call `.as_slice()` which works on both variants.
**Cons:** Lifetime parameter infects `Store<'a>`, `Container<'a>`, `RoaringBitmap<'a>`, and every user of the library. This is a breaking API change that forces all downstream code to add lifetime annotations.

**Verdict: Rejected for the general case. The lifetime virus is too disruptive.**

## Design Option C: Separate FrozenRoaringBitmap Type (Recommended)

Create a new `FrozenRoaringBitmap<'a>` type that borrows from a buffer and implements all read operations. The existing `RoaringBitmap` stays unchanged (always owned, no lifetime parameter).

```rust
/// A read-only roaring bitmap that borrows container data from a frozen-format buffer.
/// Created via `FrozenRoaringBitmap::view(buf)`.
/// The buffer must remain valid for the lifetime 'a.
pub struct FrozenRoaringBitmap<'a> {
    containers: Vec<FrozenContainer<'a>>,
}

struct FrozenContainer<'a> {
    key: u16,
    store: FrozenStore<'a>,
}

enum FrozenStore<'a> {
    Array(&'a [u16]),           // Points into array_zone
    Bitmap {
        len: u64,
        bits: &'a [u64; 1024],  // Points into bitset_zone
    },
    Run(&'a [[u16; 2]]),        // Points into run_zone (start, length pairs)
}
```

### Read operations

`FrozenRoaringBitmap` implements all read-only operations:
- `contains(u32) -> bool`
- `len() -> u64`
- `is_empty() -> bool`
- `iter() -> impl Iterator<Item = u32>`
- `min() -> Option<u32>`, `max() -> Option<u32>`
- `rank(u32) -> u64`, `select(u32) -> Option<u32>`

### Boolean operations between frozen and owned

We need `&FrozenRoaringBitmap AND &RoaringBitmap -> RoaringBitmap` etc. This is done via a trait:

```rust
/// Trait for types that can be used as a source in bitmap boolean operations.
pub trait RoaringBitmapView {
    fn containers(&self) -> &[impl ContainerView];
}

trait ContainerView {
    fn key(&self) -> u16;
    fn len(&self) -> u64;
    fn contains(&self, index: u16) -> bool;
    fn iter(&self) -> impl Iterator<Item = u16>;
    // ...
}
```

Alternatively, for simpler implementation: boolean ops on FrozenRoaringBitmap produce a new owned RoaringBitmap by iterating and materializing.

### Copy-on-write: `to_owned()`

```rust
impl FrozenRoaringBitmap<'_> {
    /// Convert to an owned RoaringBitmap, copying all data.
    pub fn to_owned(&self) -> RoaringBitmap { ... }
}
```

For BitDex's use case (AND/OR operations on bitmaps loaded from disk), we rarely need to mutate the loaded bitmaps. The frozen bitmap feeds into boolean ops that produce owned results.

### Serialization

```rust
impl RoaringBitmap {
    /// Returns the size in bytes of the frozen serialized output.
    pub fn frozen_serialized_size(&self) -> usize { ... }

    /// Serialize into frozen format. Buffer must be at least frozen_serialized_size() bytes.
    /// For mmap use, the buffer start should be 32-byte aligned.
    pub fn serialize_frozen_into(&self, buf: &mut [u8]) -> Result<(), Error> { ... }
}
```

### Deserialization

```rust
impl<'a> FrozenRoaringBitmap<'a> {
    /// Create a read-only bitmap view over a frozen-format buffer.
    /// Buffer must be 32-byte aligned and have been written by serialize_frozen_into().
    pub fn view(buf: &'a [u8]) -> Result<FrozenRoaringBitmap<'a>, Error> { ... }
}
```

## Implementation Plan

### Phase 1: Frozen serialization on RoaringBitmap

Add `frozen_serialized_size()` and `serialize_frozen_into()` to the existing `RoaringBitmap`. This is a non-breaking addition.

### Phase 2: FrozenStore read operations

Implement `FrozenStore<'a>` with:
- `contains(u16) -> bool`
- `len() -> u64`
- `min/max() -> Option<u16>`
- `iter() -> FrozenStoreIter<'a>`

For array containers: binary search on `&[u16]`.
For bitmap containers: bit test on `&[u64; 1024]`.
For run containers: binary search on `&[[u16; 2]]` run pairs.

### Phase 3: FrozenContainer and FrozenRoaringBitmap

Wire up the container and bitmap-level types. Implement `view()` deserialization.

### Phase 4: Cross-type boolean operations

Implement AND/OR/NOT between FrozenRoaringBitmap and RoaringBitmap. The simplest approach: always materialize the frozen side into the operation's output (which is always an owned RoaringBitmap).

For the hot-path AND operation (`&FrozenStore::Bitmap AND &Store::Bitmap`), we can operate directly on the borrowed `&[u64; 1024]` without copying, since AND produces a new `Box<[u64; 1024]>` anyway.

### Phase 5: Integration

Implement `From<&FrozenRoaringBitmap> for RoaringBitmap` (full clone to owned).

## Run Container Format Note

CRoaring stores runs as `(start: u16, length: u16)` where `end = start + length`.
roaring-rs stores runs as `Interval { start: u16, end: u16 }` (inclusive).

When reading from frozen format: `end = start + length`.
When writing to frozen format: `length = end - start`.

The in-memory `&[[u16; 2]]` representation directly maps the on-disk `(start, length)` pairs. Read operations on FrozenStore::Run must use `(pair[0], pair[0] + pair[1])` to get the inclusive range.

## Memory Layout and Alignment

For mmap integration:
- The mmap'd file must be 32-byte aligned (handled by the OS for page-aligned mappings)
- On Unix, `mmap()` returns page-aligned addresses (4KB or larger), which satisfies the 32-byte requirement
- On Windows, `MapViewOfFile` returns 64KB-aligned addresses

The FrozenRoaringBitmap holds references into the mmap'd region. The mmap handle (e.g., `memmap2::Mmap`) must be kept alive. In BitDex, the `BitmapFs` layer owns the Mmap handles and vends `FrozenRoaringBitmap` references.

## What We're Giving Up

1. **No mutation on frozen bitmaps** -- must call `to_owned()` first. This is fine for BitDex where loaded bitmaps feed into boolean ops.
2. **Duplicate API surface** -- FrozenRoaringBitmap has its own impl blocks for read operations. This is ~500 lines of code but straightforward.
3. **Run container format mismatch** -- CRoaring uses (start, length), roaring-rs uses (start, end). We handle the conversion in read operations, which adds one addition per run lookup. Negligible cost.
4. **No `no_std` support for frozen** -- mmap is inherently OS-dependent. The frozen format serialization could work in `no_std` but deserialization from mmap requires `std`.
