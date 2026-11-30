//! M2 compatibility tests: the Rust log reader against `dump-log` output of
//! the real Xodus for every committed environment fixture
//! (`crates/turbine/tests/fixtures/entitystore/env/<scenario>` + `<scenario>.log.txt`).
//!
//! These live inside the crate because the log reader is `pub(crate)`.

use super::*;
use pretty_assertions::assert_eq;
use std::fmt::Write as _;

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/entitystore/env")
}

/// Renders the log exactly like `tools/xodus-fixtures dump-log`.
fn rust_dump(dir: &Path) -> String {
    let reader = LogReader::open(dir, &EnvConfig::default()).unwrap();
    let mut out = String::new();
    for (addr, len) in reader.files() {
        writeln!(out, "file {} {addr} {len}", log_file_name(addr)).unwrap();
    }
    for (name, zero) in [
        (metadata::ZERO_FILE_NAME, true),
        (metadata::FIRST_FILE_NAME, false),
    ] {
        let Ok(content) = std::fs::read(dir.join(name)) else {
            continue;
        };
        match StartupMetadata::parse(&content, zero).unwrap() {
            None => writeln!(out, "meta {name} invalid").unwrap(),
            Some(m) => writeln!(
                out,
                "meta {name} version={} env={} root={} page={} filesize={} closed={}",
                m.version,
                m.environment_format_version,
                m.root_address,
                m.page_size,
                m.file_length_boundary,
                u8::from(m.correctly_closed)
            )
            .unwrap(),
        }
    }
    writeln!(out, "high {}", reader.high_address()).unwrap();
    let mut nulls: Option<(u64, u64, u64)> = None;
    for l in reader.iter_from(reader.low_address()) {
        let l = l.unwrap();
        if l.is_null() {
            let n = nulls.get_or_insert((l.address, 0, 0));
            n.1 += 1;
            n.2 = l.end;
            continue;
        }
        if let Some((a, c, e)) = nulls.take() {
            writeln!(out, "null {a} {c} {e}").unwrap();
        }
        writeln!(
            out,
            "rec {} {} {} {} {} {:016x}",
            l.address,
            l.kind,
            l.structure_id,
            l.data.len(),
            l.end,
            xxhash_rust::xxh64::xxh64(&java_view_of_data(&reader, &l), 0)
        )
        .unwrap();
    }
    if let Some((a, c, e)) = nulls {
        writeln!(out, "null {a} {c} {e}").unwrap();
    }
    out
}

/// Record data as Java's `dump-log` reports it. Java's `Log.read(iterator)`
/// builds `HashCodeLoggable` with an offset that is already past the type
/// byte and then adds 1 again, so the data it reports for hash-code records
/// is the 8 bytes starting at `address + 2` (errata 14). Everything else is
/// the real data.
fn java_view_of_data(reader: &LogReader, l: &Loggable) -> Vec<u8> {
    if !l.is_hash_code() {
        return l.data.to_vec();
    }
    let g = reader.geometry();
    let page = reader.page(g.page_of(l.address)).unwrap();
    let off = (l.address - g.page_of(l.address)) as usize + 2;
    // Past the written bytes of a partial page Java's page buffer holds zeros.
    let mut v = page[off.min(page.len())..(off + 8).min(page.len())].to_vec();
    v.resize(8, 0);
    v
}

fn java_dump(scenario: &str) -> String {
    std::fs::read_to_string(fixtures().join(format!("{scenario}.log.txt"))).unwrap()
}

macro_rules! log_matches_java {
    ($($name:ident => $scenario:literal),* $(,)?) => {$(
        #[test]
        fn $name() {
            assert_eq!(rust_dump(&fixtures().join($scenario)), java_dump($scenario));
        }
    )*};
}

log_matches_java! {
    log_empty => "empty",
    log_btree_1 => "btree-1",
    log_btree_127 => "btree-127",
    log_btree_128 => "btree-128",
    log_btree_129 => "btree-129",
    log_btree_10000 => "btree-10000",
    log_btree_dups => "btree-dups",
    log_patricia => "patricia",
    log_patricia_v2 => "patricia-v2",
    log_patricia_sparse => "patricia-sparse",
    log_patricia_dups => "patricia-dups",
    log_big_records => "big-records",
    log_multi_file => "multi-file",
}

/// The Java dump of `crash` is taken *after* Java's recovery (which also
/// pads the page), so only the record prefix is comparable. Java's
/// `findValidPagePart` skips a hash-code record that ends exactly at the end
/// of the written bytes, so it drops the last durable commit; Rust keeps it.
#[test]
fn log_crash_partial_page() {
    let rust = rust_dump(&fixtures().join("crash"));
    let java = java_dump("crash");
    let recs = |s: &str| -> Vec<String> {
        s.lines()
            .filter(|l| l.starts_with("rec "))
            .map(str::to_owned)
            .collect()
    };
    let (rust_recs, java_recs) = (recs(&rust), recs(&java));

    // The raw file is a single partial page; Rust stops at its last valid hash record.
    let dir = fixtures().join("crash");
    let file_len = std::fs::metadata(dir.join("00000000000.xd")).unwrap().len();
    let reader = LogReader::open(&dir, &EnvConfig::default()).unwrap();
    assert_eq!(reader.high_address(), file_len);
    let last = rust_recs.last().unwrap();
    assert!(
        last.starts_with(&format!("rec {} 127 ", file_len - 9)),
        "{last}"
    );

    // Java recovered up to the hash record it could validate and truncated there.
    let java_high: u64 = java_recs
        .iter()
        .map(|l| l.split(' ').nth(5).unwrap().parse::<u64>().unwrap())
        .max()
        .unwrap();
    let common: Vec<_> = rust_recs
        .iter()
        .filter(|l| l.split(' ').nth(5).unwrap().parse::<u64>().unwrap() <= java_high)
        .cloned()
        .collect();
    assert_eq!(common, java_recs);
    assert!(rust_recs.len() > java_recs.len());
}

#[test]
fn file_names() {
    assert_eq!(log_file_name(0), "00000000000.xd");
    assert_eq!(log_file_name(8 << 20), "00000000800.xd");
    assert_eq!(log_file_name(524_288), "000000000g0.xd");
    for a in [
        0u64,
        1024,
        131_072,
        8 << 20,
        1 << 40,
        (1u64 << 45) * 1024 - 1024,
    ] {
        assert_eq!(parse_log_file_name(&log_file_name(a)), Some(a));
    }
    assert_eq!(parse_log_file_name("0000000000w.xd"), None);
    assert_eq!(parse_log_file_name("00000000000.tnc"), None);
    assert_eq!(parse_log_file_name("0000000000.xd"), None);
}

#[test]
fn geometry_adjust_skips_footers() {
    let g = Geometry::new(65_536, 8 << 20).unwrap();
    assert_eq!(g.adjust(0, 65_527), 65_527);
    assert_eq!(g.adjust(0, 65_528), 65_536);
    assert_eq!(g.adjust(65_520, 16), 65_544);
    assert_eq!(g.normalize(65_528), 65_536);
    assert_eq!(g.normalize(65_527), 65_527);
}

#[test]
fn corrupted_page_is_detected() {
    let tmp = tempfile::tempdir().unwrap();
    let src = fixtures().join("btree-1");
    for e in std::fs::read_dir(&src).unwrap() {
        let e = e.unwrap();
        std::fs::copy(e.path(), tmp.path().join(e.file_name())).unwrap();
    }
    let xd = tmp.path().join("00000000000.xd");
    let mut bytes = std::fs::read(&xd).unwrap();
    bytes[10] ^= 0x01;
    std::fs::write(&xd, bytes).unwrap();
    let reader = LogReader::open(tmp.path(), &EnvConfig::default()).unwrap();
    let err = reader.iter_from(0).find_map(|r| r.err()).unwrap();
    assert!(matches!(err, Error::Corrupted(_)), "{err}");
}

#[test]
fn old_format_is_unsupported() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::copy(
        fixtures().join("btree-1/00000000000.xd"),
        tmp.path().join("00000000000.xd"),
    )
    .unwrap();
    let err = LogReader::open(tmp.path(), &EnvConfig::default()).unwrap_err();
    assert!(matches!(err, Error::Unsupported(_)), "{err}");
}

// --- writer -----------------------------------------------------------------

fn small_files_config(file_size: u64) -> EnvConfig {
    EnvConfig {
        log_file_size: file_size,
        ..EnvConfig::default()
    }
}

/// Writes the startup metadata a running environment would have (not closed).
fn write_open_metadata(dir: &Path, cfg: &EnvConfig) {
    let m = StartupMetadata {
        version: 2,
        environment_format_version: metadata::ENVIRONMENT_FORMAT_VERSION,
        root_address: -1,
        page_size: cfg.page_size,
        file_length_boundary: cfg.log_file_size,
        correctly_closed: false,
        from_zero_file: true,
    };
    std::fs::write(dir.join(metadata::ZERO_FILE_NAME), m.serialize()).unwrap();
}

/// Writing what Java writes when it creates an environment (an empty
/// MetaTree root and a `DatabaseRoot`) and closing must reproduce Java's
/// `empty` fixture byte for byte.
#[test]
fn writer_reproduces_java_empty_environment() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = EnvConfig::default();
    let log = LogReader::open(tmp.path(), &cfg).unwrap();
    let mut w = LogWriter::open(&log, &cfg).unwrap();
    // BTree bottom root of the MetaTree (structure id 1): tree size 0, then the
    // page header (count 0 << 1) | RECLAIM flag 1 -- no children were saved.
    assert_eq!(w.write(&log, 2, 1, &[0x80, 0x81]).unwrap(), 0);
    // DatabaseRoot: meta root 0, last structure id 1, checksum 0 + 1 + 199.
    assert_eq!(w.write(&log, 1, 0, &[0x80, 0x81, 0x48, 0x81]).unwrap(), 5);
    w.close(&log).unwrap();
    let ours = std::fs::read(tmp.path().join("00000000000.xd")).unwrap();
    let java = std::fs::read(fixtures().join("empty/00000000000.xd")).unwrap();
    assert!(
        ours == java,
        "first difference at byte {:?}",
        ours.iter().zip(&java).position(|(a, b)| a != b)
    );
}

/// Deterministic pseudo-random sizes covering tiny records, records that
/// cross pages and records that force a new file.
#[test]
fn writer_round_trips_across_pages_and_files() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = small_files_config(256 * 1024);
    let mut expected = Vec::new();
    {
        write_open_metadata(tmp.path(), &cfg);
        let log = LogReader::open(tmp.path(), &cfg).unwrap();
        let mut w = LogWriter::open(&log, &cfg).unwrap();
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        for i in 0..3000u32 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let len = match i % 10 {
                0 => (x % 150_000) as usize,
                1..=3 => (x % 4_000) as usize,
                _ => (x % 64) as usize,
            };
            let data: Vec<u8> = (0..len).map(|j| (j as u64 ^ x) as u8).collect();
            let kind = 2 + (i % 40) as u8;
            let addr = w.write(&log, kind, i, &data).unwrap();
            expected.push((addr, kind, i, data));
            match i % 97 {
                0 => w.sync(&log).unwrap(),
                1 => w.flush(&log).unwrap(),
                _ => {}
            }
            // Readers see flushed data immediately.
            if i % 101 == 0 {
                w.flush(&log).unwrap();
                let l = log.read(addr).unwrap();
                assert_eq!(
                    (l.kind, l.structure_id, &l.data[..]),
                    (kind, i, &expected.last().unwrap().3[..])
                );
            }
        }
        w.close(&log).unwrap();
    }
    // A fresh reader verifies every page hash and finds every record.
    let log = LogReader::open(tmp.path(), &cfg).unwrap();
    let mut it = log
        .iter_from(0)
        .filter(|l| !matches!(l, Ok(l) if l.is_null() || l.is_hash_code()));
    for (addr, kind, sid, data) in &expected {
        let l = it.next().unwrap().unwrap();
        assert_eq!((l.address, l.kind, l.structure_id), (*addr, *kind, *sid));
        assert_eq!(&l.data[..], &data[..]);
    }
    assert!(it.next().is_none());
    // Several files, every non-last one complete and read-only.
    let files = log.files();
    assert!(files.len() > 3, "{files:?}");
    for (a, len) in &files[..files.len() - 1] {
        assert_eq!(*len, cfg.log_file_size, "file {a}");
        let path = tmp.path().join(log_file_name(*a));
        assert!(std::fs::metadata(path).unwrap().permissions().readonly());
    }
}

/// A sync leaves a verifiable partial page that a new reader accepts, and a
/// writer reopened on it continues the same page.
#[test]
fn writer_sync_then_reopen_continues_partial_page() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = EnvConfig::default();
    let first;
    {
        write_open_metadata(tmp.path(), &cfg);
        let log = LogReader::open(tmp.path(), &cfg).unwrap();
        let mut w = LogWriter::open(&log, &cfg).unwrap();
        first = w.write(&log, 6, 7, b"hello").unwrap();
        w.sync(&log).unwrap();
    } // "crash": no close
    let log = LogReader::open(tmp.path(), &cfg).unwrap();
    let high = log.high_address();
    assert_eq!(high, 1 + 1 + 1 + 5 + 9, "record + hash-code record");
    let mut w = LogWriter::open(&log, &cfg).unwrap();
    let second = w.write(&log, 6, 7, b"world").unwrap();
    assert_eq!(second, high);
    w.close(&log).unwrap();
    let log = LogReader::open(tmp.path(), &cfg).unwrap();
    assert_eq!(&log.read(first).unwrap().data[..], b"hello");
    assert_eq!(&log.read(second).unwrap().data[..], b"world");
}
