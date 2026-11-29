//! `DatabaseRoot` record and the MetaTree (Java: `DatabaseRoot`,
//! `MetaTreeImpl`, `TreeMetaInfo`).
//!
//! `DatabaseRoot` (loggable type 1, structure id 0): three varints — MetaTree
//! root address, last structure id, and `root + lastStructureId + 199` as a
//! checksum.
//!
//! The MetaTree is a BTree without duplicates, structure id 1, with two kinds
//! of keys:
//! * store name (`StringBinding`) → flags byte (`1` duplicates, `2` key
//!   prefixing), varint `0` (legacy), varint structure id;
//! * structure id (`LongBinding` compressed) → varint root address of the
//!   store's tree.

use crate::entitystore::codec::{
    read_str, read_varint, write_compressed_u64, write_string, write_varint,
};
use crate::entitystore::error::{Error, Result};
use crate::entitystore::logfile::{DATABASE_ROOT_TYPE, LogReader, Loggable};
use crate::entitystore::tree::{Tree, TreeKind};

/// Structure id of the MetaTree.
pub(crate) const META_TREE_ID: u32 = 1;
/// Name of the GC utilization profile store, hidden from store listings.
pub(crate) const UTILIZATION_PROFILE_STORE: &str = "exodus.gc.up";
const MAGIC_DIFF: u64 = 199;
const DUPLICATES_BIT: u8 = 1;
const KEY_PREFIXING_BIT: u8 = 2;

/// Decoded `DatabaseRoot` record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DatabaseRoot {
    /// Address of the record itself.
    pub address: u64,
    /// Root address of the MetaTree.
    pub meta_root: u64,
    /// Highest structure id handed out so far.
    pub last_structure_id: u32,
}

impl DatabaseRoot {
    /// Parses a type-1 record; `Ok(None)` if the checksum does not match
    /// (Java: `DatabaseRoot.isValid`).
    pub fn parse(l: &Loggable) -> Result<Option<Self>> {
        if l.kind != DATABASE_ROOT_TYPE {
            return Err(Error::Corrupted(format!(
                "expected a DatabaseRoot at {}, found type {}",
                l.address, l.kind
            )));
        }
        let (meta_root, a) = read_varint(&l.data)?;
        let (last_id, b) = read_varint(&l.data[a..])?;
        let (check, _) = read_varint(&l.data[a + b..])?;
        let valid = meta_root
            .checked_add(last_id)
            .and_then(|s| s.checked_add(MAGIC_DIFF))
            == Some(check);
        let last_structure_id = u32::try_from(last_id)
            .map_err(|_| Error::Corrupted("last structure id out of range".into()))?;
        Ok(valid.then_some(Self {
            address: l.address,
            meta_root,
            last_structure_id,
        }))
    }

    /// Reads and validates the `DatabaseRoot` at `address`.
    pub fn read(log: &LogReader, address: u64) -> Result<Self> {
        Self::parse(&log.read(address)?)?
            .ok_or_else(|| Error::Corrupted(format!("invalid DatabaseRoot at {address}")))
    }
}

/// One store as listed in the MetaTree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StoreMeta {
    pub name: String,
    pub structure_id: u32,
    pub kind: TreeKind,
}

/// MetaTree key of a store name (`StringBinding`).
pub(crate) fn store_name_key(name: &str) -> Vec<u8> {
    let mut k = Vec::with_capacity(name.len() + 1);
    write_string(&mut k, Some(name));
    k
}

/// MetaTree key of a structure id (`LongBinding` compressed).
pub(crate) fn structure_id_key(structure_id: u32) -> Vec<u8> {
    let mut k = Vec::with_capacity(5);
    write_compressed_u64(&mut k, u64::from(structure_id));
    k
}

/// `TreeMetaInfo` value: flags, varint 0 (legacy), varint structure id.
pub(crate) fn encode_tree_meta(kind: TreeKind, structure_id: u32) -> Vec<u8> {
    let mut v = Vec::with_capacity(7);
    let mut flags = 0;
    if kind.duplicates {
        flags |= DUPLICATES_BIT;
    }
    if kind.prefixing {
        flags |= KEY_PREFIXING_BIT;
    }
    v.push(flags);
    write_varint(&mut v, 0);
    write_varint(&mut v, u64::from(structure_id));
    v
}

/// `DatabaseRoot` record data.
pub(crate) fn encode_database_root(meta_root: u64, last_structure_id: u32) -> Vec<u8> {
    let mut d = Vec::with_capacity(12);
    write_varint(&mut d, meta_root);
    write_varint(&mut d, u64::from(last_structure_id));
    write_varint(
        &mut d,
        meta_root + u64::from(last_structure_id) + MAGIC_DIFF,
    );
    d
}

/// Parses a `TreeMetaInfo` value; `None` unless it is exactly
/// `flags, 0, varint id` with known flags.
pub(crate) fn parse_tree_meta(value: &[u8]) -> Option<(TreeKind, u32)> {
    let (&flags, rest) = value.split_first()?;
    if flags & !(DUPLICATES_BIT | KEY_PREFIXING_BIT) != 0 {
        return None;
    }
    let (legacy, a) = read_varint(rest).ok()?;
    let (id, b) = read_varint(&rest[a..]).ok()?;
    if legacy != 0 || a + b != rest.len() {
        return None;
    }
    Some((
        TreeKind {
            duplicates: flags & DUPLICATES_BIT != 0,
            prefixing: flags & KEY_PREFIXING_BIT != 0,
        },
        u32::try_from(id).ok()?,
    ))
}

/// Read view of the MetaTree.
#[derive(Debug, Clone)]
pub(crate) struct MetaTree<'a> {
    tree: Tree<'a>,
}

impl<'a> MetaTree<'a> {
    /// Opens the MetaTree of `root`.
    pub fn open(log: &'a LogReader, root: &DatabaseRoot) -> Result<Self> {
        let kind = TreeKind {
            duplicates: false,
            prefixing: false,
        };
        Ok(Self {
            tree: Tree::open(log, kind, Some(root.meta_root))?,
        })
    }

    /// All stores, in MetaTree (byte) order, including internal ones.
    ///
    /// A key is a store name iff it ends with `00` **and** its value parses
    /// exactly as `TreeMetaInfo`. Java only checks the trailing `00`, which
    /// also matches structure-id keys of ids divisible by 256 (`11 00` for
    /// 256); their values (a minimal varint address) never parse as
    /// `TreeMetaInfo`.
    pub fn stores(&self) -> Result<Vec<StoreMeta>> {
        let mut out = Vec::new();
        let mut c = self.tree.cursor();
        while c.next()? {
            if c.key().last() != Some(&0) {
                continue;
            }
            let Some((kind, structure_id)) = parse_tree_meta(c.value()) else {
                continue;
            };
            let (name, _) = read_str(c.key())?;
            let Some(name) = name else { continue };
            out.push(StoreMeta {
                name: name.into_owned(),
                structure_id,
                kind,
            });
        }
        Ok(out)
    }

    /// Meta information of the store `name`, if it exists.
    pub fn store(&self, name: &str) -> Result<Option<StoreMeta>> {
        let mut key = Vec::with_capacity(name.len() + 1);
        write_string(&mut key, Some(name));
        let Some(value) = self.tree.get(&key)? else {
            return Ok(None);
        };
        let (kind, structure_id) = parse_tree_meta(&value).ok_or_else(|| {
            Error::Corrupted(format!("invalid meta information of store '{name}'"))
        })?;
        Ok(Some(StoreMeta {
            name: name.to_owned(),
            structure_id,
            kind,
        }))
    }

    /// Store names as Java's `getAllStoreNames` lists them (the GC
    /// utilization profile is hidden).
    pub fn user_store_names(&self) -> Result<Vec<String>> {
        Ok(self
            .stores()?
            .into_iter()
            .filter(|s| s.name != UTILIZATION_PROFILE_STORE)
            .map(|s| s.name)
            .collect())
    }

    /// Root address of the tree with `structure_id`, `None` if it has none.
    pub fn root_address(&self, structure_id: u32) -> Result<Option<u64>> {
        let mut key = Vec::with_capacity(9);
        write_compressed_u64(&mut key, u64::from(structure_id));
        match self.tree.get(&key)? {
            None => Ok(None),
            Some(v) => Ok(Some(read_varint(&v)?.0)),
        }
    }
}
