# Benchmarks: Rust `turbine::entitystore` vs Java Xodus 3.1.108

Measured 2026-11-29 on an Apple M2 Max (96 GiB RAM, internal SSD, macOS),
`--release` Rust (`cargo bench`) and OpenJDK 21.0.13 (default JVM flags).

| Workload | Rust | Java | Rust / Java |
|---|---:|---:|---:|
| insert 100 000 entities × 5 properties (10 transactions of 10 000) | 1 776 ms | 1 202 ms | 1.48× |
| `find` by index × 1000, 100 hits each, results iterated | 11.8 ms | 8.6 ms | 1.37× |
| — same, Java `size()` only (counted without iterating) | — | 0.56 ms | |
| `find_range` + sort × 100, 1000 hits each, results iterated | 1 058 ms | 725 ms | 1.46× |
| read a 1 MiB file blob | 0.057 ms | 0.212 ms | 0.27× |

Lower is better; times are medians (Rust: criterion's estimate, 10 samples;
Java: median of 10–5000 rounds after 2–2000 warm-up rounds for the JIT).

## How to reproduce

```bash
cargo bench -p turbine --features entitystore --bench entitystore
```

```bash
cd tools/xodus-fixtures && ./gradlew -q installDist && JAVA_HOME="$(./gradlew -q printJavaHome)" build/install/xodus-fixtures/bin/xodus-fixtures bench
```

The workloads are identical (`crates/turbine/benches/entitystore.rs`,
`tools/xodus-fixtures/.../Bench.kt`):

- **Data:** 100 000 `Item` entities with `name = "item-<i>"` (string),
  `seq = i % 1000` (int), `value = (i·7919 mod 100 000) / 100` (double),
  `ts` (long), `group = i % 7` (int), plus one `Plan` entity with a 1 MiB blob.
- **find:** `find("Item", "seq", k)` for `k` in 0..1000.
- **range + sort:** `find_range("Item", "value", [10q, 10q + 10])` sorted by
  `seq`, for `q` in 0..100.
- Both sides run with the GC and the query cache off, so every query is
  evaluated; default durability (no `fsync` per commit).

## Reading the numbers

- **Insert** is dominated by tree updates and allocation. Rust also calls
  `sync_all` when a log file is full, which on macOS is `F_FULLFSYNC` (a real
  flush to the medium); Java's `FileChannel.force` is a plain `fsync`. That
  accounts for part of the gap on macOS and none on Linux.
- **find:** Java's `size()` on an equality query counts the duplicates of one
  key without visiting them; Rust's `count()` evaluates the result. Iterating
  the results, the two are within 1.4×. A counting fast path for leaf queries
  is a possible optimization.
- **range + sort:** both walk the sort property's value index once per
  query (Java's non-cached algorithm, which Rust reproduces for identical
  order). With its cache on, Java can switch to an in-memory sort for small
  inputs; Rust always uses the index walk.
- **Blob reads** are faster in Rust: a plain `File` read into a pre-sized
  buffer against Java's stream wrappers.

## Optimizations made while benchmarking (M9)

Profiling (`sample` on macOS) found two hot spots, both fixed without
behaviour changes (all compatibility tests unchanged):

| Change | find | range + sort | insert |
|---|---:|---:|---:|
| baseline | 27.8 ms | 1 560 ms | 2 624 ms |
| BTree cursor: `next_dup` steps inside the duplicates sub-tree; page path steps without copying itself | 11.6 ms | 1 057 ms | 2 590 ms |
| Patricia cursor shares in-memory nodes (`Arc`) instead of copying them per level | 11.8 ms | 1 058 ms | 1 776 ms |
