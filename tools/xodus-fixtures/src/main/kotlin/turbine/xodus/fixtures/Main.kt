package turbine.xodus.fixtures

import jetbrains.exodus.ByteIterable
import jetbrains.exodus.env.EnvironmentConfig
import jetbrains.exodus.env.Environments
import jetbrains.exodus.env.StoreConfig
import java.io.File
import kotlin.system.exitProcess

/**
 * Fixture generator / verifier for `turbine::xodus`, backed by the real Xodus.
 *
 * Subcommands (see docs/xodus and section 8 of the task spec):
 *   gen-vectors <out.json>          encoding test vectors (M1)
 *   gen-env <dir> <scenario>        environments (M2+)
 *   gen-entity <dir>                entity store (M7)
 *   dump <dir>                      canonical text dump of every store
 *   verify <dir>                    open with Java, dump + queries (M5/M8)
 */
fun main(args: Array<String>) {
    if (args.isEmpty()) usage()
    try {
        when (args[0]) {
            "gen-env" -> genEnv(arg(args, 1), arg(args, 2))
            "dump" -> print(dumpEnv(File(arg(args, 1))))
            "gen-vectors" -> genVectors(File(arg(args, 1)))
            "gen-entity", "verify" ->
                fail("subcommand '${args[0]}' is not implemented yet")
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
          |  gen-entity <dir>
          |  dump <dir>
          |  verify <dir>""".trimMargin()
    )
    exitProcess(2)
}

private fun fail(msg: String): Nothing {
    System.err.println(msg)
    exitProcess(1)
}

/** Environment scenarios; each one gets a fresh directory. */
private val ENV_SCENARIOS: Map<String, (File) -> Unit> = mapOf(
    "empty" to { dir -> Environments.newInstance(dir, EnvironmentConfig()).close() },
)

private fun genEnv(dir: String, scenario: String) {
    val gen = ENV_SCENARIOS[scenario] ?: fail("unknown scenario '$scenario'")
    val target = File(dir)
    if (target.exists()) target.deleteRecursively()
    target.mkdirs()
    gen(target)
    println("generated '$scenario' in ${target.absolutePath}")
}

/**
 * Canonical dump: stores sorted by name, entries in cursor order, keys and
 * values in lowercase hex. The Rust side produces the same text.
 */
fun dumpEnv(dir: File): String {
    val sb = StringBuilder()
    val env = Environments.newInstance(dir, EnvironmentConfig().setEnvIsReadonly(true).setGcEnabled(false))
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
    val sb = StringBuilder(b.length * 2)
    for (i in 0 until b.length) sb.append("%02x".format(bytes[i]))
    return sb.toString()
}
