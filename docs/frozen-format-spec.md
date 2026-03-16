# CRoaring Frozen Format Specification

Analysis of the CRoaring frozen serialization format, based on reading:
- `CRoaring/src/roaring.c` (lines 2990-3267)
- `CRoaring/include/roaring/roaring.h` (lines 815-850)
- `CRoaring/include/roaring/roaring_array.h` (FROZEN_COOKIE = 13766)
- `CRoaring/include/roaring/roaring_types.h` (ROARING_FLAG_FROZEN = 0x2)

## Format Layout

The frozen format is a flat, contiguous byte buffer. The beginning **must be 32-byte aligned** (for SIMD operations on bitset containers).

```
Offset 0 (32-byte aligned):
+------------------------------------------------------------------+
| bitset_zone: uint64_t[1024 * num_bitset_containers]              |
|   - Raw u64[1024] arrays, one per bitset container               |
|   - 8192 bytes per bitset container                              |
|   - Naturally 8-byte aligned (starts at 32-byte aligned base)    |
+------------------------------------------------------------------+
| run_zone: rle16_t[total_runs_across_all_run_containers]          |
|   - Each rle16_t is (start: u16, length: u16) = 4 bytes          |
|   - Packed contiguously, no per-container headers                |
+------------------------------------------------------------------+
| array_zone: uint16_t[total_elements_across_all_array_containers] |
|   - Raw u16 value arrays, packed contiguously                    |
+------------------------------------------------------------------+
| key_zone: uint16_t[num_containers]                               |
|   - High 16 bits of each container (the container key)           |
+------------------------------------------------------------------+
| count_zone: uint16_t[num_containers]                             |
|   - For array containers: cardinality - 1                        |
|   - For bitset containers: cardinality - 1                       |
|   - For run containers: n_runs (NOT minus one)                   |
+------------------------------------------------------------------+
| typecode_zone: uint8_t[num_containers]                           |
|   - 1 = array, 2 = bitset, 3 = run                              |
+------------------------------------------------------------------+
| header: uint32_t                                                 |
|   - Bits 0-14: FROZEN_COOKIE (13766 = 0x35C6)                   |
|   - Bits 15-31: num_containers (17 bits, max 131071)             |
|   - NOTE: header may NOT be 4-byte aligned                       |
+------------------------------------------------------------------+
```

## Key Design Decisions in CRoaring

### 1. Data zones first, metadata last

The container data (bitset/run/array) is at the **beginning** of the buffer, and the metadata (keys, counts, typecodes, header) is at the **end**. This is intentional: "data and keys are kept close together because they are not accessed during deserialization. This may reduce IO in case of large mmaped bitmaps."

On deserialization, only the last `5*N + 4` bytes need to be read to parse the index. The actual container data is only touched when queried.

### 2. Alignment

- Buffer start must be 32-byte aligned (for SIMD operations on bitset data)
- Bitset containers are naturally 8-byte aligned since they start at the buffer base
- The 4-byte header at the very end is NOT guaranteed to be 4-byte aligned (read via memcpy)
- Array and run zones are 2-byte aligned (u16 elements)

### 3. No per-container headers

Unlike the standard Roaring format, containers don't have individual offset pointers. Instead, deserialization walks the typecodes+counts to compute each container's offset within its type-specific zone. This is O(N) but only touches metadata bytes.

### 4. Frozen flag prevents mutation

`ROARING_FLAG_FROZEN (0x2)` is set on the `roaring_array_t.flags`. When set:
- `roaring_bitmap_free()` skips `ra_clear()` (doesn't free containers individually)
- Instead, it frees the single arena allocation that holds all metadata structs
- The underlying buffer (mmap'd data) is NOT freed by the bitmap

### 5. Single arena allocation for metadata

`frozen_view()` allocates one block containing:
- `roaring_bitmap_t` struct
- `container_t*` pointer array (N pointers)
- N bitset/run/array container structs (metadata only, data pointers into the buffer)

Each container struct's data pointer points directly into the mmap'd buffer. No data is copied.

### 6. Endianness

The format is endian-sensitive. CRoaring explicitly warns: data written on a little-endian system cannot be read on a big-endian system. This is acceptable for our use case (x86-64 only).

## Size Calculation

```
size = sum(container_data_sizes) + 5 * num_containers + 4

where container_data_sizes:
  bitset: 8192 bytes (1024 * u64)
  run:    n_runs * 4 bytes (rle16_t)
  array:  cardinality * 2 bytes (u16)
```

## Deserialization (frozen_view) Algorithm

1. Check 32-byte alignment of buffer
2. Read header from last 4 bytes (via memcpy for alignment safety)
3. Validate FROZEN_COOKIE in lower 15 bits
4. Extract num_containers from upper 17 bits
5. Parse typecodes, counts, keys from end of buffer (before header)
6. Walk typecodes+counts to compute zone sizes, validate total equals buffer length
7. Allocate single arena for metadata structs
8. Walk containers, point each struct's data pointer into the appropriate zone offset

## Comparison with Standard Format

| Aspect | Standard | Frozen |
|--------|----------|--------|
| Alignment | None required | 32-byte aligned |
| Deserialization | Copies all data | Zero-copy (pointers into buffer) |
| Mutability | Full read-write | Read-only (buffer must not be modified) |
| Per-container offsets | Yes (for random access) | No (sequential walk) |
| Endian-safe | No (native endian) | No (native endian) |
| Container types in header | Bitset in cookie (runs) | Per-container typecode byte |

## roaring-rs Container Internals (for mapping)

The Rust `Store` enum has three variants matching CRoaring's three container types:

| CRoaring Type | Typecode | roaring-rs Type | Data Layout |
|--------------|----------|-----------------|-------------|
| array | 1 | `ArrayStore { vec: Vec<u16> }` | Heap-allocated Vec of sorted u16 values |
| bitset | 2 | `BitmapStore { len: u64, bits: Box<[u64; 1024]> }` | Heap-allocated 8KB array + cached cardinality |
| run | 3 | `IntervalStore` (vec of `Interval`) | Vec of (start, end) inclusive intervals |

The `Container` struct wraps a `Store` with a `key: u16`.

The `RoaringBitmap` struct holds a `Vec<Container>` sorted by key.

### Key observations for frozen format implementation:

1. **BitmapStore** already stores `Box<[u64; 1024]>` -- for frozen, we need `&[u64; 1024]` (borrowed from mmap)
2. **ArrayStore** stores `Vec<u16>` -- for frozen, we need `&[u16]` (borrowed from mmap)
3. **IntervalStore** stores a Vec of Interval structs -- for frozen, we need `&[Interval]` or `&[[u16; 2]]`
4. All read operations (contains, iter, len, AND, OR, etc.) only need shared references to the underlying data
5. Mutation operations (insert, remove, etc.) need owned data -- this is where CoW kicks in
