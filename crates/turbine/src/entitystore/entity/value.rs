//! Property values (Java: `ComparableValueType`, `PropertyTypes`,
//! `ComparableSet`) and their encodings.

use std::cmp::Ordering;
use std::collections::BTreeSet;

use crate::entitystore::codec;
use crate::entitystore::error::{Error, Result};

/// Type ids of the predefined property types (`ComparableValueType`).
pub(crate) mod type_id {
    pub(crate) const INT: u8 = 0;
    pub(crate) const LONG: u8 = 1;
    pub(crate) const STRING: u8 = 2;
    pub(crate) const DOUBLE: u8 = 3;
    pub(crate) const BYTE: u8 = 4;
    pub(crate) const BOOL: u8 = 5;
    pub(crate) const SHORT: u8 = 6;
    pub(crate) const FLOAT: u8 = 7;
    pub(crate) const SET: u8 = 8;
}

/// A property value as stored by Xodus.
///
/// Java has no date type; store timestamps as [`Value::Long`] milliseconds.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Value {
    /// Java `Integer`.
    Int(i32),
    /// Java `Long`.
    Long(i64),
    /// Java `String`.
    String(String),
    /// Java `Double`.
    Double(f64),
    /// Java `Byte`.
    Byte(i8),
    /// Java `Boolean`. Xodus never stores `false`: setting it deletes the property.
    Bool(bool),
    /// Java `Short`.
    Short(i16),
    /// Java `Float`.
    Float(f32),
    /// Java `ComparableSet`: non-empty, items of one scalar type, in Java's
    /// order (natural order; strings compared ignoring case).
    Set(Vec<Value>),
}

impl Value {
    /// Xodus type id (`ComparableValueType.getTypeId`).
    pub(crate) fn type_id(&self) -> u8 {
        match self {
            Value::Int(_) => type_id::INT,
            Value::Long(_) => type_id::LONG,
            Value::String(_) => type_id::STRING,
            Value::Double(_) => type_id::DOUBLE,
            Value::Byte(_) => type_id::BYTE,
            Value::Bool(_) => type_id::BOOL,
            Value::Short(_) => type_id::SHORT,
            Value::Float(_) => type_id::FLOAT,
            Value::Set(_) => type_id::SET,
        }
    }

    /// Name of the Rust type, for [`Error::TypeMismatch`].
    pub(crate) fn type_name(&self) -> &'static str {
        match self {
            Value::Int(_) => "i32",
            Value::Long(_) => "i64",
            Value::String(_) => "String",
            Value::Double(_) => "f64",
            Value::Byte(_) => "i8",
            Value::Bool(_) => "bool",
            Value::Short(_) => "i16",
            Value::Float(_) => "f32",
            Value::Set(_) => "set",
        }
    }

    /// Java `equals`: floating point values compare by bits (canonical NaN),
    /// so `-0.0 != 0.0` and `NaN == NaN`.
    pub(crate) fn java_equals(&self, other: &Value) -> bool {
        match (self, other) {
            (Value::Double(a), Value::Double(b)) => canonical_f64(*a) == canonical_f64(*b),
            (Value::Float(a), Value::Float(b)) => canonical_f32(*a) == canonical_f32(*b),
            (Value::Set(a), Value::Set(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.java_equals(y))
            }
            (a, b) => a == b,
        }
    }

    /// Writes the value without its type byte (the type's `ComparableBinding`).
    pub(crate) fn write_data(&self, out: &mut Vec<u8>) -> Result<()> {
        match self {
            Value::Int(v) => out.extend_from_slice(&codec::encode_i32(*v)),
            Value::Long(v) => out.extend_from_slice(&codec::encode_i64(*v)),
            Value::String(s) => codec::write_string(out, Some(s)),
            Value::Double(v) => out.extend_from_slice(&codec::encode_f64(*v)),
            Value::Byte(v) => out.push(codec::encode_i8(*v)),
            Value::Bool(v) => out.push(codec::encode_bool(*v)),
            Value::Short(v) => out.extend_from_slice(&codec::encode_i16(*v)),
            Value::Float(v) => out.extend_from_slice(&codec::encode_f32(*v)),
            Value::Set(items) => {
                let first = items.first().ok_or_else(|| {
                    Error::InvalidArgument("an empty set cannot be written".into())
                })?;
                let item_type = first.type_id();
                if item_type == type_id::SET || items.iter().any(|i| i.type_id() != item_type) {
                    return Err(Error::InvalidArgument(
                        "set items must share one scalar type".into(),
                    ));
                }
                out.push(item_type ^ 0x80);
                for item in items {
                    item.write_data(out)?;
                }
            }
        }
        Ok(())
    }

    /// The stored property entry: `type ^ 0x80` followed by the data.
    pub(crate) fn to_entry(&self) -> Result<Vec<u8>> {
        let mut out = vec![self.type_id() ^ 0x80];
        self.write_data(&mut out)?;
        Ok(out)
    }

    /// Parses a property entry written by [`Value::to_entry`].
    pub(crate) fn from_entry(entry: &[u8]) -> Result<Value> {
        let (&t, data) = entry
            .split_first()
            .ok_or_else(|| Error::Corrupted("empty property value".into()))?;
        let t = t ^ 0x80;
        if t == type_id::SET {
            let (&item_t, mut rest) = data
                .split_first()
                .ok_or_else(|| Error::Corrupted("set without item type".into()))?;
            let item_t = item_t ^ 0x80;
            let mut items = Vec::new();
            while !rest.is_empty() {
                let (v, n) = read_scalar(item_t, rest)?;
                items.push(v);
                rest = &rest[n..];
            }
            return Ok(Value::Set(items));
        }
        let (v, n) = read_scalar(t, data)?;
        if n != data.len() {
            return Err(Error::Corrupted(
                "trailing bytes in a property value".into(),
            ));
        }
        Ok(v)
    }

    /// Keys of the value index (`PropertiesTable.createSecondaryKeys`):
    /// strings lower-cased, one key per set item, otherwise the data.
    pub(crate) fn index_keys(&self) -> Result<Vec<Vec<u8>>> {
        let one = |v: &Value| -> Result<Vec<u8>> {
            let mut out = Vec::new();
            v.lower_cased().write_data(&mut out)?;
            Ok(out)
        };
        match self {
            Value::Set(items) => items.iter().map(one).collect(),
            v => Ok(vec![one(v)?]),
        }
    }

    pub(crate) fn lower_cased(&self) -> Value {
        match self {
            Value::String(s) => Value::String(java_lower_case(s)),
            v => v.clone(),
        }
    }

    /// Key of a scalar in a value index (lower-cased strings, no type byte).
    pub(crate) fn index_key(&self) -> Result<Vec<u8>> {
        if matches!(self, Value::Set(_)) {
            return Err(Error::InvalidArgument(
                "a set cannot be used as a query value".into(),
            ));
        }
        let mut out = Vec::new();
        self.lower_cased().write_data(&mut out)?;
        Ok(out)
    }

    /// Decodes a value index key written for scalar type `t`.
    pub(crate) fn from_index_key(t: u8, key: &[u8]) -> Result<Value> {
        Ok(read_scalar(t, key)?.0)
    }

    /// Java `compareTo` of two scalars of the same type (strings by UTF-16
    /// code units, case-sensitive); `None` for different types or sets.
    pub(crate) fn java_compare_to(&self, other: &Value) -> Option<Ordering> {
        Some(match (self, other) {
            (Value::String(x), Value::String(y)) => x.encode_utf16().cmp(y.encode_utf16()),
            (Value::Set(_), _) | (_, Value::Set(_)) => return None,
            (a, b) if a.type_id() == b.type_id() => java_compare(a, b),
            _ => return None,
        })
    }
}

fn read_scalar(t: u8, data: &[u8]) -> Result<(Value, usize)> {
    let first = || {
        data.first()
            .copied()
            .ok_or_else(|| Error::Corrupted("truncated property value".into()))
    };
    Ok(match t {
        type_id::INT => (Value::Int(codec::decode_i32(data)?), 4),
        type_id::LONG => (Value::Long(codec::decode_i64(data)?), 8),
        type_id::STRING => {
            let (s, n) = codec::read_string(data)?;
            (Value::String(s.unwrap_or_default()), n)
        }
        type_id::DOUBLE => (Value::Double(codec::decode_f64(data)?), 8),
        type_id::BYTE => (Value::Byte(codec::decode_i8(first()?)), 1),
        type_id::BOOL => (Value::Bool(codec::decode_bool(first()?)), 1),
        type_id::SHORT => (Value::Short(codec::decode_i16(data)?), 2),
        type_id::FLOAT => (Value::Float(codec::decode_f32(data)?), 4),
        other => {
            return Err(Error::Unsupported(format!(
                "property type id {other} (custom Java property types are not supported)"
            )));
        }
    })
}

fn canonical_f64(v: f64) -> u64 {
    if v.is_nan() {
        0x7ff8_0000_0000_0000
    } else {
        v.to_bits()
    }
}

fn canonical_f32(v: f32) -> u32 {
    if v.is_nan() { 0x7fc0_0000 } else { v.to_bits() }
}

/// Java `String.toLowerCase()` with a non-Turkic default locale. Rust's
/// `to_lowercase` implements the same Unicode mapping, including the final
/// sigma rule.
pub(crate) fn java_lower_case(s: &str) -> String {
    s.to_lowercase()
}

/// `Double.compare`: like `total_cmp` (`-0.0 < 0.0`), but every NaN is the largest.
fn java_compare_f64(a: f64, b: f64) -> Ordering {
    match (a.is_nan(), b.is_nan()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        (false, false) => a.total_cmp(&b),
    }
}

/// Java's order of set items (`ComparableSet` comparator).
fn java_compare(a: &Value, b: &Value) -> Ordering {
    match (a, b) {
        (Value::Int(x), Value::Int(y)) => x.cmp(y),
        (Value::Long(x), Value::Long(y)) => x.cmp(y),
        (Value::Byte(x), Value::Byte(y)) => x.cmp(y),
        (Value::Short(x), Value::Short(y)) => x.cmp(y),
        (Value::Bool(x), Value::Bool(y)) => x.cmp(y),
        (Value::Double(x), Value::Double(y)) => java_compare_f64(*x, *y),
        (Value::Float(x), Value::Float(y)) => java_compare_f64(f64::from(*x), f64::from(*y)),
        (Value::String(x), Value::String(y)) => compare_ignore_case(x, y),
        _ => Ordering::Equal,
    }
}

/// `String.compareToIgnoreCase`, per code point.
fn compare_ignore_case(a: &str, b: &str) -> Ordering {
    fn single(mut it: impl Iterator<Item = char>, c: char) -> char {
        match (it.next(), it.next()) {
            (Some(x), None) => x,
            _ => c,
        }
    }
    let fold = |c: char| {
        let u = single(c.to_uppercase(), c);
        single(u.to_lowercase(), u)
    };
    let mut ai = a.chars();
    let mut bi = b.chars();
    loop {
        match (ai.next(), bi.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x != y => {
                let ord = fold(x).cmp(&fold(y));
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            _ => {}
        }
    }
}

/// Builds a set the way Java's `TreeSet` does: items added in the given
/// order, an item equal to an existing one (ignoring case for strings) is
/// dropped, the result is in comparator order.
pub(crate) fn java_set(items: impl IntoIterator<Item = Value>) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for item in items {
        if let Err(pos) = out.binary_search_by(|e| java_compare(e, &item)) {
            out.insert(pos, item);
        }
    }
    out
}

/// Types that can be stored as a property (`Entity::set`).
pub trait PropertyValue {
    /// Converts into a [`Value`].
    fn into_value(self) -> Value;
}

/// Types a property can be read as (`Entity::get`).
pub trait FromValue: Sized {
    /// Name used in [`Error::TypeMismatch`].
    const TYPE_NAME: &'static str;
    /// Converts from a [`Value`]; `None` if the stored type differs.
    fn from_value(v: Value) -> Option<Self>;
}

macro_rules! scalar {
    ($t:ty, $variant:ident, $name:literal) => {
        impl PropertyValue for $t {
            fn into_value(self) -> Value {
                Value::$variant(self)
            }
        }
        impl FromValue for $t {
            const TYPE_NAME: &'static str = $name;
            fn from_value(v: Value) -> Option<Self> {
                match v {
                    Value::$variant(x) => Some(x),
                    _ => None,
                }
            }
        }
    };
}

scalar!(i32, Int, "i32");
scalar!(i64, Long, "i64");
scalar!(String, String, "String");
scalar!(f64, Double, "f64");
scalar!(i8, Byte, "i8");
scalar!(bool, Bool, "bool");
scalar!(i16, Short, "i16");
scalar!(f32, Float, "f32");

impl PropertyValue for &str {
    fn into_value(self) -> Value {
        Value::String(self.to_owned())
    }
}

impl PropertyValue for &String {
    fn into_value(self) -> Value {
        Value::String(self.clone())
    }
}

impl PropertyValue for Value {
    fn into_value(self) -> Value {
        self
    }
}

impl FromValue for Value {
    const TYPE_NAME: &'static str = "Value";
    fn from_value(v: Value) -> Option<Self> {
        Some(v)
    }
}

/// Sets of strings follow Java's case-insensitive set semantics: of items
/// that differ only in case, the first in byte order is kept.
impl<T: PropertyValue + Ord> PropertyValue for BTreeSet<T> {
    fn into_value(self) -> Value {
        Value::Set(java_set(self.into_iter().map(PropertyValue::into_value)))
    }
}

impl<T: FromValue + Ord> FromValue for BTreeSet<T> {
    const TYPE_NAME: &'static str = "BTreeSet";
    fn from_value(v: Value) -> Option<Self> {
        match v {
            Value::Set(items) => items.into_iter().map(T::from_value).collect(),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_roundtrip() {
        let values = [
            Value::Int(-5),
            Value::Long(1 << 40),
            Value::String("Zażółć \u{1F681} a\0b".into()),
            Value::Double(-0.0),
            Value::Byte(-1),
            Value::Bool(true),
            Value::Short(-12),
            Value::Float(1.25),
            Value::Set(vec![Value::String("a".into()), Value::String("B".into())]),
        ];
        for v in values {
            let e = v.to_entry().unwrap();
            assert!(Value::from_entry(&e).unwrap().java_equals(&v), "{v:?}");
        }
    }

    #[test]
    fn set_order_follows_java() {
        let s = java_set(["b", "Alpha", "c", "beta", "ALPHA"].map(|s| Value::String(s.into())));
        let names: Vec<_> = s
            .iter()
            .map(|v| match v {
                Value::String(s) => s.as_str(),
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(names, ["Alpha", "b", "beta", "c"]);
        let d = java_set([f64::NAN, 1.0, -0.0, 0.0].map(Value::Double));
        assert!(matches!(d[0], Value::Double(x) if x.to_bits() == (-0.0f64).to_bits()));
        assert!(matches!(d[3], Value::Double(x) if x.is_nan()));
    }

    #[test]
    fn index_keys_are_lower_case() {
        let v = Value::String("MiXeD".into());
        assert_eq!(v.index_keys().unwrap(), vec![b"mixed\0".to_vec()]);
        assert_eq!(
            Value::Int(1).index_keys().unwrap(),
            vec![vec![0x80, 0, 0, 1]]
        );
    }
}
