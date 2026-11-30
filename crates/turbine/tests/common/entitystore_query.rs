//! Shared by `entitystore_compat_query.rs` and `entitystore_compat_java.rs`:
//! the query language of `fixtures/entitystore/queries.txt` evaluated with
//! the Rust API (same output as `xodus-fixtures run-queries`), and the Rust
//! replay of the Java `query` scenario (`Queries.kt`). The including crate
//! must also include `common/entitystore_entity.rs` as `mod common`.
#![allow(dead_code)]

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::Path;
use turbine::entitystore::{
    EntityId, EntityIterable, PersistentEntityStore, Result, Sort, StoreTransaction, Value,
};

use crate::common::{STORE_NAME, blob_bytes, config};

/// `Queries.kt::Lcg`.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self, n: u32) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) % u64::from(n)) as u32
    }

    fn next_i(&mut self, n: u32) -> i32 {
        self.next(n) as i32
    }
}

const CALLSIGNS: [&str; 5] = ["HAWK", "Owl", "raven", "Kite", "hawk"];
const TAGS: [&str; 5] = ["Alpha", "beta", "GAMMA", "delta", "b"];
const NAMES: [&str; 8] = [
    "Patrol north",
    "patrol NORTH",
    "Survey east",
    "survey",
    "Delivery \u{1F681}",
    "Zażółć",
    "alpha",
    "Alpha",
];

fn by_local<'t, 's>(
    txn: &'t StoreTransaction<'s>,
    t: &str,
    local: i64,
) -> Result<turbine::entitystore::Entity<'t, 's>> {
    let type_id = txn.entity_type_id(t)?.unwrap();
    txn.get(EntityId::new(type_id, local))
}

/// The `query` scenario of `Queries.kt`, step by step.
pub fn replay_query_scenario(dir: &Path) {
    let store = PersistentEntityStore::open(dir, STORE_NAME, config(false)).unwrap();
    store
        .write(|txn| {
            let mut r = Lcg(42);
            let mut drones = Vec::new();
            for i in 0..25i32 {
                let d = txn.new_entity("Drone")?;
                d.set("callsign", format!("{}-{i}", CALLSIGNS[r.next(5) as usize]))?;
                if i % 7 != 3 {
                    d.set("battery_pct", f64::from(r.next_i(2001) - 500) / 10.0)?;
                }
                if i % 5 != 0 {
                    d.set("model", r.next_i(4))?;
                }
                if r.next(2) == 0 {
                    d.set("active", true)?;
                }
                d.set("serial", i64::from(i) * 1_000_003 - 5_000_000)?;
                d.set("weight", r.next(100) as f32 / 4.0 - 5.0)?;
                let n = r.next(4);
                let tags: BTreeSet<String> = (0..n)
                    .map(|_| TAGS[r.next(5) as usize].to_owned())
                    .collect();
                if !tags.is_empty() {
                    d.set("tags", tags)?;
                }
                if i % 4 == 0 {
                    d.set_blob("log", &blob_bytes(50 + i as usize, i as usize))?;
                }
                if i % 9 == 0 {
                    d.set_blob("dump", &blob_bytes(12_000, i as usize))?;
                }
                drones.push(d);
            }
            let mut missions = Vec::new();
            for j in 0..40i32 {
                let m = txn.new_entity("Mission")?;
                m.set("name", format!("{} {}", NAMES[r.next(8) as usize], j % 6))?;
                if j % 8 != 7 {
                    m.set("priority", r.next_i(6))?;
                }
                m.set(
                    "created_at",
                    1_760_000_000_000i64 + i64::from(r.next(100_000)) * 1000,
                )?;
                let ratio = match j {
                    _ if j % 10 == 0 => -0.0,
                    _ if j % 10 == 1 => 0.0,
                    7 => f64::NAN,
                    13 => f64::INFINITY,
                    17 => f64::NEG_INFINITY,
                    _ => f64::from(r.next_i(200) - 100) / 8.0,
                };
                m.set("ratio", ratio)?;
                m.set("level", (r.next_i(256) - 128) as i8)?;
                m.set("code", (r.next_i(65536) - 32768) as i16)?;
                let n = r.next(4);
                let slots: BTreeSet<i32> = (0..n).map(|_| r.next_i(20) - 10).collect();
                if !slots.is_empty() {
                    m.set("slots", slots)?;
                }
                for _ in 0..r.next(4) {
                    m.add_link("assigned", &drones[r.next(25) as usize])?;
                }
                if j % 3 == 0 {
                    m.set_link("leader", &drones[r.next(25) as usize])?;
                }
                missions.push(m);
            }
            for k in 0..120usize {
                let wp = txn.new_entity("Waypoint")?;
                wp.set("seq", (k % 10) as i32)?;
                wp.set("lat", 52.0 + f64::from(r.next(1000)) / 1000.0)?;
                wp.set("label", format!("WP-{k}"))?;
                let owner = &missions[k / 3];
                owner.add_link("waypoints", &wp)?;
                wp.set_link("mission", owner)?;
            }
            Ok(())
        })
        .unwrap();
    store
        .write(|txn| {
            for l in [3, 17] {
                by_local(txn, "Drone", l)?.delete()?;
            }
            for l in [5, 22] {
                by_local(txn, "Mission", l)?.delete()?;
            }
            for l in 10..=14 {
                by_local(txn, "Waypoint", l)?.delete()?;
            }
            by_local(txn, "Drone", 0)?.set("battery_pct", 100.0f64)?;
            by_local(txn, "Mission", 1)?.delete_property("priority")?;
            by_local(txn, "Waypoint", 20)?.set("seq", 99i32)?;
            let d = txn.new_entity("Drone")?;
            d.set("callsign", "NEW-25")?;
            d.set("battery_pct", 55.5f64)?;
            Ok(())
        })
        .unwrap();
    store.close().unwrap();
}

// --- the query language ------------------------------------------------------

#[derive(Debug, Clone)]
enum Expr {
    Atom(String),
    Str(String),
    List(Vec<Expr>),
}

fn parse(src: &str) -> Expr {
    fn expr(c: &[char], pos: &mut usize) -> Expr {
        while c[*pos].is_whitespace() {
            *pos += 1;
        }
        match c[*pos] {
            '(' => {
                *pos += 1;
                let mut items = Vec::new();
                loop {
                    while c[*pos].is_whitespace() {
                        *pos += 1;
                    }
                    if c[*pos] == ')' {
                        *pos += 1;
                        return Expr::List(items);
                    }
                    items.push(expr(c, pos));
                }
            }
            '"' => {
                *pos += 1;
                let mut units: Vec<u16> = Vec::new();
                while c[*pos] != '"' {
                    if c[*pos] == '\\' {
                        if c[*pos + 1] == 'u' {
                            let hex: String = c[*pos + 2..*pos + 6].iter().collect();
                            units.push(u16::from_str_radix(&hex, 16).unwrap());
                            *pos += 6;
                        } else {
                            let mut b = [0u16; 2];
                            units.extend_from_slice(c[*pos + 1].encode_utf16(&mut b));
                            *pos += 2;
                        }
                    } else {
                        let mut b = [0u16; 2];
                        units.extend_from_slice(c[*pos].encode_utf16(&mut b));
                        *pos += 1;
                    }
                }
                *pos += 1;
                Expr::Str(String::from_utf16(&units).unwrap())
            }
            _ => {
                let start = *pos;
                while *pos < c.len() && !c[*pos].is_whitespace() && !"()\"".contains(c[*pos]) {
                    *pos += 1;
                }
                let text: String = c[start..*pos].iter().collect();
                if text.ends_with(':') && *pos < c.len() && c[*pos] == '"' {
                    let Expr::Str(s) = expr(c, pos) else {
                        unreachable!()
                    };
                    return Expr::Atom(text + &s);
                }
                Expr::Atom(text)
            }
        }
    }
    let chars: Vec<char> = src.chars().collect();
    expr(&chars, &mut 0)
}

fn value(text: &str) -> Value {
    let (t, v) = text.split_once(':').unwrap();
    match t {
        "int" => Value::Int(v.parse().unwrap()),
        "long" => Value::Long(v.parse().unwrap()),
        "short" => Value::Short(v.parse().unwrap()),
        "byte" => Value::Byte(v.parse().unwrap()),
        "bool" => Value::Bool(v.parse().unwrap()),
        "string" => Value::String(v.to_owned()),
        "double" => Value::Double(v.parse().unwrap()),
        "float" => Value::Float(v.parse().unwrap()),
        _ => panic!("bad value {text}"),
    }
}

fn text(e: &Expr) -> &str {
    match e {
        Expr::Atom(s) | Expr::Str(s) => s,
        Expr::List(_) => panic!("expected an atom"),
    }
}

fn entity_id(txn: &StoreTransaction<'_>, r: &str) -> Result<EntityId> {
    let (t, l) = r.split_once(':').unwrap();
    Ok(EntityId::new(
        txn.entity_type_id(t)?.unwrap(),
        l.parse().unwrap(),
    ))
}

fn eval<'t, 's>(txn: &'t StoreTransaction<'s>, e: &Expr) -> Result<EntityIterable<'t, 's>> {
    let Expr::List(l) = e else {
        panic!("expected a list")
    };
    let a = |i: usize| text(&l[i]);
    let sub = |i: usize| eval(txn, &l[i]);
    Ok(match a(0) {
        "all" => txn.all(a(1))?,
        "find" => txn.find(a(1), a(2), value(a(3)))?,
        "range" => txn.find_range(a(1), a(2), value(a(3))..=value(a(4)))?,
        "starts" => txn.find_starting_with(a(1), a(2), a(3))?,
        "with-prop" => txn.find_with_prop(a(1), a(2))?,
        "with-blob" => txn.find_with_blob(a(1), a(2))?,
        "with-links" => txn.find_with_links(a(1), a(2))?,
        "links" => txn.get(entity_id(txn, a(1))?)?.links(a(2))?,
        "find-links" => txn.find_links(a(1), a(2), &sub(3)?)?,
        "find-links-to" => {
            let target = txn.get(entity_id(txn, a(3))?)?;
            txn.find_links_to(a(1), a(2), &target)?
        }
        "sort" => {
            let dir = if a(3) == "asc" { Sort::Asc } else { Sort::Desc };
            txn.sort(a(1), a(2), &sub(4)?, dir)?
        }
        "union" => sub(1)?.union(&sub(2)?)?,
        "intersect" => sub(1)?.intersect(&sub(2)?)?,
        "minus" => sub(1)?.minus(&sub(2)?)?,
        "concat" => sub(1)?.concat(&sub(2)?)?,
        "skip" => sub(2)?.skip(a(1).parse().unwrap()),
        "take" => sub(2)?.take(a(1).parse().unwrap()),
        "reverse" => sub(1)?.reverse(),
        "distinct" => sub(1)?.distinct(),
        op => panic!("unknown operator {op}"),
    })
}

/// The query set of `fixtures/entitystore/queries.txt`.
pub fn query_set() -> String {
    std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/entitystore/queries.txt"),
    )
    .unwrap()
}

/// Runs every query of `queries` in `txn`; same output as `run-queries`.
pub fn run_queries_txn(txn: &StoreTransaction<'_>, queries: &str) -> Result<String> {
    let mut out = String::new();
    for line in queries.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        let (id, expr) = t.split_once(' ').unwrap();
        let ids = eval(txn, &parse(expr))?.ids()?;
        write!(out, "{id} {}", ids.len()).unwrap();
        for x in ids {
            write!(out, " {x}").unwrap();
        }
        out.push('\n');
    }
    Ok(out)
}

/// Runs the query set on the store in `dir` (opened read-only).
pub fn run_queries(dir: &Path) -> String {
    let store = PersistentEntityStore::open(dir, STORE_NAME, config(true)).unwrap();
    let out = store
        .read(|txn| run_queries_txn(txn, &query_set()))
        .unwrap();
    store.close().unwrap();
    out
}
