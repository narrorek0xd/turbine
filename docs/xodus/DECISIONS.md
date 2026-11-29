# Decisions

## Framework conventions adopted by `turbine::xodus` (M0 review)

- **Edition 2024**, no workspace-level `[workspace.dependencies]`, no lints table, no `rust-toolchain`; dependencies declared directly in `crates/turbine/Cargo.toml`.
- **Module layout:** flat `foo.rs` files (no `mod.rs`). So the module is `src/xodus.rs` + `src/xodus/*.rs`, submodules with children follow the same pattern (`xodus/logfile.rs` + `xodus/logfile/mmap.rs`).
- **Errors:** `thiserror` 2; one enum per area in `src/error.rs`, aggregated by `TurbineError` with `#[from]` variants. `xodus::Error` stays a separate type in `xodus/error.rs`; `TurbineError::Xodus(#[from] xodus::Error)` exists only with the `xodus` feature.
- **Re-exports:** `lib.rs` declares `pub mod` for each area, re-exports the main types at the crate root and in `turbine::prelude`. `turbine::xodus` is reached as `turbine::xodus::...` (spec §0); its types are **not** added to the root or the prelude, so names like `Error`/`Result`/`Environment` do not collide with framework names.
- **Logging:** the framework uses the `log` facade (`log::info!` etc.), apps install `simple_logger`. `turbine::xodus` therefore uses `log`, **not** `tracing` (spec §3 lists `tracing`; the "use what the framework uses" rule wins). `log` is already a non-optional dependency, so nothing new is added.
- **Docs:** every public item has a `///` comment; module docs as `//!`. The framework does not use `docsrs`/`doc(cfg)`, so neither does `xodus` (spec §9 makes it conditional). `[package.metadata.docs.rs] all-features = true` is set so docs.rs would render the module.
- **No forbid(unsafe_code)** in the crate; `xodus.rs` has `#![deny(unsafe_code)]`, only `xodus/logfile/mmap.rs` has `#![allow(unsafe_code)]`.
- **Tests:** unit tests in `#[cfg(test)] mod tests` at the bottom of the file; integration tests in `crates/turbine/tests/*.rs`. Examples are `NN_name.rs` with a `//!` header, logging set up with `simple_logger`. The xodus example keeps the name required by the spec (`xodus_entity_store.rs`).
- **Threads:** the framework promises "no hidden background threads" (README, `lib.rs` docs). The Xodus GC thread is controlled by `EnvConfig::gc_enabled`, documented, and `env.gc()` gives manual control. The default stays `true` to match Xodus (spec §1.8); M6 revisits this if it clashes with the deterministic runtime.

## Build / dependency decisions

- **Reference version:** Xodus **3.1.108** / `release-3.1 @ 1fc4631` (see `REFERENCE.md`, confirmed by the owner).
- **Unchanged tree without the feature (verified 2026-11-29):** `cargo tree -p turbine -e normal,build,features` and `cargo tree --workspace -e normal,build,features` are byte-identical before and after M0 (snapshot in `cargo-tree-without-xodus.txt`). Dev-dependencies (`tempfile`, `proptest`, `pretty_assertions`) are new; Cargo cannot make dev-dependencies optional, and they never reach downstream users.
- **`parking_lot` 0.12, not 0.13:** 0.13 pulls `parking_lot_core 0.10`, which needs `libc ≥ 0.2.191`. Cargo resolves one `libc` for the whole lockfile, so that bumped `libc` for iceoryx2 even without the feature. 0.12 uses `parking_lot_core 0.9.12`, already in the lockfile; `libc` stays pinned at 0.2.189.
- **`smallvec` 1.15:** the latest version on crates.io is 2.0.0-beta; spec asks for the newest *stable*.
- **`nix`** is a `cfg(unix)` target dependency: every target platform is unix, and the `xd.lck` lock is `fcntl`-based.
- **`TurbineError::Xodus` variant:** behind `#[cfg(feature = "xodus")]`. `TurbineError` is not `#[non_exhaustive]`, so downstream crates that match on it exhaustively need a wildcard arm once some crate in the graph enables `xodus`. That is unavoidable with a feature-gated `From`; documented here.
- **Dev-dependencies `criterion` and `loom`** are added when first used (M5 for loom, M9 for criterion), so their large trees do not slow down every test build before then.
- **Fixtures project** (`tools/xodus-fixtures`): Gradle 8.14.4 wrapper, Kotlin 2.2.21, JVM toolchain 21 (auto-provisioned through foojay), `slf4j-simple` for Xodus logs. `kotlin-logging-jvm` is `compileOnly`, because Xodus' public classes extend `KLogging` but the POM scopes it as runtime.
- **Pre-existing lint debt:** `cargo clippy -D warnings` and `cargo fmt --check` already failed on `master` before M0 (`runtime.rs:266` collapsible_if, rustfmt diffs in `database.rs`, `lib.rs`, `runtime.rs`, `tests/integration_tests.rs`). Fixed in a separate, purely mechanical commit before M0, so every milestone can meet the acceptance gates.

## M1 — codec

- **`turbine::xodus::codec` is public.** The Environment API (spec §4.4) stores raw byte keys/values, so users need the bindings to build keys that sort correctly, just as Java users need `jetbrains.exodus.bindings`. It also lets the compatibility tests live in `tests/xodus_compat_codec.rs` as the spec requires. Free functions (`write_*`/`read_*` on `Vec<u8>`/`&[u8]`, `encode_*`/`decode_*` returning arrays) instead of a `ByteIterable` trait: slices already compare as unsigned bytes like `ByteIterableUtil.compare`, and a trait buys nothing yet. A key type with inline storage (`smallvec`) comes with the trees in M3.
- **Decoders are stricter than Java** on corrupted input: a varint that overflows 64 bits, a compressed length > 8 (or > 4 for ints), an array width outside 1..=8, or truncated input return `Error::Corrupted`, where Java would silently read garbage or throw `IndexOutOfBounds`. Valid Xodus data never trips these checks (all 785 Java vectors decode).
- **Inputs Java rejects** (zigzag overflow, negative values for unsigned floats) return `Error::InvalidArgument`. The vectors record these cases as `"hex": null` and the test asserts that Rust rejects exactly the same inputs.
- **`write_varint` accepts the full `u64`** (up to 10 bytes) although Java only produces values ≤ `i64::MAX`; the reader accepts anything that fits in 64 bits.
- **Strings** go through the `cesu8` crate (`to_java_cesu8` / `from_java_cesu8`). `read_str` returns a `Cow` that borrows when no re-encoding is needed (no allocation on the short-key read path, spec §6).
- **Vector format:** `crates/turbine/tests/fixtures/xodus/vectors.json`, generated by `./gradlew run --args="gen-vectors ../../crates/turbine/tests/fixtures/xodus/vectors.json"` in `tools/xodus-fixtures`. Floats are given as raw bits (`0x…`) so `-0.0` and NaN payloads survive JSON; two non-canonical NaNs check that Rust canonicalizes like Java. `serde_json` was added as a dev-dependency to read it.

## M2 — log reading

- **Reader API is internal** (`pub(crate) LogReader`, `Loggable`, `Geometry`). Its compatibility tests therefore live in `src/xodus/logfile/tests.rs` and read the same fixtures from `CARGO_MANIFEST_DIR`; public-API compatibility tests stay in `tests/xodus_compat_*.rs`.
- **Opening for read writes nothing.** Java rewrites `startup-metadata` on every open; the Rust reader only reads. The open/close metadata protocol is implemented with the writer (M5).
- **Page source:** non-last files are memory-mapped (`logfile::mmap`, the only `unsafe`); the last file is read with `pread` (`FileExt::read_exact_at`, `seek_read` on Windows) because it can still grow. Every page is hash-checked once and cached footer-less as `bytes::Bytes` in a `quick_cache` cache keyed by page address. Records inside one page are zero-copy slices of the cached page.
- **Cache budget:** new `EnvConfig::log_cache_bytes`, default 16 MiB (Java uses a share of the heap). At least 16 pages are always cached.
- **Partial last page:** accepted up to the end of the last hash-code record whose hash matches (Java keeps one commit less, see errata 13). Bytes after it are ignored with a `log::warn!`. Recovery that *truncates* the file comes with M5.
- **Page and file size are taken from `startup-metadata`** when present (Java warns and switches too); otherwise from `EnvConfig`.
- **Fixtures:** `tools/xodus-fixtures/gen-fixtures.sh` generates 12 environment scenarios plus `*.log.txt` (`dump-log`) and `*.dump.txt` (`dump`) into `crates/turbine/tests/fixtures/xodus/env` (≈3 MB committed; the largest are `multi-file` 0.7 MB and `big-records` 0.4 MB). Dumps run on a temporary copy, because opening with Java rewrites `startup-metadata`; `xd.lck` is not committed. In `dump`, byte strings over 64 bytes are written as `#<len>:<xxh64>`. The JDK 21 toolchain path comes from the `printJavaHome` Gradle task, so the script also works in CI. `lz4-java` is `compileOnly` (for XXHash64), runtime-scoped in the Xodus POM like `kotlin-logging`.
- **Known coverage gap:** no fixture has a record ending exactly at a page's footer; that boundary (`Geometry::normalize`) is covered by a unit test only.
