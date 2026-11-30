# Decisions

## Framework conventions adopted by `turbine::entitystore` (M0 review)

- **Edition 2024**, no workspace-level `[workspace.dependencies]`, no lints table, no `rust-toolchain`; dependencies declared directly in `crates/turbine/Cargo.toml`.
- **Module layout:** flat `foo.rs` files (no `mod.rs`). So the module is `src/entitystore.rs` + `src/entitystore/*.rs`, submodules with children follow the same pattern (`entitystore/logfile.rs` + `entitystore/logfile/mmap.rs`).
- **Errors:** `thiserror` 2; one enum per area in `src/error.rs`, aggregated by `TurbineError` with `#[from]` variants. `entitystore::Error` stays a separate type in `entitystore/error.rs`; `TurbineError::EntityStore(#[from] entitystore::Error)` exists only with the `entitystore` feature.
- **Re-exports:** `lib.rs` declares `pub mod` for each area, re-exports the main types at the crate root and in `turbine::prelude`. `turbine::entitystore` is reached as `turbine::entitystore::...` (spec §0); its types are **not** added to the root or the prelude, so names like `Error`/`Result`/`Environment` do not collide with framework names.
- **Logging:** the framework uses the `log` facade (`log::info!` etc.), apps install `simple_logger`. `turbine::entitystore` therefore uses `log`, **not** `tracing` (spec §3 lists `tracing`; the "use what the framework uses" rule wins). `log` is already a non-optional dependency, so nothing new is added.
- **Docs:** every public item has a `///` comment; module docs as `//!`. The framework does not use `docsrs`/`doc(cfg)`, so neither does `entitystore` (spec §9 makes it conditional). `[package.metadata.docs.rs] all-features = true` is set so docs.rs would render the module.
- **No forbid(unsafe_code)** in the crate; `entitystore.rs` has `#![deny(unsafe_code)]`, only `entitystore/logfile/mmap.rs` has `#![allow(unsafe_code)]`.
- **Tests:** unit tests in `#[cfg(test)] mod tests` at the bottom of the file; integration tests in `crates/turbine/tests/*.rs`. Examples are `NN_name.rs` with a `//!` header, logging set up with `simple_logger`. The entity store example is `entitystore.rs` (the spec named it `xodus_entity_store.rs`).
- **Threads:** the framework promises "no hidden background threads" (README, `lib.rs` docs). The Xodus GC thread is controlled by `EnvConfig::gc_enabled`, documented, and `env.gc()` gives manual control. The default stays `true` to match Xodus (spec §1.8); M6 revisits this if it clashes with the deterministic runtime.

## Build / dependency decisions

- **Reference version:** Xodus **3.1.108** / `release-3.1 @ 1fc4631` (see `REFERENCE.md`, confirmed by the owner).
- **Unchanged tree without the feature (verified 2026-11-29):** `cargo tree -p turbine -e normal,build,features` and `cargo tree --workspace -e normal,build,features` are byte-identical before and after M0 (snapshot in `cargo-tree-without-entitystore.txt`). Dev-dependencies (`tempfile`, `proptest`, `pretty_assertions`) are new; Cargo cannot make dev-dependencies optional, and they never reach downstream users.
- **`parking_lot` 0.12, not 0.13:** 0.13 pulls `parking_lot_core 0.10`, which needs `libc ≥ 0.2.191`. Cargo resolves one `libc` for the whole lockfile, so that bumped `libc` for iceoryx2 even without the feature. 0.12 uses `parking_lot_core 0.9.12`, already in the lockfile; `libc` stays pinned at 0.2.189.
- **`smallvec` 1.15:** the latest version on crates.io is 2.0.0-beta; spec asks for the newest *stable*.
- **`nix`** is a `cfg(unix)` target dependency: every target platform is unix, and the `xd.lck` lock is `fcntl`-based.
- **`TurbineError::EntityStore` variant:** behind `#[cfg(feature = "entitystore")]`. `TurbineError` is not `#[non_exhaustive]`, so downstream crates that match on it exhaustively need a wildcard arm once some crate in the graph enables `entitystore`. That is unavoidable with a feature-gated `From`; documented here.
- **Dev-dependencies `criterion` and `loom`** are added when first used (M5 for loom, M9 for criterion), so their large trees do not slow down every test build before then.
- **Fixtures project** (`tools/xodus-fixtures`): Gradle 8.14.4 wrapper, Kotlin 2.2.21, JVM toolchain 21 (auto-provisioned through foojay), `slf4j-simple` for Xodus logs. `kotlin-logging-jvm` is `compileOnly`, because Xodus' public classes extend `KLogging` but the POM scopes it as runtime.
- **Pre-existing lint debt:** `cargo clippy -D warnings` and `cargo fmt --check` already failed on `master` before M0 (`runtime.rs:266` collapsible_if, rustfmt diffs in `database.rs`, `lib.rs`, `runtime.rs`, `tests/integration_tests.rs`). Fixed in a separate, purely mechanical commit before M0, so every milestone can meet the acceptance gates.

## M1 — codec

- **`turbine::entitystore::codec` is public.** The Environment API (spec §4.4) stores raw byte keys/values, so users need the bindings to build keys that sort correctly, just as Java users need `jetbrains.exodus.bindings`. It also lets the compatibility tests live in `tests/entitystore_compat_codec.rs` as the spec requires. Free functions (`write_*`/`read_*` on `Vec<u8>`/`&[u8]`, `encode_*`/`decode_*` returning arrays) instead of a `ByteIterable` trait: slices already compare as unsigned bytes like `ByteIterableUtil.compare`, and a trait buys nothing yet. A key type with inline storage (`smallvec`) comes with the trees in M3.
- **Decoders are stricter than Java** on corrupted input: a varint that overflows 64 bits, a compressed length > 8 (or > 4 for ints), an array width outside 1..=8, or truncated input return `Error::Corrupted`, where Java would silently read garbage or throw `IndexOutOfBounds`. Valid Xodus data never trips these checks (all 785 Java vectors decode).
- **Inputs Java rejects** (zigzag overflow, negative values for unsigned floats) return `Error::InvalidArgument`. The vectors record these cases as `"hex": null` and the test asserts that Rust rejects exactly the same inputs.
- **`write_varint` accepts the full `u64`** (up to 10 bytes) although Java only produces values ≤ `i64::MAX`; the reader accepts anything that fits in 64 bits.
- **Strings** go through the `cesu8` crate (`to_java_cesu8` / `from_java_cesu8`). `read_str` returns a `Cow` that borrows when no re-encoding is needed (no allocation on the short-key read path, spec §6).
- **Vector format:** `crates/turbine/tests/fixtures/entitystore/vectors.json`, generated by `./gradlew run --args="gen-vectors ../../crates/turbine/tests/fixtures/entitystore/vectors.json"` in `tools/xodus-fixtures`. Floats are given as raw bits (`0x…`) so `-0.0` and NaN payloads survive JSON; two non-canonical NaNs check that Rust canonicalizes like Java. `serde_json` was added as a dev-dependency to read it.

## M2 — log reading

- **Reader API is internal** (`pub(crate) LogReader`, `Loggable`, `Geometry`). Its compatibility tests therefore live in `src/entitystore/logfile/tests.rs` and read the same fixtures from `CARGO_MANIFEST_DIR`; public-API compatibility tests stay in `tests/entitystore_compat_*.rs`.
- **Opening for read writes nothing.** Java rewrites `startup-metadata` on every open; the Rust reader only reads. The open/close metadata protocol is implemented with the writer (M5).
- **Page source:** non-last files are memory-mapped (`logfile::mmap`, the only `unsafe`); the last file is read with `pread` (`FileExt::read_exact_at`, `seek_read` on Windows) because it can still grow. Every page is hash-checked once and cached footer-less as `bytes::Bytes` in a `quick_cache` cache keyed by page address. Records inside one page are zero-copy slices of the cached page.
- **Cache budget:** new `EnvConfig::log_cache_bytes`, default 16 MiB (Java uses a share of the heap). At least 16 pages are always cached.
- **Partial last page:** accepted up to the end of the last hash-code record whose hash matches (Java keeps one commit less, see errata 13). Bytes after it are ignored with a `log::warn!`. Recovery that *truncates* the file comes with M5.
- **Page and file size are taken from `startup-metadata`** when present (Java warns and switches too); otherwise from `EnvConfig`.
- **Fixtures:** `tools/xodus-fixtures/gen-fixtures.sh` generates 12 environment scenarios plus `*.log.txt` (`dump-log`) and `*.dump.txt` (`dump`) into `crates/turbine/tests/fixtures/entitystore/env` (≈3 MB committed; the largest are `multi-file` 0.7 MB and `big-records` 0.4 MB). Dumps run on a temporary copy, because opening with Java rewrites `startup-metadata`; `xd.lck` is not committed. In `dump`, byte strings over 64 bytes are written as `#<len>:<xxh64>`. The JDK 21 toolchain path comes from the `printJavaHome` Gradle task, so the script also works in CI. `lz4-java` is `compileOnly` (for XXHash64), runtime-scoped in the Xodus POM like `kotlin-logging`.
- **Known coverage gap:** no fixture has a record ending exactly at a page's footer; that boundary (`Geometry::normalize`) is covered by a unit test only.

## M3 — trees

- **One cursor abstraction.** `tree::RawCursor` (first, last, step, step_no_dup, seek_range, seek_both_range, key, value) is implemented by `BTreeCursor` (with or without duplicates), `PatriciaCursor` and `PatriciaDupCursor`; `TreeCursor` wraps them in an enum and gives Java's `Cursor` semantics (`next`/`prev` position at the first/last pair when unpositioned, `seek_key`, `seek_range`, `seek_both`, `seek_both_range`, `next_dup`, `prev_dup`, `next_no_dup`, `prev_no_dup`, `last`). **A move that returns `false` leaves the cursor where it was** (restored from a clone; cursors only hold `Bytes` slices, so cloning is cheap).
- `prev_no_dup` lands on the *last* value of the previous key, like Java's `BTreeCursorDup.getPrevNoDup`. The BTree skips a whole duplicates sub-tree in one step; the Patricia duplicates cursor walks the composite keys (Java seeks instead; same result, revisit if profiling shows it matters).
- **No `Rc`/`Arc` in trees yet:** pages and nodes are parsed views over `bytes::Bytes` from the page cache, cursors borrow `&LogReader`. M4/M5 may switch the log handle to `Arc` once snapshots and the writer exist.
- **Store-name detection in the MetaTree** is stricter than Java's (errata 21). The internal `exodus.gc.up` store is hidden from `user_store_names` like in Java.
- **Tests:** the M3 compatibility tests live in `src/entitystore/env/tree_compat_tests.rs`, because locating a store's tree needs the MetaTree (`env` may depend on `tree`, not the other way round). They compare the Rust dump of every store with Java's `dump` for 14 fixtures, and check cursor semantics (reverse iteration, every seek, dup navigation) against the forward listing on 9 of them. A coverage test asserts that the fixtures really contain v1, sparse, bitset and complete Patricia children nodes.
- **New fixtures:** `patricia-v2` (`useVersion1Format = false`: bitset and complete children) and `patricia-sparse`. A sparse v2 node needs wide absolute addresses, so the scenario writes ~18 MiB, lets Java's own GC delete the old files and then writes the node. The fixture stays a single 1 MiB file whose log starts at 18 MiB, which also covers a log that does not start at address 0.
- `DatabaseRoot` and MetaTree parsing live in `env::meta` (read side only for now); `Environment` builds on them in M4.

## M4 — read-only Environment (public API)

Public types exported from `turbine::entitystore`: `Environment`, `Transaction`, `Store`, `StoreConfig`, `Cursor`, plus `Error::ReadOnly` (Java's `ReadonlyTransactionException`; `Error` is `#[non_exhaustive]`).

- **`Environment`** is `Send + Sync` and not `Clone` (share it with `Arc`, like a Java `Environment` instance). `open(path, EnvConfig)`, `location`, `config`, `begin_read_only_transaction`, `compute_in_read_only_transaction`, `open_store`, `store_exists`, `all_store_names`, `close`. Write-side methods (`begin_transaction`, `compute_in_transaction`, `execute_in_transaction`, `remove_store`, `truncate_store`) are added with the writer in M5 rather than exposed as stubs now.
- **One `Transaction<'env>` type** for read-only and read-write, like Java (`is_read_only()`); writes on a read-only one will fail with `Error::ReadOnly`. It pins an `Arc<Snapshot>` taken from an `ArcSwap` (no lock on the read path) and caches the opened MetaTree in a `OnceCell`. It is `!Send` (`PhantomData<*const ()>`, checked by a `compile_fail` doctest) because a snapshot belongs to the thread that took it, as in Java. Dropping it aborts it; `abort(self)` makes that explicit.
- **`Store`** is a cheap `Clone + Send + Sync` handle (name, structure id, tree kind, environment id), independent of transactions; every operation takes `&Transaction`. Using a store or transaction with another environment is an `Error::InvalidArgument` (process-unique environment ids).
- **`Cursor<'txn>`** is positional (Java semantics from M3), not an `Iterator`, because key and value are borrowed from the cursor; `next` keeps that name (the spec's and Java's) with a local `clippy::should_implement_trait` allow.
- **Values are returned as `Vec<u8>`** from `Store::get`; cursors expose `&[u8]` without copying.
- **`open_store` follows Java exactly** (errata 24). `env.readonly.emptyStores` (temporary empty stores in read-only transactions) is not implemented; a missing store in a read-only transaction is always `Error::ReadOnly`.
- **Opening never writes in M4** (no `xd.lck`, no metadata update); `EnvConfig::read_only` has no effect yet. The lock and the metadata open/close protocol come with the writer in M5.
- **Root discovery:** metadata root when the environment was closed correctly, otherwise a scan of the whole log for the last valid `DatabaseRoot` (errata 25). On the `crash` fixture Rust sees 50 keys where Java's recovery keeps 40 (errata 13).
- **`DatabaseRoot`, MetaTree and `Snapshot` stay internal** (`pub(crate)`); `MetaTree::store(name)` looks a store up directly by its `StringBinding` key.

## M5 — writing

- **Hybrid copy-on-write trees.** One representation for committed and uncommitted data: BTree pages and Patricia nodes are `Saved(address)`, parsed (`Imm`) or in memory (`Mem(Arc<…>)`, `Arc::make_mut`). Reading code is shared, a write transaction sees its own changes, and a cursor opened during a write transaction works on an O(1) snapshot of the tree (an `Arc` clone), so later writes in the same transaction do not disturb it.
- **Java's algorithms, not just its format.** Page splits (`size ≥ max`, split at half or at 7/8 when appending), merges (left neighbour, or right for the first child, if the sum is ≤ 7/8 max), root growth/collapse, reclaim flags and `tryWrite` at file boundaries, duplicate sub-tree back-references, Patricia save order and its put/delete rules are ported as in Java. Result: replaying the Java fixture scenarios through the Rust API produces **byte-identical** `.xd` and `startup-metadata` files (empty, BTree 1/127/128/129/10 000, duplicates, Patricia, Patricia duplicates). Patricia nodes are written with v1 children only (spec §2).
- **One writer at a time** (`parking_lot::Mutex`; a write transaction holds the guard for its lifetime, `begin_transaction` waits). No optimistic retry as in Java (spec §4.4). `begin_exclusive_transaction` is an alias.
- **Durability default follows Java** (`durable_write = false`, `sync_period_ms = 10_000`): a commit reaches the OS on return and the disk at the next sync; after a power cut the environment reopens at an earlier consistent commit. **For drones `durable_write = true` is recommended** (the kill-in-commit test checks that no acknowledged durable commit is lost). `full_file_readonly = true` like Java.
- **Failed commit:** the writer is marked broken (Java switches the log to read-only); further commits fail until the environment is reopened, which recovers to the last complete commit.
- **`Transaction::flush`** commits and keeps the transaction open on the new snapshot (Java `flush`); `commit` = flush + end.
- **Store write API:** `put` (replace, or add a value with duplicates), `add` (only if the key is absent), `delete` (key with all values), `delete_pair`. No mutable cursors (`deleteCurrent`) yet.
- **Recovery** runs only for environments not closed correctly: find the last valid root (scan), cut the files there (also bytes beyond the verified high address), complete the page. A read-only open never writes and takes no lock.
- **Lock:** POSIX `fcntl` record lock on `xd.lck` (same as Java's `FileChannel.tryLock`), plus an in-process registry because POSIX locks do not conflict within one process. Verified Java ↔ Rust in both directions.
- **Expired records** are collected (addresses) by the mutable trees but not used before the GC (M6).
- **Tests:** `tests/entitystore_env_write.rs` (byte-identical replays + semantics), `tests/entitystore_process.rs` (kill-in-commit: 10 kills in the normal run, 200 in the `#[ignore]` nightly test, which passed locally in 202 s; lock between processes), `tests/entitystore_compat_java.rs` behind `entitystore-java-compat` (Java reads a rich Rust environment with an identical dump, Java appends and Rust reads, Java recovers a crashed Rust environment — dropping the last durable commit exactly as errata 13 predicts —, locks both ways). `tools/xodus-fixtures` got `verify`, `append`, `lock-hold`, `try-open`.

## M6 — garbage collection

- **Same profile as Java, persisted the same way** (errata 34–36): free bytes per file in `exodus.gc.up`, updated by every commit from the expired-record list the trees already produce, loaded with Java's consistency rule and recomputed from the reachable records when inconsistent or missing, saved after each cleaning commit and on close. Java opening a Rust-collected environment reuses the profile (test `java_reuses_profile_after_rust_gc`, with the control `java_recomputes_missing_profile`).
- **File selection** is Java's `getFilesSortedByUtilization` (most free first, until total utilization reaches `gc_min_utilization`, never the newest `gc_file_min_age` files).
- **Reclaim by tree scan** (errata 37), not by reading the cleaned file record by record: `BTreeMut::reclaim` / `PatriciaMut::reclaim` mark every reachable page/node in `[file, file + size)` dirty, using the "children are older than parents" invariant to prune. All files of a cycle are cleaned in **one write transaction**, so the trees are walked once per store and file and the new commit is an ordinary commit (crash-safe through the normal recovery).
- **Deletion guard without locks:** every published snapshot carries a token; tokens are chained forward (`next: OnceLock<Arc<Token>>`), so a live snapshot keeps every newer token alive. A cleaned file stores a `Weak` to the token of the snapshot its cleaning transaction started from; it may be deleted once that `Weak` is dead (no snapshot old enough to read the file) and `gc_files_deletion_delay_ms` has passed. The read path stays an `ArcSwap` load.
- **`Environment::gc()` runs a cycle synchronously** and returns when it is done (Java's `gc()` only wakes the GC thread). Useful for tests and for applications that want to collect at a moment of their choosing. `suspend_gc` / `resume_gc` nest like Java's.
- **Background thread:** a plain `std::thread` (no async) started by `Environment::open` when `gc_enabled && gc_background_thread` (both default `true`, as in Java), running a cycle every `gc_run_period_ms`; it holds only a `Weak` to the environment and is stopped and joined by `close`/`Drop`. **Open point for M10:** the framework avoids hidden background threads; the node integration should probably set `gc_background_thread = false` and call `gc()` from its own scheduler — to be decided in the M10 proposal.
- **`EnvConfig` changes:** `gc_files_delta` (spec) replaced by Java's `gc_file_min_age` = 2; added `gc_min_utilization`, `gc_files_deletion_delay_ms`, `gc_run_period_ms`, `gc_background_thread`. `EnvConfig` is `#[non_exhaustive]`, so this is not a breaking change for code using `Default` + field assignment.
- **Read-only environments** never collect and never write the profile.
- **Tests:** `tests/entitystore_gc.rs` (file count drops by more than 3× after heavy overwriting and data stays intact across reopen; an old snapshot delays deletion of every file it can see; suspended GC does nothing; the background thread collects), plus the two Java tests above. `tools/xodus-fixtures verify-gc` opens a copy with Java's GC enabled and prints the dump from that single open.

## M7 — entity store

Public types exported from `turbine::entitystore`: `PersistentEntityStore`, `StoreTransaction`, `Entity`, `EntityId`, `EntityIterable` (+ `EntityIter`), `Blob`, `Value`, traits `PropertyValue` / `FromValue`.

- **Shape of section 5 kept**, with these changes: `PersistentEntityStore::with_environment(env, name, config)` in addition to `open`; `Entity::blob(name)` returns `Result<Option<Blob>>` (a missing blob is not an empty one), `Blob: Read` with `len` / `into_bytes`; blobs are set from `&[u8]` (`set_blob`), from a reader (`set_blob_from`) or a string (`set_blob_string` / `blob_string`, Java's format); `Entity::set` returns `bool` (changed or not), `get_value` reads any type, `properties()` / `link_names()` / `blob_names()` list them.
- **`Entity<'t, 's>` borrows the transaction** (`Copy`, cheap), so `mission.set(..)` needs no transaction argument as in the spec example; the transaction keeps its state in a `RefCell`. `StoreTransaction` is `!Send` like the environment transaction.
- **`Value`** (`#[non_exhaustive]`) covers the 9 Java types; `PropertyValue` / `FromValue` are implemented for `i8, i16, i32, i64, f32, f64, bool, String`, `&str` (write only), `Value` and `BTreeSet<T>` for ordered `T`. Sets of floats exist only as `Value::Set` (Rust floats are not `Ord`). String sets follow Java's case-insensitive `TreeSet` (errata 47).
- **`EntityIterable` is materialized in M7** (ids in a `Vec`) and becomes a lazy query plan in M8 without changing its signature; iterating yields `Result<Entity>` as in the spec example.
- **Sequences and dictionaries are read and written inside the write transaction** (Java keeps in-memory counters shared by all transactions and writes them at flush). Same bytes on disk; difference: ids used by an aborted transaction are reused, which is harmless because nothing referring to them was committed.
- **Tables** are opened lazily and cached per transaction; missing tables read as empty (errata 50); write operations create them like Java (errata 44).
- **Blob files**: written to `blob-tmp-dir` during the transaction, moved into place right after the log commit (or `flush`), deleted on abort/drop. Replaced or deleted blob files are removed synchronously after the commit (Java: asynchronous job). As in Java, a crash between the log commit and the move loses the new blob file (window: one `rename`).
- **New stores get the 8 settings** Java writes from scratch (errata 43), so Java's `applyRefactorings` finds nothing to do (no refactoring is logged when Java opens a Rust store).
- **Incoming links of deleted entities stay** (errata 45), as in Java.
- **Read-only environments** open the store without writing anything (no init, no blob directory).
- **Tests:** `tests/entitystore_compat_entity.rs` (Rust reads the Java `entity` fixture with an identical entity dump; the Rust replay of the same scenario has **identical content in every store** and identical blob files; abort, reopen, types, flush), `tests/entitystore_compat_java.rs` (Java's `PersistentEntityStore` opens the Rust replay read-write and dumps it identically; Java reads 300 Rust file blobs including handles ≥ 256 in sub-directories). `tools/xodus-fixtures` got `gen-entity`, `dump-entities`, `verify-entity`; the shared Rust side is `tests/common/entitystore_entity.rs`.

## Rename to `entitystore`, SQL database removed (2026-11-29, on request)

- **Module and features renamed:** `turbine::xodus` → `turbine::entitystore` (`src/entitystore.rs` + `src/entitystore/`), Cargo features `xodus` → `entitystore` and `xodus-java-compat` → `entitystore-java-compat`, `TurbineError::Xodus` → `TurbineError::EntityStore`. Tests are `tests/entitystore_*.rs`, fixtures `tests/fixtures/entitystore/`, docs `docs/entitystore/`, log prefix `entitystore:`, GC thread `entitystore-gc`. "Xodus" is kept where it names the Java project and its on-disk format, and for `tools/xodus-fixtures` (a Kotlin tool running the real Xodus). Earlier sections were updated to the new paths.
- **SQLite/Diesel database removed:** `src/database.rs`, `DatabaseError`, `TurbineError::Database`, the `TurbineContext::create_*database*` methods, their prelude re-exports, example `05_sqlite_orm_database.rs` and its tests; `diesel` / `diesel_migrations` are no longer dependencies. This deliberately changes the build without the feature, so `cargo-tree-without-entitystore.txt` was regenerated (no diesel, libsqlite3-sys or r2d2 left); the "unchanged tree" rule now applies relative to this snapshot.

## M8 — queries, sorting, cache

Public additions: `StoreTransaction::{find, find_range, find_starting_with, find_with_prop, find_with_blob, find_with_links, find_links, find_links_to, sort, sort_all}`; `EntityIterable::{union, intersect, minus, concat, skip, take, reverse, distinct, sorted_by, last, contains, index_of}`; `Sort`, `PropertyRange`; `EntityStoreConfig::query_cache_capacity`. Nothing of the M7 API changed.

- **`EntityIterable` is a lazy plan** (`entity/query.rs`): building one reads nothing; the first `count` / `ids` / iteration evaluates it into the id list in Java's order and keeps it (an iterable built before a change in the same write transaction keeps its result, like a Java iterator). Evaluation is bottom-up into vectors, not streaming: simple, predictable, and the cache needs the whole result anyway. `first()` on a huge `all()` therefore reads the whole type; acceptable for the target data sizes, revisit if a benchmark in M9 says otherwise.
- **Java's order is reproduced exactly** (errata 51–54), including set multiplicities, the depth swap of commutative operators, the balanced union tree of `findLinks` and the reverse-range quirk. The one documented difference is the order of entities without the sort property (errata 52).
- **Combinators return `Result`** when they take a second iterable (`InvalidArgument` if it belongs to another transaction, checked by pointer); unary ones (`skip`, `take`, `reverse`, `distinct`) return `Self`. This keeps the spec example's `.intersect(&…)?` and `.sorted_by(…)?`.
- **`sorted_by` needs one entity type**: taken from the query (all leaves except an entity's links know it); otherwise from the results, which must all be of one type (`InvalidArgument` if not). `StoreTransaction::sort(type, …)` is the explicit form, like Java.
- **Ranges**: `PropertyRange` for `RangeInclusive<T>` of every property type (also `Value`), plus `RangeFrom` / `RangeToInclusive` of numeric types with the type's min/max (`±∞` for floats, so NaN is excluded from half-open ranges, as `Double.compare` puts it above `+∞`).
- **Cache** (`entity/cache.rs`, `moka`): key = canonical encoding of the plan, value = id list + versions of the data it read (`Dep`: entities of a type, a property, a blob, the links of a type). Every commit with changes bumps the versions of what it touched; a result is reused only while its versions match the reader's snapshot. The version map is published per snapshot: the writer marks it pending before the environment commit and publishes the new map, valid from the new `DatabaseRoot` address, right after; a transaction whose snapshot cannot be matched (a commit in flight) bypasses the cache, so a reader never gets a result computed for another snapshot. GC commits keep the map valid (they change no data). In a write transaction, queries reading data changed by it bypass the cache until `flush`/`commit`. Capacity is counted in ids (default 1 Mi ids ≈ 16 MiB); `caching_enabled = false` disables it. Sub-plans are cached too, `skip` / `take` are not (as in Java).
- **No roaring bitmaps**: id sets for filtering are `HashSet<EntityId>` built per evaluation; results must keep order and duplicates, which a bitmap cannot. The `roaring` dependency stays declared but unused; to be dropped in M9 if nothing needs it.
- **Tests**: `tests/fixtures/entitystore/queries.txt` (90 queries in a small S-expression language) is evaluated by `xodus-fixtures run-queries` (Java, cache disabled) and by `tests/common/entitystore_query.rs` (Rust). `tests/entitystore_compat_query.rs`: identical results on the Java `query` fixture and on the Rust replay of its scenario (whose store content is also identical), cache invalidation across commits with a concurrent old reader, a write transaction's own changes, API checks. `tests/entitystore_compat_java.rs`: Java runs the query set on a Rust store with the same results; Java opens three Rust stores without changing them (no refactoring), plus the control with a missing marker.

## M9 — documentation, example, benchmarks

- **Example** `crates/turbine/examples/entitystore.rs` (`required-features = ["entitystore"]`): the spec's section 5 program, with the flight plan generated in memory instead of read from `plan.bin` and the store in a temporary directory, so it runs anywhere. Named `entitystore` after the rename (the spec's `xodus_entity_store`).
- **Module documentation** of `turbine::entitystore`: overview, a doctested quick start, the two API levels, the architecture by layer, out-of-scope features.
- **Benchmarks**: `criterion` 0.8 as a dev-dependency (without default features: no plotting, no rayon), bench `entitystore` with `required-features`; the same workloads in Java as `xodus-fixtures bench`. Results and method in `BENCH.md`. Two cursor hot spots found by profiling were fixed (BTree `next_dup` and page-path steps without cloning; Patricia cursor frames share in-memory nodes through `Arc`).
- **`roaring` removed** from the `entitystore` feature (unused, see M8). The tree without the feature is unchanged.

## M10 — node integration (proposal approved as written on 2026-11-29, implemented)

### What the framework offers today

- A node is built by the framework: `TurbineExecutor::add_node::<N>(name, rate)` later calls `N::new(TurbineContext)` inside the node's own thread (`runtime.rs::run_node`), and `TurbineRuntime::spin_*` take a node built by the caller with `N::new(ctx)`. **The context is the only thing a node receives**; it is created from the node name alone and has no slot for shared resources. There is no global registry, and the framework avoids hidden background threads.
- Everything is synchronous (one OS thread per node, `loop_item` called in a loop, optional rate), so the blocking entity store API fits without an adapter for async code.
- A store directory can be opened by **one process** at a time (`xd.lck`, also against Java). Nodes in one process must therefore share one `PersistentEntityStore` (`Send + Sync`) through an `Arc`; nodes in other processes cannot open it.

### Proposal

1. **Shared store through the context, behind the `entitystore` feature** (no change to the API without the feature, rule 3):
   - `TurbineContextBuilder::entity_store(store: Arc<PersistentEntityStore>)` and `TurbineExecutor::with_entity_store(store: Arc<PersistentEntityStore>)`: the executor passes the store to the context of every node it builds.
   - `TurbineContext::entity_store() -> Result<Arc<PersistentEntityStore>, TurbineError>`, with a new `ContextError::NoEntityStore` if none was given; a node takes it in `new` and keeps the `Arc`.
   - One store per executor (a drone has one database); several named stores can be added later without breaking this.
   - Implementation: a `#[cfg(feature = "entitystore")]` field in `TurbineContextInner` and in the builder / executor, the glue in `src/entitystore/node.rs`.
2. **GC without a hidden thread**: the store given to the executor is meant to be opened with `gc_background_thread = false`, and a ready-made node `entitystore::node::GcNode` runs `Environment::gc()` from its `loop_item`, scheduled like any node (`add_node::<GcNode>("entitystore_gc", Some(Duration::from_secs(5)))`). Using the background thread instead remains possible; it is documented, not forbidden.
3. **Lifetime**: the caller opens the store, hands an `Arc` to the executor and, after `spin()` returns, closes it with `Arc::try_unwrap(store).ok().map(PersistentEntityStore::close)`; dropping the last `Arc` closes it too.
4. **Usage rules (documentation)**: transactions live within one `loop_item` (a write transaction blocks the writers of all other nodes until it ends; read transactions never block); results of queries are cached across nodes automatically.
5. **Tests and example**:
   - Integration test `tests/entitystore_node.rs`: two nodes in one `TurbineExecutor` with a shared store; the writer adds entities in each loop, the reader queries them in its loop, and the test checks the reader saw every committed entity and the executor shut down cleanly; plus `GcNode` running against the store, and the `NoEntityStore` error.
   - Optional example in `turbine_example_app` behind a new feature `entitystore` of that crate: a `MissionLogNode` that subscribes to `imu_alert` events and records them as `Alert` entities, readable afterwards by Java tools. Without the feature the app is unchanged.

### Not proposed

- Access from other processes (a store-owner node serving queries over iceoryx request/response): iceoryx messages are fixed-size `ZeroCopySend` types, so a query protocol is a separate design; can follow if needed.
- A generic typed-resource API on the context (`context.resource::<T>()`): cleaner in the long run, but it changes the framework's public API without the feature flag, which rule 3 forbids; it would need your explicit decision.

### Decisions for you

- (a) store-specific, feature-gated API as above (recommended) or a generic resource API in the framework;
- (b) GC through `GcNode` (recommended) or the background thread by default;
- (c) whether to add the example to `turbine_example_app`.

### Implementation notes (M10)

- As proposed: `TurbineContextBuilder::entity_store`, `TurbineExecutor::with_entity_store`, `TurbineContext::entity_store`, `ContextError::NoEntityStore`, and `entitystore::node::GcNode`, all behind `#[cfg(feature = "entitystore")]`; the executor hands the store to every context through a private `NodeEnv`. Without the feature the API and the dependency tree are unchanged.
- One addition found by the test: `TurbineExecutor::spin` drops the executor's handle to the store when it returns (the nodes are consumed too), otherwise `Arc::try_unwrap` after `spin` could never succeed.
- `tests/entitystore_node.rs`: writer and reader nodes plus a GC node in one executor (the reader checks on every loop that it sees a prefix of the committed samples and stops the executor when it has all 50; the store is then closed and reopened), the `NoEntityStore` error, and a context built with the builder.
- `turbine_example_app` feature `entitystore`: `MissionLogNode` stores `imu_alert` events as `Alert` entities in `$TMPDIR/turbine-example-app-store`; Java's `dump-entities` reads them and `verify-no-refactoring` leaves the store unchanged.

## Entity store built into `turbine` (2026-11-30)

- The `entitystore` Cargo feature was removed: `turbine::entitystore`, `TurbineError::EntityStore`, `ContextError::NoEntityStore`, `TurbineContextBuilder::entity_store`, `TurbineExecutor::with_entity_store` and `TurbineContext::entity_store` are always compiled. Its dependencies are regular dependencies of `turbine` (`nix` stays unix-only). Earlier sections that mention `#[cfg(feature = "entitystore")]` or `--features entitystore` describe the state before this change.
- `turbine_example_app` lost its `entitystore` feature; the mission log node always runs.
- `entitystore-java-compat` stays as an opt-in feature (now empty) because those tests need a JDK.
- CI no longer needs a feature matrix: one build/test/clippy pass covers everything.
