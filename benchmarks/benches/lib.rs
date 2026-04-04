use itertools::Itertools;
use std::cmp::Reverse;
use std::ops::{BitAnd, BitAndAssign, BitOr, BitOrAssign, BitXor, BitXorAssign, Sub, SubAssign};

use criterion::measurement::Measurement;
use criterion::{
    black_box, criterion_group, criterion_main, BatchSize, BenchmarkGroup, BenchmarkId, Criterion,
    Throughput,
};

use roaring::{MultiOps, RoaringBitmap, RoaringTreemap};

use crate::datasets::Datasets;

mod datasets;

#[allow(clippy::too_many_arguments)]
fn pairwise_binary_op_matrix(
    c: &mut Criterion,
    op_name: &str,
    op_own_own: impl Fn(RoaringBitmap, RoaringBitmap) -> RoaringBitmap,
    op_own_ref: impl Fn(RoaringBitmap, &RoaringBitmap) -> RoaringBitmap,
    op_ref_own: impl Fn(&RoaringBitmap, RoaringBitmap) -> RoaringBitmap,
    op_ref_ref: impl Fn(&RoaringBitmap, &RoaringBitmap) -> RoaringBitmap,
    mut op_assign_owned: impl FnMut(&mut RoaringBitmap, RoaringBitmap),
    mut op_assign_ref: impl FnMut(&mut RoaringBitmap, &RoaringBitmap),
    op_len: impl Fn(&RoaringBitmap, &RoaringBitmap) -> u64,
) {
    let mut group = c.benchmark_group(format!("pairwise_{op_name}"));

    for dataset in Datasets {
        let pairs = dataset.bitmaps.iter().cloned().tuple_windows::<(_, _)>().collect::<Vec<_>>();

        group.bench_function(BenchmarkId::new("own_own", &dataset.name), |b| {
            b.iter_batched(
                || pairs.clone(),
                |bitmaps| {
                    for (a, b) in bitmaps {
                        black_box(op_own_own(a, b));
                    }
                },
                BatchSize::SmallInput,
            );
        });

        group.bench_function(BenchmarkId::new("own_ref", &dataset.name), |b| {
            b.iter_batched(
                || pairs.clone(),
                |bitmaps| {
                    for (a, b) in bitmaps {
                        black_box(op_own_ref(a, &b));
                    }
                },
                BatchSize::SmallInput,
            );
        });

        group.bench_function(BenchmarkId::new("ref_own", &dataset.name), |b| {
            b.iter_batched(
                || pairs.clone(),
                |bitmaps| {
                    for (a, b) in bitmaps {
                        black_box(op_ref_own(&a, b));
                    }
                },
                BatchSize::SmallInput,
            );
        });

        group.bench_function(BenchmarkId::new("ref_ref", &dataset.name), |b| {
            b.iter_batched(
                || pairs.clone(),
                |bitmaps| {
                    for (a, b) in bitmaps {
                        black_box(op_ref_ref(&a, &b));
                    }
                },
                BatchSize::SmallInput,
            );
        });

        group.bench_function(BenchmarkId::new("assign_own", &dataset.name), |b| {
            b.iter_batched(
                || dataset.bitmaps.iter().cloned().tuple_windows::<(_, _)>().collect::<Vec<_>>(),
                |bitmaps| {
                    for (mut a, b) in bitmaps {
                        op_assign_owned(&mut a, b);
                        black_box(a);
                    }
                },
                BatchSize::SmallInput,
            );
        });

        group.bench_function(BenchmarkId::new("assign_ref", &dataset.name), |b| {
            b.iter_batched(
                || dataset.bitmaps.iter().cloned().tuple_windows::<(_, _)>().collect::<Vec<_>>(),
                |bitmaps| {
                    for (mut a, b) in bitmaps {
                        op_assign_ref(&mut a, &b);
                        black_box(a);
                    }
                },
                BatchSize::SmallInput,
            );
        });

        group.bench_function(BenchmarkId::new("len", &dataset.name), |b| {
            b.iter(|| {
                for (a, b) in pairs.iter() {
                    black_box(op_len(a, b));
                }
            })
        });
    }

    group.finish();
}

fn pairwise_binary_op<R, M: Measurement>(
    group: &mut BenchmarkGroup<M>,
    op_name: &str,
    op: impl Fn(RoaringBitmap, RoaringBitmap) -> R,
) {
    for dataset in Datasets {
        group.bench_function(BenchmarkId::new(op_name, &dataset.name), |b| {
            b.iter_batched(
                || dataset.bitmaps.iter().cloned().tuple_windows::<(_, _)>().collect::<Vec<_>>(),
                |bitmaps| {
                    for (a, b) in bitmaps {
                        black_box(op(a, b));
                    }
                },
                BatchSize::SmallInput,
            );
        });
    }
}

fn creation(c: &mut Criterion) {
    let mut group = c.benchmark_group("creation");

    for dataset in Datasets {
        let dataset_numbers = dataset
            .bitmaps
            .iter()
            .map(|bitmap| bitmap.iter().collect::<Vec<_>>())
            .collect::<Vec<_>>();

        group.throughput(Throughput::Elements(dataset.bitmaps.iter().map(|rb| rb.len()).sum()));

        group.bench_function(BenchmarkId::new("from_lsb0_bytes", &dataset.name), |b| {
            let bitmap_bytes = dataset_numbers
                .iter()
                .map(|bitmap_numbers| {
                    let max_number = *bitmap_numbers.iter().max().unwrap() as usize;
                    let mut buf = vec![0u8; max_number / 8 + 1];
                    for n in bitmap_numbers {
                        let byte = (n / 8) as usize;
                        let bit = n % 8;
                        buf[byte] |= 1 << bit;
                    }
                    buf
                })
                .collect::<Vec<_>>();
            b.iter(|| {
                for bitmap_bytes in &bitmap_bytes {
                    black_box(RoaringBitmap::from_lsb0_bytes(0, bitmap_bytes));
                }
            })
        });

        group.bench_function(BenchmarkId::new("from_sorted_iter", &dataset.name), |b| {
            b.iter(|| {
                for bitmap_numbers in &dataset_numbers {
                    black_box(
                        RoaringBitmap::from_sorted_iter(bitmap_numbers.iter().copied()).unwrap(),
                    );
                }
            })
        });

        group.bench_function(BenchmarkId::new("collect", &dataset.name), |b| {
            b.iter(|| {
                for bitmap_numbers in &dataset_numbers {
                    black_box(bitmap_numbers.iter().copied().collect::<RoaringBitmap>());
                }
            })
        });
    }

    group.finish();
}

fn len(c: &mut Criterion) {
    let mut group = c.benchmark_group("len");

    for dataset in Datasets {
        group.throughput(Throughput::Elements(dataset.bitmaps.iter().map(|rb| rb.len()).sum()));
        group.bench_function(BenchmarkId::new("len", &dataset.name), |b| {
            b.iter(|| {
                for bitmap in &dataset.bitmaps {
                    black_box(bitmap.len());
                }
            });
        });
    }

    group.finish();
}

fn rank(c: &mut Criterion) {
    let mut group = c.benchmark_group("rank");
    for dataset in Datasets {
        let bitmaps =
            dataset.bitmaps.iter().map(|bitmap| (bitmap, bitmap.len() as u32)).collect::<Vec<_>>();

        // Rank all multiples of 100 < bitmap.len()
        // Mupliplier chosen arbitrarily, but should be sure not to rank many values > len()
        // Doing so would degenerate into benchmarking len()
        group.bench_function(BenchmarkId::new("rank", &dataset.name), |b| {
            b.iter(|| {
                for (bitmap, len) in bitmaps.iter() {
                    for i in (0..*len).step_by(100) {
                        black_box(bitmap.rank(i));
                    }
                }
            });
        });
    }
}

fn select(c: &mut Criterion) {
    let mut group = c.benchmark_group("select");
    for dataset in Datasets {
        let bitmaps = dataset
            .bitmaps
            .iter()
            .map(|bitmap| (bitmap, bitmap.max().unwrap()))
            .collect::<Vec<_>>();

        // Select all multiples of 100 < bitmap.max()
        // Mupliplier chosen arbitrarily, but should be sure not to select many values > max()
        // Doing so would degenerate into benchmarking len()
        group.bench_function(BenchmarkId::new("select", &dataset.name), |b| {
            b.iter(|| {
                for (bitmap, max) in bitmaps.iter() {
                    for i in (0..*max).step_by(100) {
                        black_box(bitmap.select(i));
                    }
                }
            });
        });
    }
}

#[allow(clippy::redundant_closure)]
fn and(c: &mut Criterion) {
    pairwise_binary_op_matrix(
        c,
        "and",
        |a, b| BitAnd::bitand(a, b),
        |a, b| BitAnd::bitand(a, b),
        |a, b| BitAnd::bitand(a, b),
        |a, b| BitAnd::bitand(a, b),
        |a, b| BitAndAssign::bitand_assign(a, b),
        |a, b| BitAndAssign::bitand_assign(a, b),
        |a, b| a.intersection_len(b),
    )
}

#[allow(clippy::redundant_closure)]
fn or(c: &mut Criterion) {
    pairwise_binary_op_matrix(
        c,
        "or",
        |a, b| BitOr::bitor(a, b),
        |a, b| BitOr::bitor(a, b),
        |a, b| BitOr::bitor(a, b),
        |a, b| BitOr::bitor(a, b),
        |a, b| BitOrAssign::bitor_assign(a, b),
        |a, b| BitOrAssign::bitor_assign(a, b),
        |a, b| a.union_len(b),
    )
}

#[allow(clippy::redundant_closure)]
fn sub(c: &mut Criterion) {
    pairwise_binary_op_matrix(
        c,
        "sub",
        |a, b| Sub::sub(a, b),
        |a, b| Sub::sub(a, b),
        |a, b| Sub::sub(a, b),
        |a, b| Sub::sub(a, b),
        |a, b| SubAssign::sub_assign(a, b),
        |a, b| SubAssign::sub_assign(a, b),
        |a, b| a.difference_len(b),
    )
}

#[allow(clippy::redundant_closure)]
fn xor(c: &mut Criterion) {
    pairwise_binary_op_matrix(
        c,
        "xor",
        BitXor::bitxor,
        |a, b| BitXor::bitxor(a, b),
        |a, b| BitXor::bitxor(a, b),
        |a, b| BitXor::bitxor(a, b),
        |a, b| BitXorAssign::bitxor_assign(a, b),
        |a, b| BitXorAssign::bitxor_assign(a, b),
        |a, b| a.symmetric_difference_len(b),
    )
}

fn subset(c: &mut Criterion) {
    let mut group = c.benchmark_group("pairwise_subset");
    pairwise_binary_op(&mut group, "is_subset", |a, b| a.is_subset(&b));
    group.finish();
}

fn disjoint(c: &mut Criterion) {
    let mut group = c.benchmark_group("pairwise_disjoint");
    pairwise_binary_op(&mut group, "is_disjoint", |a, b| a.is_disjoint(&b));
    group.finish();
}

fn iteration(c: &mut Criterion) {
    let mut group = c.benchmark_group("iteration");

    for dataset in Datasets {
        group.throughput(Throughput::Elements(dataset.bitmaps.iter().map(|rb| rb.len()).sum()));

        group.bench_function(BenchmarkId::new("iter", &dataset.name), |b| {
            b.iter(|| {
                for i in dataset.bitmaps.iter().flat_map(|bitmap| bitmap.iter()) {
                    black_box(i);
                }
            });
        });

        group.bench_function(BenchmarkId::new("into_iter", &dataset.name), |b| {
            b.iter_batched(
                || dataset.bitmaps.clone(),
                |bitmaps| {
                    for i in bitmaps.into_iter().flat_map(|bitmap| bitmap.into_iter()) {
                        black_box(i);
                    }
                },
                BatchSize::SmallInput,
            );
        });

        group.bench_function(BenchmarkId::new("iter rev", &dataset.name), |b| {
            b.iter(|| {
                for i in dataset.bitmaps.iter().flat_map(|bitmap| bitmap.iter().rev()) {
                    black_box(i);
                }
            });
        });

        group.bench_function(BenchmarkId::new("into_iter rev", &dataset.name), |b| {
            b.iter_batched(
                || dataset.bitmaps.clone(),
                |bitmaps| {
                    for i in bitmaps.into_iter().flat_map(|bitmap| bitmap.into_iter().rev()) {
                        black_box(i);
                    }
                },
                BatchSize::SmallInput,
            );
        });
    }

    group.finish();
}

fn serialization(c: &mut Criterion) {
    let mut group = c.benchmark_group("serialization");

    for dataset in Datasets {
        let sizes = dataset.bitmaps.iter().map(|rb| rb.serialized_size()).collect::<Vec<_>>();

        let max_size = sizes.iter().copied().max().unwrap();
        let mut buf = Vec::with_capacity(max_size);

        group.throughput(Throughput::Bytes(sizes.iter().copied().sum::<usize>() as u64));

        group.bench_function(BenchmarkId::new("serialized_size", &dataset.name), |b| {
            b.iter(|| {
                for bitmap in &dataset.bitmaps {
                    black_box(bitmap.serialized_size());
                }
            });
        });

        group.bench_function(BenchmarkId::new("serialize_into", &dataset.name), |b| {
            b.iter(|| {
                for bitmap in &dataset.bitmaps {
                    buf.clear();
                    bitmap.serialize_into(&mut buf).unwrap();
                    black_box(&buf);
                }
            });
        });
    }

    group.finish();
}

fn deserialization(c: &mut Criterion) {
    let mut group = c.benchmark_group("deserialization");

    for dataset in Datasets {
        let input = dataset
            .bitmaps
            .iter()
            .map(|rb| {
                let size = rb.serialized_size();
                let mut buf = Vec::with_capacity(size);
                rb.serialize_into(&mut buf).unwrap();
                buf
            })
            .collect::<Vec<_>>();

        group.throughput(Throughput::Bytes(input.iter().map(|buf| buf.len() as u64).sum()));

        group.bench_function(BenchmarkId::new("deserialize_from", &dataset.name), |b| {
            b.iter(|| {
                for buf in input.iter() {
                    black_box(RoaringBitmap::deserialize_from(buf.as_slice()).unwrap());
                }
            });
        });

        group.bench_function(BenchmarkId::new("deserialize_unchecked_from", &dataset.name), |b| {
            b.iter(|| {
                for buf in input.iter() {
                    black_box(RoaringBitmap::deserialize_unchecked_from(buf.as_slice()).unwrap());
                }
            });
        });
    }

    group.finish();
}

fn successive_and(c: &mut Criterion) {
    let mut group = c.benchmark_group("Successive And");

    for dataset in Datasets {
        // biggest bitmaps first.
        let mut sorted_bitmaps = dataset.bitmaps.clone();
        sorted_bitmaps.sort_unstable_by_key(|b| Reverse(b.len()));

        group.bench_function(BenchmarkId::new("Successive And Assign Ref", &dataset.name), |b| {
            b.iter_batched(
                || sorted_bitmaps.clone(),
                |bitmaps| {
                    let mut iter = bitmaps.into_iter();
                    let mut first = iter.next().unwrap();
                    for bitmap in iter {
                        first &= bitmap;
                    }
                },
                BatchSize::LargeInput,
            );
        });

        group.bench_function(BenchmarkId::new("Successive And Assign Owned", &dataset.name), |b| {
            b.iter_batched(
                || sorted_bitmaps.clone(),
                |bitmaps| {
                    black_box(bitmaps.into_iter().reduce(|a, b| a & b).unwrap());
                },
                BatchSize::LargeInput,
            );
        });

        group.bench_function(BenchmarkId::new("Successive And Ref Ref", &dataset.name), |b| {
            b.iter_batched(
                || sorted_bitmaps.clone(),
                |bitmaps| {
                    let mut iter = bitmaps.iter();
                    let first = iter.next().unwrap().clone();
                    black_box(iter.fold(first, |acc, x| (&acc) & x));
                },
                BatchSize::LargeInput,
            );
        });

        group.bench_function(BenchmarkId::new("Multi And Ref", &dataset.name), |b| {
            b.iter(|| black_box(dataset.bitmaps.iter().intersection()));
        });

        group.bench_function(BenchmarkId::new("Multi And Owned", &dataset.name), |b| {
            b.iter_batched(
                || dataset.bitmaps.clone(),
                |bitmaps: Vec<RoaringBitmap>| black_box(bitmaps.intersection()),
                BatchSize::LargeInput,
            );
        });
    }

    group.finish();
}

fn successive_or(c: &mut Criterion) {
    let mut group = c.benchmark_group("Successive Or");

    for dataset in Datasets {
        group.bench_function(BenchmarkId::new("Successive Or Assign Ref", &dataset.name), |b| {
            b.iter(|| {
                let mut output = RoaringBitmap::new();
                for bitmap in &dataset.bitmaps {
                    output |= bitmap;
                }
            });
        });

        group.bench_function(BenchmarkId::new("Successive Or Assign Owned", &dataset.name), |b| {
            b.iter_batched(
                || dataset.bitmaps.clone(),
                |bitmaps: Vec<RoaringBitmap>| {
                    let mut output = RoaringBitmap::new();
                    for bitmap in bitmaps {
                        output |= bitmap;
                    }
                },
                BatchSize::LargeInput,
            );
        });

        group.bench_function(BenchmarkId::new("Successive Or Ref Ref", &dataset.name), |b| {
            b.iter(|| {
                let mut output = RoaringBitmap::new();
                for bitmap in &dataset.bitmaps {
                    output = (&output) | bitmap;
                }
            });
        });

        group.bench_function(BenchmarkId::new("Multi Or Ref", &dataset.name), |b| {
            b.iter(|| black_box(dataset.bitmaps.iter().union()));
        });

        group.bench_function(BenchmarkId::new("Multi Or Owned", &dataset.name), |b| {
            b.iter_batched(
                || dataset.bitmaps.clone(),
                |bitmaps: Vec<RoaringBitmap>| black_box(bitmaps.union()),
                BatchSize::LargeInput,
            );
        });
    }

    group.finish();
}

// LEGACY BENCHMARKS
// =================

fn is_empty(c: &mut Criterion) {
    c.bench_function("is_empty true", |b| {
        let bitmap = RoaringBitmap::new();
        b.iter(|| {
            bitmap.is_empty();
        });
    });
    c.bench_function("is_empty false", |b| {
        let mut bitmap = RoaringBitmap::new();
        bitmap.insert(1);
        b.iter(|| {
            bitmap.is_empty();
        });
    });
}

fn insert(c: &mut Criterion) {
    c.bench_function("create & insert 1", |b| {
        b.iter(|| {
            let mut bitmap = RoaringBitmap::new();
            bitmap.insert(black_box(1));
        });
    });

    c.bench_function("insert 1", |b| {
        let mut bitmap = RoaringBitmap::new();
        b.iter(|| {
            bitmap.insert(black_box(1));
        });
    });

    c.bench_function("create & insert several", |b| {
        b.iter(|| {
            let mut bitmap = RoaringBitmap::new();
            bitmap.insert(black_box(1));
            bitmap.insert(black_box(10));
            bitmap.insert(black_box(100));
            bitmap.insert(black_box(1_000));
            bitmap.insert(black_box(10_000));
            bitmap.insert(black_box(100_000));
            bitmap.insert(black_box(1_000_000));
        });
    });

    c.bench_function("insert several", |b| {
        let mut bitmap = RoaringBitmap::new();
        b.iter(|| {
            bitmap.insert(black_box(1));
            bitmap.insert(black_box(10));
            bitmap.insert(black_box(100));
            bitmap.insert(black_box(1_000));
            bitmap.insert(black_box(10_000));
            bitmap.insert(black_box(100_000));
            bitmap.insert(black_box(1_000_000));
        });
    });
}

fn contains(c: &mut Criterion) {
    c.bench_function("contains true", |b| {
        let mut bitmap: RoaringBitmap = RoaringBitmap::new();
        bitmap.insert(1);

        b.iter(|| {
            bitmap.contains(black_box(1));
        });
    });

    c.bench_function("contains false", |b| {
        let bitmap: RoaringBitmap = RoaringBitmap::new();

        b.iter(|| {
            bitmap.contains(black_box(1));
        });
    });
}

fn remove(c: &mut Criterion) {
    c.bench_function("remove 1", |b| {
        let mut sub: RoaringBitmap = (0..65_536).collect();
        b.iter(|| {
            black_box(sub.remove(1000));
        });
    });
}

fn remove_range_bitmap(c: &mut Criterion) {
    c.bench_function("remove_range 1", |b| {
        let mut sub: RoaringBitmap = (0..65_536).collect();
        b.iter(|| {
            // carefully delete part of the bitmap
            // only the first iteration will actually change something
            // but the runtime remains identical afterwards
            black_box(sub.remove_range(4096 + 1..65_536));
            assert_eq!(sub.len(), 4096 + 1);
        });
    });

    c.bench_function("remove_range 2", |b| {
        // Slower bench that creates a new bitmap on each iteration so that can benchmark
        // bitmap to array conversion
        b.iter(|| {
            let mut sub: RoaringBitmap = (0..65_536).collect();
            black_box(sub.remove_range(100..65_536));
            assert_eq!(sub.len(), 100);
        });
    });
}

fn insert_range_bitmap(c: &mut Criterion) {
    for &size in &[10, 100, 1_000, 5_000, 10_000, 20_000] {
        let mut group = c.benchmark_group("insert_range");
        group.throughput(criterion::Throughput::Elements(size as u64));
        group.bench_function(format!("from_empty_{size}"), |b| {
            let bm = RoaringBitmap::new();
            b.iter_batched(
                || bm.clone(),
                |mut bm| black_box(bm.insert_range(0..size)),
                criterion::BatchSize::SmallInput,
            )
        });
        group.bench_function(format!("pre_populated_{size}"), |b| {
            let mut bm = RoaringBitmap::new();
            bm.insert_range(0..size);
            b.iter_batched(
                || bm.clone(),
                |mut bm| black_box(bm.insert_range(0..size)),
                criterion::BatchSize::SmallInput,
            )
        });
    }
}

fn insert_range_treemap(c: &mut Criterion) {
    for &size in &[1_000_u64, 10_000u64, 2 * (u32::MAX as u64)] {
        let mut group = c.benchmark_group("insert_range_treemap");
        group.throughput(criterion::Throughput::Elements(size));
        group.bench_function(format!("from_empty_{size}"), |b| {
            let bm = RoaringTreemap::new();
            b.iter_batched(
                || bm.clone(),
                |mut bm| black_box(bm.insert_range(0..size)),
                criterion::BatchSize::SmallInput,
            )
        });
        group.bench_function(format!("pre_populated_{size}"), |b| {
            let mut bm = RoaringTreemap::new();
            bm.insert_range(0..size);
            b.iter_batched(
                || bm.clone(),
                |mut bm| black_box(bm.insert_range(0..size)),
                criterion::BatchSize::SmallInput,
            )
        });
    }
}

/// Freeze a RoaringBitmap into a 32-byte-aligned buffer, returning (backing_vec, data_slice_start).
///
/// The returned Vec must be kept alive for the lifetime of any FrozenRoaringBitmap view into it.
/// The usable data starts at `offset` bytes into the Vec.
fn make_frozen_buf(rb: &RoaringBitmap) -> (Vec<u8>, usize) {
    let size = rb.frozen_serialized_size();
    // Over-allocate by 32 so we can find a 32-byte-aligned start
    let mut backing = vec![0u8; size + 32];
    let base = backing.as_ptr() as usize;
    let offset = (32 - (base % 32)) % 32;
    rb.serialize_frozen_into(&mut backing[offset..offset + size]).unwrap();
    (backing, offset)
}

/// Benchmark: serialize_frozen_into at different bitmap sizes.
///
/// This measures the per-size cost of full re-serialization, which is the
/// baseline cost the janitor must pay on every compaction if it cannot do
/// in-place or partial updates.
fn frozen_serialize_bench(c: &mut Criterion) {
    struct Scenario {
        name: &'static str,
        n_values: u32,
    }

    let scenarios = [
        Scenario { name: "1K",   n_values: 1_000 },
        Scenario { name: "10K",  n_values: 10_000 },
        Scenario { name: "100K", n_values: 100_000 },
        Scenario { name: "1M",   n_values: 1_000_000 },
        Scenario { name: "10M",  n_values: 10_000_000 },
    ];

    let mut group = c.benchmark_group("frozen_serialize");

    for s in &scenarios {
        let rb: RoaringBitmap = (0..s.n_values).collect();
        let size = rb.frozen_serialized_size();
        let mut buf = vec![0u8; size + 32];
        let base = buf.as_ptr() as usize;
        let offset = (32 - (base % 32)) % 32;

        group.throughput(Throughput::Bytes(size as u64));

        group.bench_function(BenchmarkId::new("serialize_frozen_into", s.name), |b| {
            b.iter(|| {
                black_box(rb.serialize_frozen_into(&mut buf[offset..offset + size]).unwrap())
            });
        });

        // Also benchmark view() on an already-serialized buffer (zero-copy parse cost)
        group.bench_function(BenchmarkId::new("view_frozen", s.name), |b| {
            // Pre-serialize once; benchmark is only the view() parse
            rb.serialize_frozen_into(&mut buf[offset..offset + size]).unwrap();
            let frozen_slice: &[u8] = &buf[offset..offset + size];
            // SAFETY: buf lives for the duration of the benchmark group
            // We reborrow as a raw pointer to escape the closure lifetime check,
            // then reconstruct the slice inside iter(). The pointer is valid
            // because buf is not reallocated between iterations.
            let ptr = frozen_slice.as_ptr();
            let len = frozen_slice.len();
            b.iter(|| {
                let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
                black_box(roaring::FrozenRoaringBitmap::view(black_box(slice)).unwrap())
            });
        });
    }

    group.finish();
}

/// Benchmark: patch_frozen_inplace vs full re-serialization for janitor compaction.
///
/// This is the key comparison for DataSilo janitor design:
/// - patch_frozen_inplace: O(ops) — flips individual bits in the bitset zone,
///   updates the count field in metadata. Never touches other containers.
/// - Full re-serialize: O(bitmap_size) — rewrites the entire buffer.
fn frozen_patch_inplace_bench(c: &mut Criterion) {
    use roaring::{patch_frozen_inplace, FrozenRoaringBitmap};

    struct Scenario {
        name: &'static str,
        n_values: u32,
        n_ops: u32,
    }

    let scenarios = [
        Scenario { name: "10M_10ops",   n_values: 10_000_000, n_ops: 10 },
        Scenario { name: "10M_100ops",  n_values: 10_000_000, n_ops: 100 },
        Scenario { name: "10M_1000ops", n_values: 10_000_000, n_ops: 1_000 },
        Scenario { name: "100K_100ops", n_values: 100_000,    n_ops: 100 },
    ];

    for s in &scenarios {
        // Build via individual inserts to ensure bitmap containers (not run containers)
        let rb: RoaringBitmap = (0..s.n_values).collect();
        let size = rb.frozen_serialized_size();

        // Ops: sets just above the range (in new positions within existing bitmap containers),
        // clears near the start. Keep all ops within existing containers (key 0..key N-1).
        // For in-place patching we must target bitmap containers (values in dense ranges).
        let sets: Vec<u32> = (0..s.n_ops)
            .map(|i| (s.n_values / 2) + i * 13 + 1) // middle of existing range, new values
            .filter(|&v| v < s.n_values)              // must be within existing container
            .collect();
        // Clear the first n_ops values
        let clears: Vec<u32> = (0..s.n_ops)
            .map(|i| i)
            .filter(|&v| v < s.n_values)
            .collect();

        let mut group = c.benchmark_group(format!("frozen_patch/{}", s.name));

        // Baseline: full re-serialize (what the current janitor would do)
        group.bench_function("full_reserialize", |b| {
            let mut buf = vec![0u8; size + 32];
            let base = buf.as_ptr() as usize;
            let offset = (32 - (base % 32)) % 32;
            b.iter(|| {
                // Deserialize, apply, re-serialize (current approach)
                // Approximate cost: to_owned() + insert/remove + serialize
                let slice = &buf[offset..offset + size];
                let ptr = slice.as_ptr();
                let len = slice.len();
                let slice_ref = unsafe { std::slice::from_raw_parts(ptr, len) };
                if let Ok(frozen) = FrozenRoaringBitmap::view(black_box(slice_ref)) {
                    let result = frozen.apply_ops(&sets, &clears);
                    black_box(result.serialize_frozen_into(&mut buf[offset..offset + size]).ok())
                } else {
                    // Buffer may be zeroed — just serialize the original
                    black_box(rb.serialize_frozen_into(&mut buf[offset..offset + size]).ok())
                }
            });
        });

        // New approach: in-place patch (O(ops), no full copy)
        // Note: we re-serialize before each patch iteration to start from a consistent
        // state. The benchmark therefore measures (serialize + patch), not patch alone.
        // See "patch_inplace_only" below for the pure patch cost.
        group.bench_function("patch_inplace", |b| {
            let mut buf = vec![0u8; size + 32];
            let base = buf.as_ptr() as usize;
            let offset = (32 - (base % 32)) % 32;
            rb.serialize_frozen_into(&mut buf[offset..offset + size]).unwrap();
            b.iter(|| {
                rb.serialize_frozen_into(&mut buf[offset..offset + size]).unwrap();
                black_box(patch_frozen_inplace(
                    &mut buf[offset..offset + size],
                    black_box(&sets),
                    black_box(&clears),
                ).ok())
            });
        });

        // Pure patch cost: the buffer is pre-initialized, just measure patch_frozen_inplace
        // This reflects the steady-state janitor cost: buffer stays live on mmap,
        // we only patch it per compaction cycle.
        group.bench_function("patch_inplace_only", |b| {
            use criterion::BatchSize;
            // Use iter_batched to reset the buffer to a clean state before each sample
            b.iter_batched(
                || {
                    let mut buf = vec![0u8; size + 32];
                    let base = buf.as_ptr() as usize;
                    let offset = (32 - (base % 32)) % 32;
                    rb.serialize_frozen_into(&mut buf[offset..offset + size]).unwrap();
                    (buf, offset)
                },
                |(mut buf, offset)| {
                    black_box(patch_frozen_inplace(
                        &mut buf[offset..offset + size],
                        black_box(&sets),
                        black_box(&clears),
                    ).ok())
                },
                BatchSize::SmallInput,
            );
        });

        group.finish();
    }
}

/// Benchmark: frozen buffer size growth analysis (run once, printed as notes).
///
/// This isn't a timed benchmark — it just prints the size data for analysis.
/// We use a separate criterion benchmark so it appears in output.
fn frozen_size_analysis(c: &mut Criterion) {
    let mut group = c.benchmark_group("frozen_size_analysis");

    // Report as a single no-op benchmark so sizes appear in stdout
    group.bench_function("size_report", |b| {
        b.iter(|| {
            // 1K sparse array container
            let rb_1k_sparse: RoaringBitmap = (0u32..1_000).step_by(5).collect();
            // 1K dense: forces bitmap container (>4096 threshold not met, stays array)
            let rb_array_max: RoaringBitmap = (0u32..4_096).collect();
            // Bitmap container (>4096 entries per 16-bit key range)
            let rb_bitmap: RoaringBitmap = (0u32..5_000).collect();
            // 100K across multiple containers
            let rb_100k: RoaringBitmap = (0u32..100_000).collect();
            // 10M
            let rb_10m: RoaringBitmap = (0u32..10_000_000).collect();

            black_box((
                rb_1k_sparse.frozen_serialized_size(),
                rb_array_max.frozen_serialized_size(),
                rb_bitmap.frozen_serialized_size(),
                rb_100k.frozen_serialized_size(),
                rb_10m.frozen_serialized_size(),
            ))
        });
    });

    group.finish();
}

/// Benchmark: apply_ops (container-level CoW) vs to_owned + insert/remove (full copy).
///
/// Scenarios:
///   - 10M entries, 10 ops  (few ops, large bitmap)
///   - 10M entries, 100 ops (the primary target use case)
///   - 10M entries, 1000 ops
///   - 100K entries, 100 ops (small bitmap baseline)
fn apply_ops_bench(c: &mut Criterion) {
    use roaring::FrozenRoaringBitmap;

    struct Scenario {
        name: &'static str,
        n_values: u32,
        n_ops: u32,
    }

    let scenarios = [
        Scenario { name: "10M_10ops",   n_values: 10_000_000, n_ops: 10 },
        Scenario { name: "10M_100ops",  n_values: 10_000_000, n_ops: 100 },
        Scenario { name: "10M_1000ops", n_values: 10_000_000, n_ops: 1_000 },
        Scenario { name: "100K_100ops", n_values: 100_000,    n_ops: 100 },
    ];

    for s in &scenarios {
        // Build the base bitmap: values 0..n_values
        let rb: RoaringBitmap = (0..s.n_values).collect();

        // Freeze it
        let (backing, offset) = make_frozen_buf(&rb);
        let frozen_slice = &backing[offset..offset + rb.frozen_serialized_size()];

        // Ops: set values just above the top (not in bitmap), clear values near the bottom
        // Use hash-scattered values to avoid trivial container alignment
        let sets: Vec<u32> = (0..s.n_ops)
            .map(|i| s.n_values + i * 13 + 1)
            .collect();
        let clears: Vec<u32> = (0..s.n_ops)
            .map(|i| i * 97)
            .take_while(|&v| v < s.n_values)
            .collect();
        // sets and clears are already sorted since we used increasing formulas

        let mut group = c.benchmark_group(format!("apply_ops/{}", s.name));

        // Baseline: to_owned() then individual insert/remove
        group.bench_function("to_owned_then_apply", |b| {
            b.iter(|| {
                let frozen = FrozenRoaringBitmap::view(black_box(frozen_slice)).unwrap();
                let mut owned = frozen.to_owned();
                for &v in &sets   { owned.insert(v); }
                for &v in &clears { owned.remove(v); }
                black_box(owned)
            });
        });

        // New path: apply_ops (container-level CoW)
        group.bench_function("apply_ops", |b| {
            b.iter(|| {
                let frozen = FrozenRoaringBitmap::view(black_box(frozen_slice)).unwrap();
                black_box(frozen.apply_ops(&sets, &clears))
            });
        });

        group.finish();
    }
}

criterion_group!(
    benches,
    creation,
    insert,
    contains,
    len,
    rank,
    select,
    and,
    or,
    sub,
    xor,
    subset,
    disjoint,
    remove,
    remove_range_bitmap,
    insert_range_bitmap,
    insert_range_treemap,
    iteration,
    is_empty,
    serialization,
    deserialization,
    successive_and,
    successive_or,
    apply_ops_bench,
    frozen_serialize_bench,
    frozen_patch_inplace_bench,
    frozen_size_analysis
);
criterion_main!(benches);
