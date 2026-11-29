# Xodus on-disk format (verified)

Verified against Xodus `release-3.1 @ 1fc4631` / 3.1.108 (see `REFERENCE.md`).
Each section is marked with the milestone that verified it against data
produced by Java. Sections without a marker are not written yet.

## 1. Encodings (verified in M1, 785 Java vectors)

All multi-byte integers are big-endian unless stated otherwise. Keys are
compared as unsigned byte strings.

### 1.1 Log varint — `CompressedUnsignedLongByteIterable`
7 bits per byte, least significant group first; bit `0x80` marks the **last**
byte. `0 → 80`, `127 → ff`, `128 → 00 81`, `16384 → 00 00 81`. Only values
`0..=i64::MAX` are produced. Not order-preserving.

### 1.2 Compressed long / int — `LongBinding.writeCompressed`, `IntegerBinding.writeCompressed`
Let `n` be the number of significant bytes of `v` (`0` for `v = 0`).

- long (`L = 4` length bits, `V = 4` value bits), int (`L = 3`, `V = 5`).
- `v = 0` → `00`.
- If the most significant byte is `< 2^V`: header = `((n-1) << V) | msb`,
  followed by the remaining `n-1` bytes.
- Otherwise: header = `n << V`, followed by all `n` bytes.

Examples (long): `15 → 0f`, `16 → 10 10`, `255 → 10 ff`, `256 → 11 00`,
`i64::MAX → 80 7f ff ff ff ff ff ff ff`. Order-preserving for unsigned values.

Zigzag variants (`signedLongToCompressedEntry`, `signedIntToCompressedEntry`):
`zz = (v << 1) ^ (v >> 63)` (or `>> 31`), then as above; rejected when
`zz < 0`.

### 1.3 Compressed unsigned long array — `CompressedUnsignedLongArrayByteIterable`
Empty array: no bytes. Otherwise one byte `w = max(1, bytes needed by the
largest value)` (`1..=8`) followed by every value in `w` bytes big-endian.
The element count is stored elsewhere (in the page header).

### 1.4 Fixed-width bindings
| Type | Encoding |
|---|---|
| `long` / `int` / `short` | big-endian two's complement with the sign bit flipped |
| `byte` | `v ^ 0x80` (also the *type byte* of loggables and property values) |
| `boolean` | `00` / `01`; any non-zero byte reads as `true` |
| `double` / `float` (`SignedDoubleBinding`, `SignedFloatBinding`) | NaN canonicalized (`7ff8000000000000` / `7fc00000`); if the sign bit is set flip **all** bits, else flip only the sign bit; big-endian. `-0.0 → 7fff…ff`, `+0.0 → 8000…00` |
| unsigned `double` / `float` (`DoubleBinding`, `FloatBinding`) | raw IEEE bits (NaN canonicalized); negative values rejected |

### 1.5 String — `StringBinding`, `UTFUtil`
Java modified UTF-8 followed by `00`: `U+0000 → c0 80`, `U+0001..U+007F` one
byte, up to `U+07FF` two bytes, up to `U+FFFF` three bytes, characters
outside the BMP as a UTF-16 surrogate pair = two 3-byte sequences (e.g.
`U+1F681 → ed a0 bd ed ba 81`). Empty string → `00`; `null` → `ff 00`. The
body never contains `00` or `ff`.

## 2. Log (verified in M2, 12 Java fixtures)

### 2.1 Files
- One address space split into files of `fileLengthBoundary` bytes (default 8 MiB), each starting at a multiple of it.
- Name: `address / 1024` in base32 with the alphabet `0123456789abcdefghijklmnopqrstuv`, left-padded to 11 characters, plus `.xd` (`0 → 00000000000.xd`, `8 MiB → 00000000800.xd`, `512 KiB → 000000000g0.xd`).
- Every file except the last is exactly `fileLengthBoundary` long. Gaps (deleted files) are allowed.

### 2.2 Pages
- `pageSize` bytes (default 65536, a power of two). The last 8 bytes are the footer: xxHash64 with seed `0xADEF1279A` of the first `pageSize − 8` bytes, big-endian.
- Footers occupy addresses but hold no record bytes; records continue on the next page. `adjust(a, n)` = `page(a) + w + (w / (pageSize − 8)) · 8` with `w = (a − page(a)) + n`.
- The last page of the last file may be *partially written* (file length not a multiple of `pageSize`). Its valid part ends after the last hash-code record (`FF` + 8-byte hash) whose hash equals xxHash64(seed `0xADEF1279A`) of the page bytes before that record.

### 2.3 Records (loggables)
| Bytes | Meaning |
|---|---|
| `type ^ 0x80` | type `0..=0x7F`; a byte `< 0x80` (negative type) is corruption |
| varint | structure id (non-negative int) |
| varint | data length (`≤ fileLengthBoundary`) |
| data | `length` bytes, may span pages, never files |

Special types: `0` null (one byte `80`, padding; end = `adjust(address, 1)`), `0x7F` hash code (`FF` + 8 bytes, no structure id or length), `1` `DatabaseRoot`, `2..=43` tree records (section 3).

Writer rules: a record shorter than `pageSize / 16` that would not fit in the rest of the page is preceded by null padding up to the footer; when a sync happens with ≤ 17 bytes left in the page, the page is padded instead of getting a hash-code record; on close the last page is padded.

### 2.4 `startup-metadata-0` / `startup-metadata-1`
45 bytes, big-endian: hash 8 (xxHash64 seed `0xADEF1279A` of bytes `8..45`) · file version 8 · format version 4 (`1`) · environment format version 4 (`2`) · root address 8 · page size 4 · file length boundary 8 · closed flag 1. The valid file (size and hash) with the higher version wins. Only one file exists in steady state: open writes a stub (root `-1`, not closed) to the other file and deletes the old one; close switches again and stores the real root with the closed flag.

## 3. Trees (verified in M3, 14 Java fixtures)

A store's flags pick the tree: no `KEY_PREFIXING` → BTree, with it → Patricia. Keys compare as unsigned bytes. "varint" is the log varint (§1.1).

### 3.1 BTree records
| Type | Content |
|---|---|
| 2 / 3 | root, bottom / internal: varint tree size, page data |
| 4 / 5 | page, bottom / internal: page data |
| 6 | leaf: varint key length, key, value = rest of the record |
| 7 / 8 | key with ≥ 2 values, sub-tree root bottom / internal: varint key length, key, varint `(dupCount << 1) \| hasBackRef`, optional varint back-ref offset, page data |
| 9 / 10 | duplicates sub-tree page, bottom / internal |
| 11 | duplicate leaf: varint length, the **value** (as the leaf's key), nothing else |

Page data: varint `(count << 1) | flag`; if `count > 0`: width byte `w` (1..=8) + `count` leaf addresses of `w` bytes big-endian; internal pages then a width byte + `count` child page addresses. Pages store no key bytes; key `i` of an internal page is the leaf address of the smallest key below child `i`. Lookup: binary search the leaf keys; in an internal page descend into child `exact` or `max(insertionPoint − 1, 0)`. A key with a single value is a plain leaf 6; from two values on it is a 7/8 leaf whose sub-tree is ordered by value. Defaults: 128 entries per page, 8 per duplicates page.

### 3.2 Patricia records
Type `12 + bits`, bits: `1` key, `2` value, `4` children, `8` root, `16` root with back-reference. Root records start with varint tree size (and varint back-reference with bit `16`). Then `[varint len + key suffix] [varint len + value] [children]`.

Children v1: varint `(count << 3) | (w − 1)`, then per child its first byte and `w`-byte big-endian address, ascending by first byte.
Children v2: varint `((count + 257) << 3) | (w − 1)`, varint base address, then: `count = 256` → 256 relative addresses; `count ≤ 32` → `count` first bytes, then relative addresses; otherwise a 256-bit bitset (4 big-endian longs; bit `b % 64` of long `b / 64` marks first byte `b`), then relative addresses. Address = base + relative. Java writes v2 only with `useVersion1Format = false` (see errata 19).

A node's full key is `parent key + first byte + key suffix`; in key order the node's own value precedes its children.

Duplicates (`PatriciaTreeWithDuplicates`): pair (k, v) is the key `escape(k) 00 escape(v)` with value `varint(len(k))`; `escape`: `00 → 01 01`, `01 → 01 02`.

## 4. DatabaseRoot and MetaTree (verified in M3)

`DatabaseRoot`: type 1, structure id 0, data = varint MetaTree root address, varint last structure id, varint `root + lastStructureId + 199`.

MetaTree: BTree without duplicates, structure id 1.
- store name (`StringBinding`) → flags byte (`1` duplicates, `2` key prefixing), varint `0`, varint structure id;
- structure id (`LongBinding` compressed) → varint root address of the store's tree.

A key is a store name iff it ends with `00` and its value is exactly a flags/`0`/id triple (errata 21). `exodus.gc.up` (GC utilization profile) is an internal store.

## 5. Writing (verified in M5: byte-identical with Java for 9 scenarios)

### 5.1 Log writer
- Records are appended to the current page; a completed page gets its footer. A record shorter than `pageSize / 16` that would not fit into the rest of the page is preceded by null padding to the footer. A record that does not fit into the current file: `write` pads the file with nulls and retries in the next file; `tryWrite` pads and reports failure.
- `flush` appends the incomplete page's new bytes without a footer. `sync` first appends a hash-code record (`FF` + xxHash64 of the page bytes before it), or pads the page if ≤ 17 bytes are left, then `fsync`s. Close pads the last page.
- Full files are `fsync`ed and made read-only.

### 5.2 Commit
1. MetaTree: delete name and id keys of removed stores; put name keys of created stores (`flags, 00, id`).
2. Every modified tree is saved (BTree: new leaves, then pages bottom-up, root record last; Patricia: nodes children-first, largest first byte first, root last) and its id key gets `varint(root address)`.
3. The MetaTree is saved like any BTree (structure id 1).
4. `DatabaseRoot(metaRoot, lastStructureId, metaRoot + lastStructureId + 199)`.
5. Flush; sync if `durableWrite` or the sync period elapsed.

A new environment starts with an empty MetaTree root (`82 81 82 80 81`: type 2, structure 1, data `80 81`) and `DatabaseRoot(0, 1, 200)`.

### 5.3 Open / close
- Open writable: lock `xd.lck`; if not closed correctly, cut the log after the last valid `DatabaseRoot` and complete its page; write the "open" stub metadata (§2.4).
- Close: pad the last page, `fsync`, write metadata with the root address and the closed flag.

## 6. Garbage collection (verified in M6 against Java 3.1)

### 6.1 Utilization profile — store `exodus.gc.up`

- Internal store (hidden from `getAllStoreNames`), BTree without duplicates, present only when GC is enabled.
- Key: file address (multiple of the file size) as `LongBinding.writeCompressed`; value: free bytes in that file as a log varint.
- Consistent iff the keys with non-zero values are exactly the existing `.xd` files; otherwise Java recomputes it from all reachable records (the MetaTree is not counted).
- Written after each cleaning commit and on close (in its own commit).

### 6.2 Accounting

- Free bytes of a file grow by the full length (header + data) of every record a commit makes unreachable, by null padding written in that file (with the page footers it spans), and by the previous `DatabaseRoot`.
- Useful file size = file size minus one footer (8 bytes) per page.

### 6.3 Cycle

1. Candidates: all files except the newest `gc.fileMinAge` (default 2) and files already waiting for deletion; a file without an entry counts as entirely free.
2. Files with more than `100 − gc.minUtilization` % free, most free first, are taken until the total free share of the candidates drops to that limit.
3. One write transaction walks every store, the profile store and the MetaTree, rewrites every reachable page/node in the chosen files, resets their entries to 0, saves the profile and commits.
4. A cleaned file is deleted once no snapshot older than the cleaning commit is alive and `gc.filesDeletionDelay` has passed. Deleted files leave gaps in the address space (section 2.1).

## 7. Entity store, v1 format (verified in M7: content identical with Java)

Prefix `<s>.` = store name and a dot (`persistentEntityStore.` by default); `<t>` = entity type id. Encodings: `Lc` = `LongBinding` compressed, `Ic` = `IntegerBinding` compressed, `Str` = `StringBinding`, `PK` = `PropertyKey` = `Lc(localId) Ic(fieldId)`.

| Store | Tree | Key → value |
|---|---|---|
| `sequences` (no prefix) | BTree | raw UTF-8 name → `Lc(last value)` |
| `<s>.entity.types`, `<s>.property.types`, `<s>.link.types` | BTree | `Str(name)` → `Ic(id)`; `#reverse`: `Ic(id)` → `Str(name)` |
| `<s>.property.custom.types` (+ `#reverse`) | Patricia | custom Java types (empty; unsupported) |
| `<s>.entities#<t>` | Patricia | `Lc(localId)` → `Ic(0)` |
| `<s>.properties#<t>` | BTree | `PK(localId, propId)` → `type ^ 0x80` + value |
| `<s>.properties#<t>#all_idx` | Patricia dup | `Ic(propId)` → `Lc(localId)` |
| `<s>.properties#<t>#value_idx<propId>` | BTree dup | value without type (strings lower-cased, one entry per set item) → `Lc(localId)` |
| `<s>.links#<t>` | Patricia dup | `PK(localId, linkId)` → `Ic(linkId) Ic(targetType) Lc(targetLocal)` |
| `<s>.links#<t>#reverse` | Patricia dup | the same pairs reversed |
| `<s>.links#<t>#all_idx` | Patricia dup | `Ic(linkId)` → `Lc(localId)` |
| `<s>.blobs#<t>` | BTree | `PK(localId, blobId)` → `Lc(handle)` [+ varint size + bytes if inline] |
| `<s>.blobs#<t>#all_idx` | Patricia dup | `Ic(blobId)` → `Lc(localId)` |
| `<s>.blobFileLengths` | Patricia | `Lc(handle)` → `Lc(length)` |
| `<s>.----internal.settings----` | BTree | `Str` → `Str` (8 keys in a new store) |

Sequences: `<s>.entity.types.sequence`, `<s>.property.types.sequence`, `<s>.link.types.sequence`, `<s>.entities.sequences#<t>`, `blob.handles.sequence`; all start at 0.

Property types: 0 int (4 B), 1 long (8 B), 2 string (`Str`), 3 double, 4 byte (`^0x80`), 5 bool, 6 short, 7 float (signed float encodings, section 1.4), 8 set (`item type ^ 0x80`, then the items in Java order).

Blob handles: `i64::MAX` empty, `i64::MAX − 1` inline (≤ `maxInPlaceBlobSize` = 10 000 bytes), otherwise a file `blobs/<bytes of the handle in hex from the most significant one, all but the last as directories>.blob`; `blobs/version` = big-endian int 1. String blobs use `UTFUtil.writeUTF`.

## 8. Queries (verified in M8: 90 queries identical with Java, order included)

Queries only read the tables of section 7; the result cache lives in memory. What each query reads, and the order Java (and Rust) returns:

| Query | Reads | Order |
|---|---|---|
| all of a type | `entities#<t>` keys | id |
| `find` (equality) | `value_idx<p>`, one key's duplicates | id |
| `find` range / starting with | `value_idx<p>` from `min` while `max.compareTo(key) >= 0` | value (index byte order), then id; set items each |
| with property / blob / links | `#all_idx` of properties / blobs / links, one key | id |
| an entity's links | `links#<t>`, key `PK(local, link)` | target id |
| `findLinks` | `links#<t>#reverse`, key `LinkValue(target)` per target | id (union) |
| sort | `value_idx<p>` forwards / backwards, input as id set | first index entry per entity, then entities without the property |

Lower-casing (index keys and query values) is Java's `String.toLowerCase()`; comparisons that end a range use Java's `compareTo` (strings by UTF-16 units). See SPEC-ERRATA 51–54 for the set operations.
