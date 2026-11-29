# Xodus reference

The source of truth for the on-disk format is the Xodus code at:

| | |
|---|---|
| Repository | https://github.com/JetBrains/xodus |
| Branch | `release-3.1` |
| Commit | `1fc46311839f02e05b8fda87ad134e11de456b9f` (2026-11-20, "Merge pull request #323 from JetBrains/ls/expired-cached-count") |
| Published artifact | `org.jetbrains.xodus:xodus-*:3.1.108` from `https://packages.jetbrains.team/maven/p/xodus/xodus-daily` |
| Java runtime | 21+ (the 3.1.x artifacts require it) |
| Local clone | `../xodus-ref` (outside the workspace, not committed) |

## Why 3.1.x and not 2.x

The task spec says "Xodus 2.x", but the format it describes (xxHash64 page
footers, `startup-metadata-{0,1}`, environment format version 2) only exists in
the 3.x line. The latest Maven Central release, `2.0.1` (tag `v2.0.1`, commit
`6bd73b6`, 2022-03-29), has neither page hashes nor `startup-metadata`. 3.x
migrates a 2.0.1 database on open, but 2.0.1 cannot open a 3.x database.

Decision (confirmed by the project owner on 2026-11-29): target **3.1.x**. JVM
services that share databases with `turbine::entitystore` must use Xodus 3.1.x.

## Verification of the pin

The `-sources.jar` files of `xodus-environment`, `xodus-entity-store`,
`xodus-openAPI` and `xodus-utils` 3.1.108 were unpacked and compared
byte-for-byte with `release-3.1 @ 1fc4631`: 563 of 563 source files are identical.

`master` (`18f5737`, 2025-09-25) is older than `release-3.1` and differs in
format-relevant code (`Log.kt` ~600 lines, `PatriciaTreeMutable.kt`,
`GarbageCollector.kt`), so it is **not** the reference.

## Re-creating the clone

```bash
git clone --filter=blob:none --branch release-3.1 https://github.com/JetBrains/xodus ../xodus-ref
```

```bash
git -C ../xodus-ref checkout 1fc46311839f02e05b8fda87ad134e11de456b9f
```

When bumping the pin, update `tools/xodus-fixtures/gradle.properties`
(`xodusVersion`), this file, and regenerate every committed fixture.
