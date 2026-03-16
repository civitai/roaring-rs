# BitDex Integration Plan for Frozen Format

## Current BitDex Architecture

BitDex stores bitmaps on disk in the standard Roaring format (`.fpack` for filters, `.sort` for sort layers, `.roar` for alive). On load, bitmaps are fully deserialized into heap memory as `RoaringBitmap`, then wrapped in `Arc<RoaringBitmap>` for snapshot-based CoW.

Key constraint: all bitmaps in the engine are `Arc<RoaringBitmap>`. The ArcSwap snapshot model depends on this -- flush thread clones snapshots by bumping Arc refcounts, mutations use `Arc::make_mut()` for CoW.

## The Lifetime Problem

`FrozenRoaringBitmap<'a>` borrows from a buffer. To use it in BitDex's `Arc`-based model:

1. **Can't put `FrozenRoaringBitmap<'a>` in `Arc`** -- the lifetime prevents it from being `'static`
2. **Can't store the mmap handle in the same struct** -- self-referential borrow
3. **The mmap must outlive all frozen bitmaps** -- but bitmaps are in Arc-swapped snapshots that may live arbitrarily long

## Integration Options

### Option A: Load-time conversion (simplest, smallest win)

Use the frozen format on disk for faster serialization/deserialization, but convert to owned `RoaringBitmap` immediately on load:

```rust
// Write path: serialize as frozen (faster, smaller)
let size = bitmap.frozen_serialized_size();
let mut buf = vec![0u8; size];
bitmap.serialize_frozen_into(&mut buf)?;
fs::write(path, &buf)?;

// Read path: view frozen, then immediately to_owned()
let data = fs::read(path)?;  // or mmap
let frozen = FrozenRoaringBitmap::view(&data)?;
let owned = frozen.to_owned();
// owned is a regular RoaringBitmap, no lifetime issues
```

**Pro:** Zero architecture changes. Works today.
**Con:** Still copies all data into heap on every load. The "zero-copy" benefit is only during validation/parsing, not during query execution. May still be faster than standard deserialize due to simpler parsing.

### Option B: Mmap arena with leaked references (medium complexity)

Keep mmap handles alive for the lifetime of the process. Use `Box::leak` or a global arena to give frozen bitmaps `'static` lifetime:

```rust
struct MmapArena {
    maps: Vec<Mmap>,  // Kept alive for process lifetime
}

impl MmapArena {
    fn load_frozen(&mut self, path: &Path) -> &'static FrozenRoaringBitmap<'static> {
        let mmap = unsafe { Mmap::map(&File::open(path)?)? };
        let ptr = Box::into_raw(Box::new(mmap));
        let mmap_ref: &'static Mmap = unsafe { &*ptr };
        self.maps.push(unsafe { Box::from_raw(ptr) }); // track for cleanup
        let frozen = FrozenRoaringBitmap::view(mmap_ref)?;
        Box::leak(Box::new(frozen))
    }
}
```

**Pro:** True zero-copy queries. Bitmaps never leave mmap'd pages.
**Con:** Leaked memory until process exit. Complex unsafe code. Incompatible with bitmap mutation (any write triggers CoW into heap anyway).

### Option C: Dual-type engine (highest complexity, biggest win)

Modify the engine to work with both `Arc<RoaringBitmap>` (for mutable/hot bitmaps) and a frozen type (for read-only/cold bitmaps). This requires a trait-based approach:

```rust
enum AnyBitmap {
    Owned(Arc<RoaringBitmap>),
    Frozen { data: Arc<Mmap>, bitmap: FrozenRoaringBitmap<'???> },
}
```

Self-referential struct problem. Would need `ouroboros` or `self_cell` crate.

**Pro:** Maximum memory savings for cold bitmaps (no heap copies).
**Con:** Massive engine refactor. Every bitmap operation needs to handle both types. The ArcSwap snapshot model needs redesign.

### Option D: Frozen format for BitmapFs persistence only (recommended for v1)

Use the frozen format as the **on-disk format** for faster I/O, but keep the in-memory model unchanged:

1. **Write path**: Use `serialize_frozen_into()` instead of `serialize_into()` for `.fpack` and `.sort` files. The frozen format may be faster to write (simpler layout, less metadata overhead).

2. **Read path**: Use `mmap + FrozenRoaringBitmap::view() + to_owned()` instead of `fs::read + deserialize_from()`. Benefits:
   - Avoids double-buffering (mmap vs malloc+read)
   - Parsing is O(N containers) metadata walk, not O(data) stream parse
   - OS page cache works naturally with mmap

3. **Lazy loading**: For BitDex's lazy field loading, mmap the entire sort/filter pack file once, then call `view()` for individual bitmaps on demand. The OS page cache only faults in the pages actually touched.

This gives the I/O performance win without any engine architecture changes.

## Recommendation

Start with **Option D**: frozen format on disk, `to_owned()` on load. This gives immediate benefits:
- Faster serialization (flat buffer writes vs streaming)
- Faster deserialization (metadata-first parsing)
- Better mmap integration (aligned data, OS page cache friendly)

Defer Options B/C until benchmarks show that heap-copying the bitmap data is the bottleneck (unlikely at current scale -- the bottleneck is bitmap operations, not loading).

## File Format Changes

### Filter pack files (.fpack)

Current: `[u32 num_entries][index: N * (u64 value, u32 offset, u32 length)][packed standard roaring bitmaps]`

Proposed: Same header format, but each packed bitmap uses frozen format instead of standard format. The pack file itself is not frozen-format -- it's a container that holds frozen-format entries.

Alternatively, keep the current format and only change the `.sort` and `.roar` files, which each hold a single bitmap.

### Sort layer files (.sort)

Current: `[u8 num_layers][index: N * (u8 bit, u32 offset, u32 length)][packed standard roaring bitmaps]`

Same change: swap standard format for frozen format within the pack structure.

### System files (.roar)

Direct replacement: `alive.roar` becomes a single frozen-format file that can be mmap'd.

## Migration

Adding a magic number or version byte at the start of pack files allows detection of old vs new format. Or simply re-save on first load (happens naturally during snapshot save).
