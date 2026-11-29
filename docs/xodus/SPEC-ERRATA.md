# Discrepancies between the task spec and the Xodus code

Each entry: spec section · what the spec says · what Xodus actually does
(reference: `release-3.1 @ 1fc4631`, see `REFERENCE.md`) · where in the code.

| # | Spec | Spec says | Xodus does | Code |
|---|---|---|---|---|
| 1 | §0, §2 | Format is "Xodus 2.x" | Page hashes / `startup-metadata` / env format v2 exist only in 3.x; Maven Central 2.0.1 has none of them | `log/StartupMetadata.java` absent at tag `v2.0.1` |
| 2 | §8 | Fixtures need JDK 17+ | Xodus 3.1.x artifacts require Java 21+ | Gradle module metadata of `xodus-environment:3.1.108` |
| 3 | §4.2 | `startup-metadata` is 41 bytes | 45 bytes: hash 8 · file version 8 · format version 4 · env format version 4 · root address 8 · page size 4 · file length boundary 8 · closed flag 1. The hash covers bytes `8..45` | `StartupMetadata.FILE_SIZE` |
| 4 | §4.2 | Alternating writes, starting file unspecified | A fresh environment writes only `startup-metadata-1` first (alternation starts there) | observed in the `empty` fixture; details to be confirmed in M2 |
| 5 | §4.1 | `LongBinding`/`IntegerBinding` compressed: header = length + top value bits | Clarification: the top value bits go into the header only when the most significant byte fits (`< 16` / `< 32`); otherwise the header's value bits are `0` and the length counts that byte too. `0` encodes as the single byte `00` | `LongBinding.writeCompressed` |
| 6 | §4.1 | (missing) | Zigzag variants exist: `signedLongToCompressedEntry` / `signedIntToCompressedEntry`. Java throws `IllegalArgumentException` when the zigzag value is negative (`\|v\| ≥ 2^62` / `2^30`); Rust returns `Error::InvalidArgument` | `LongBinding`, `IntegerBinding` |
| 7 | §4.1 | Address array: width byte, then N values | An **empty** array writes nothing, not even the width byte; the width is at least 1 (`logarithm(0) = 1`) | `CompressedUnsignedLongArrayByteIterable` |
| 8 | §4.1 | `double`/`float`: negative → XOR all bits, non-negative → XOR the sign bit | "Negative" means *sign bit set*, so `-0.0` encodes as `7fff…ff` (sorts before `+0.0` = `8000…00`). Java's `doubleToLongBits` / `floatToIntBits` canonicalize every NaN to `0x7ff8000000000000` / `0x7fc00000` first; Rust must do the same (`f64::to_bits` keeps the payload) | `SignedDoubleBinding`, `SignedFloatBinding` |
| 9 | §4.1 | (missing) | Unsigned `DoubleBinding`/`FloatBinding` also exist (raw IEEE bits, reject `v < 0`, accept `-0.0` and NaN). The entity store uses the **signed** ones (`ComparableValueType`); the unsigned ones only matter for legacy data fixed by `refactorFixNegativeFloatAndDoubleProps` | `DoubleBinding`, `ComparableValueType` |
| 10 | §4.1 | String = Java modified UTF-8 + `00`, `null` = `FF 00` | Confirmed; also: characters outside the BMP are written as a surrogate pair of two 3-byte sequences (CESU-8, 6 bytes), the empty string is just `00`. Java strings with unpaired surrogates cannot be represented in Rust and decode to `Error::Corrupted` | `UTFUtil.utfCharsToBytes`, `BindingUtils.readString` |
