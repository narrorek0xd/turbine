# Discrepancies between the task spec and the Xodus code

Each entry: spec section · what the spec says · what Xodus actually does
(reference: `release-3.1 @ 1fc4631`, see `REFERENCE.md`) · where in the code.

| # | Spec | Spec says | Xodus does | Code |
|---|---|---|---|---|
| 1 | §0, §2 | Format is "Xodus 2.x" | Page hashes / `startup-metadata` / env format v2 exist only in 3.x; Maven Central 2.0.1 has none of them | `log/StartupMetadata.java` absent at tag `v2.0.1` |
| 2 | §8 | Fixtures need JDK 17+ | Xodus 3.1.x artifacts require Java 21+ | Gradle module metadata of `xodus-environment:3.1.108` |
| 3 | §4.2 | `startup-metadata` is 41 bytes | 45 bytes: hash 8 · file version 8 · format version 4 · env format version 4 · root address 8 · page size 4 · file length boundary 8 · closed flag 1. The hash covers bytes `8..45` | `StartupMetadata.FILE_SIZE` |
| 4 | §4.2 | Alternating writes, starting file unspecified | A fresh environment writes only `startup-metadata-1` first (alternation starts there) | observed in the `empty` fixture; details to be confirmed in M2 |
