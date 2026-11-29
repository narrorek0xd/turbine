package turbine.xodus.fixtures

import jetbrains.exodus.ByteIterable
import jetbrains.exodus.env.Environments
import jetbrains.exodus.env.StoreConfig
import java.io.File
import kotlin.system.exitProcess

/**
 * Fixture generator / verifier for `turbine::entitystore`, backed by the real Xodus.
 *
 * Subcommands (see docs/entitystore and section 8 of the task spec):
 *   gen-vectors <out.json>          encoding test vectors (M1)
 *   gen-env <dir> <scenario>        environments (M2+)
 *   gen-entity <dir>                entity store (M7)
 *   dump <dir>                      canonical text dump of every store
 *   dump-log <dir>                  files, startup metadata and every loggable (M2)
 *   verify <dir>                    open with Java, dump + queries (M5/M8)
 */
fun main(args: Array<String>) {
    if (args.isEmpty()) usage()
    try {
        when (args[0]) {
            "gen-env" -> genEnv(arg(args, 1), arg(args, 2))
            "dump" -> print(onCopy(File(arg(args, 1))) { dumpEnv(it) })
            "dump-log" -> print(dumpLog(File(arg(args, 1))))
            "gen-vectors" -> genVectors(File(arg(args, 1)))
            "verify" -> print(onCopy(File(arg(args, 1))) { dumpEnv(it, readOnly = false) })
            "verify-gc" -> print(onCopy(File(arg(args, 1))) { verifyWithGc(it) })
            "append" -> appendFromJava(File(arg(args, 1)))
            "lock-hold" -> lockHold(File(arg(args, 1)))
            "try-open" -> tryOpen(File(arg(args, 1)))
            "gen-entity" -> genEntity(File(arg(args, 1)))
            "dump-entities" -> print(onCopy(File(arg(args, 1))) { dumpEntities(it) })
            "verify-entity" -> print(onCopy(File(arg(args, 1))) { dumpEntities(it, readOnly = false) })
            "gen-query" -> genQuery(File(arg(args, 1)))
            "bench" -> print(bench())
            "run-queries" -> print(onCopy(File(arg(args, 1))) { runQueries(it, File(arg(args, 2))) })
            "verify-no-refactoring" -> print(onCopy(File(arg(args, 1))) { verifyNoRefactoring(it) })
            else -> usage()
        }
    } catch (e: Exception) {
        e.printStackTrace()
        exitProcess(1)
    }
}

private fun arg(args: Array<String>, i: Int): String = args.getOrNull(i) ?: usage()

private fun usage(): Nothing {
    System.err.println(
        """usage: xodus-fixtures <command>
          |  gen-vectors <out.json>
          |  gen-env <dir> <scenario>      scenarios: ${ENV_SCENARIOS.keys.joinToString()}
          |  gen-entity <dir>        the entity-store scenario
          |  dump-entities <dir>     canonical entity dump (read-only)
          |  verify-entity <dir>     open a copy read-write (Java init + refactorings), entity dump
          |  gen-query <dir>         the query scenario (M8)
          |  bench                   the workloads of crates/turbine/benches/entitystore.rs (M9)
          |  run-queries <dir> <queries.txt>   run the query set, print ids in iteration order
          |  verify-no-refactoring <dir>       open a copy read-write; fail if Java changed anything
          |  dump <dir>
          |  dump-log <dir>
          |  verify <dir>      open a copy read-write (Java's checks run), print the dump
          |  verify-gc <dir>   like verify, but with Java's GC enabled (its log shows whether the
          |                    utilization profile is reused or recomputed)
          |  append <dir>      write the store "java" in place (Java appends to a Rust log)
          |  lock-hold <dir>   open, print "locked", wait until killed
          |  try-open <dir>    print "opened" (exit 0) or "locked" (exit 3)""".trimMargin()
    )
    exitProcess(2)
}

fun fail(msg: String): Nothing {
    System.err.println(msg)
    exitProcess(1)
}

/**
 * Canonical dump: stores sorted by name, entries in cursor order, keys and
 * values in lowercase hex; byte strings longer than 64 bytes are written as
 * `#<length>:<xxh64 seed 0, hex>`. The Rust side produces the same text.
 */
fun dumpEnv(dir: File, readOnly: Boolean = true): String =
    dumpEnvWith(dir, fixtureConfig().setEnvIsReadonly(readOnly))

fun dumpEnvWith(dir: File, cfg: jetbrains.exodus.env.EnvironmentConfig): String {
    val sb = StringBuilder()
    val env = Environments.newInstance(dir, cfg)
    try {
        env.executeInReadonlyTransaction { txn ->
            for (name in env.getAllStoreNames(txn).sorted()) {
                val store = env.openStore(name, StoreConfig.USE_EXISTING, txn)
                val cfg = store.config
                sb.append("store ").append(name)
                    .append(" duplicates=").append(cfg.duplicates)
                    .append(" prefixing=").append(cfg.prefixing)
                    .append(" count=").append(store.count(txn)).append('\n')
                store.openCursor(txn).use { c ->
                    while (c.next) {
                        sb.append("  ").append(hex(c.key)).append(' ').append(hex(c.value)).append('\n')
                    }
                }
            }
        }
    } finally {
        env.close()
    }
    return sb.toString()
}

private fun hex(b: ByteIterable): String {
    val bytes = b.bytesUnsafe
    if (b.length > 64) {
        val h = jetbrains.exodus.log.BufferedDataWriter.xxHash.hash(bytes, 0, b.length, 0L)
        return "#${b.length}:${"%016x".format(h)}"
    }
    val sb = StringBuilder(b.length * 2)
    for (i in 0 until b.length) sb.append("%02x".format(bytes[i]))
    return sb.toString()
}
