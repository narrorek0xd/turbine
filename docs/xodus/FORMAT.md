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
