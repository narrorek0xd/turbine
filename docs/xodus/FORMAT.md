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
