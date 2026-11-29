package turbine.xodus.fixtures

import jetbrains.exodus.ArrayByteIterable
import jetbrains.exodus.ByteIterable
import jetbrains.exodus.bindings.IntegerBinding
import jetbrains.exodus.bindings.StringBinding
import jetbrains.exodus.env.Environment
import jetbrains.exodus.env.EnvironmentConfig
import jetbrains.exodus.env.EnvironmentImpl
import jetbrains.exodus.env.Environments
import jetbrains.exodus.env.StoreConfig
import jetbrains.exodus.log.BufferedDataWriter
import jetbrains.exodus.log.LogUtil
import jetbrains.exodus.log.StartupMetadata
import java.io.File
import java.nio.ByteBuffer
import java.nio.file.Files

/** Base config for generated fixtures: GC off so the output is deterministic. */
fun fixtureConfig(): EnvironmentConfig = EnvironmentConfig().setGcEnabled(false)

private fun withEnv(dir: File, cfg: EnvironmentConfig = fixtureConfig(), body: (Environment) -> Unit) {
    val env = Environments.newInstance(dir, cfg)
    try {
        body(env)
    } finally {
        env.close()
    }
}

private fun intKey(i: Int): ByteIterable = IntegerBinding.intToEntry(i)
private fun strVal(s: String): ByteIterable = StringBinding.stringToEntry(s)

/** Fills one store with `count` int keys and string values in a single transaction. */
private fun fillStore(env: Environment, name: String, config: StoreConfig, count: Int) {
    env.executeInTransaction { txn ->
        val store = env.openStore(name, config, txn)
        for (i in 0 until count) store.put(txn, intKey(i), strVal("value-$i"))
    }
}

/** Deterministic pseudo-random bytes (no java.util.Random version drift). */
private fun bytes(len: Int, seed: Int): ByteArray {
    var x = seed.toLong() * 6364136223846793005L + 1442695040888963407L
    return ByteArray(len) {
        x = x * 6364136223846793005L + 1442695040888963407L
        (x ushr 56).toByte()
    }
}

/** Patricia store with shared prefixes, a 40-children node and a 256-children node. */
private fun fillPatricia(env: Environment) {
    env.executeInTransaction { txn ->
        val store = env.openStore("patricia", StoreConfig.WITHOUT_DUPLICATES_WITH_PREFIXING, txn)
        for (w in listOf("drone", "drones", "dronebay", "dr", "mission", "missions", "m", "")) {
            store.put(txn, strVal(w), strVal("v:$w"))
        }
        for (b in 0 until 40) store.put(txn, ArrayByteIterable(byteArrayOf(0x41, b.toByte(), 1)), intKey(b))
        for (b in 0 until 256) store.put(txn, ArrayByteIterable(byteArrayOf(0x42, b.toByte())), intKey(b))
    }
}

/**
 * Environment scenarios (spec §8). Every scenario writes into an empty
 * directory; most are small enough to be committed as fixtures.
 */
val ENV_SCENARIOS: Map<String, (File) -> Unit> = linkedMapOf(
    "empty" to { dir -> withEnv(dir) {} },

    "btree-1" to { dir -> withEnv(dir) { fillStore(it, "btree", StoreConfig.WITHOUT_DUPLICATES, 1) } },
    "btree-127" to { dir -> withEnv(dir) { fillStore(it, "btree", StoreConfig.WITHOUT_DUPLICATES, 127) } },
    "btree-128" to { dir -> withEnv(dir) { fillStore(it, "btree", StoreConfig.WITHOUT_DUPLICATES, 128) } },
    "btree-129" to { dir -> withEnv(dir) { fillStore(it, "btree", StoreConfig.WITHOUT_DUPLICATES, 129) } },
    "btree-10000" to { dir -> withEnv(dir) { fillStore(it, "btree", StoreConfig.WITHOUT_DUPLICATES, 10_000) } },

    "btree-dups" to { dir ->
        withEnv(dir) { env ->
            env.executeInTransaction { txn ->
                val store = env.openStore("dups", StoreConfig.WITH_DUPLICATES, txn)
                // key k has dupCounts[k] values: covers single value, 2, 8 (one page), 9 and 1000.
                val dupCounts = intArrayOf(1, 2, 8, 9, 1000)
                for ((k, n) in dupCounts.withIndex()) {
                    for (v in 0 until n) store.put(txn, intKey(k), intKey(v))
                }
            }
        }
    },

    "patricia" to { dir -> withEnv(dir) { fillPatricia(it) } },
    // Same content with v2 children (sparse <= 32, bitset 33..255, complete 256).
    "patricia-v2" to { dir -> withEnv(dir, fixtureConfig().setUseVersion1Format(false)) { fillPatricia(it) } },

    // A v2 *sparse* node is only written when it saves bytes: child addresses
    // must be wide (log > 16 MiB) while their differences are small. Write
    // ~18 MiB of garbage, let Java's GC delete the old files, then add a node
    // with 6 children in one commit. The remaining files stay small.
    "patricia-sparse" to { dir ->
        val cfg = EnvironmentConfig()
            .setUseVersion1Format(false)
            .setLogFileSize(1024)
            .setGcEnabled(true)
            .setGcStartIn(0)
            .setGcFileMinAge(1)
            .setGcFilesDeletionDelay(0)
            .setGcMinUtilization(90)
        withEnv(dir, cfg) { env ->
            for (t in 0 until 190) {
                env.executeInTransaction { txn ->
                    env.openStore("filler", StoreConfig.WITHOUT_DUPLICATES, txn)
                        .put(txn, intKey(0), ArrayByteIterable(bytes(100_000, t)))
                }
            }
            val deadline = System.currentTimeMillis() + 120_000
            while (LogUtil.listFiles(dir).size > 4 && System.currentTimeMillis() < deadline) {
                env.gc()
                Thread.sleep(200)
            }
            check(LogUtil.listFiles(dir).size <= 4) { "GC did not delete old files" }
            env.executeInTransaction { txn ->
                val store = env.openStore("patricia", StoreConfig.WITHOUT_DUPLICATES_WITH_PREFIXING, txn)
                for (b in 0 until 6) store.put(txn, ArrayByteIterable(byteArrayOf(0x43, (b * 7).toByte(), 9)), intKey(b))
            }
        }
    },

    "patricia-dups" to { dir ->
        withEnv(dir) { env ->
            env.executeInTransaction { txn ->
                val store = env.openStore("pdups", StoreConfig.WITH_DUPLICATES_WITH_PREFIXING, txn)
                for (k in 0 until 20) for (v in 0 until k % 5 + 1) {
                    store.put(txn, strVal("key-$k"), ArrayByteIterable(byteArrayOf(0, 1, v.toByte(), 2)))
                }
            }
        }
    },

    "big-records" to { dir ->
        withEnv(dir) { env ->
            env.executeInTransaction { txn ->
                val store = env.openStore("big", StoreConfig.WITHOUT_DUPLICATES, txn)
                for ((i, len) in listOf(70_000, 200_000, 65_536 - 8, 3).withIndex()) {
                    store.put(txn, intKey(i), ArrayByteIterable(bytes(len, i)))
                }
            }
        }
    },

    "multi-file" to { dir ->
        // 128 KiB files: records must never cross a file boundary.
        withEnv(dir, fixtureConfig().setLogFileSize(128)) { env ->
            for (t in 0 until 40) {
                env.executeInTransaction { txn ->
                    val store = env.openStore("multi", StoreConfig.WITHOUT_DUPLICATES, txn)
                    for (i in 0 until 50) {
                        store.put(txn, intKey(t * 50 + i), ArrayByteIterable(bytes(300 + i, t * 50 + i)))
                    }
                }
            }
        }
    },

    "crash" to { dir ->
        // Five durable commits, then the process dies without closing the
        // environment: the last page is only partially written and ends with
        // hash-code loggables (type 0x7F).
        val env = Environments.newInstance(dir, fixtureConfig().setLogDurableWrite(true))
        for (t in 0 until 5) fillStore(env, "crash", StoreConfig.WITHOUT_DUPLICATES, 10 * (t + 1))
        System.out.flush()
        Runtime.getRuntime().halt(0)
    },
)

fun genEnv(dir: String, scenario: String) {
    val gen = ENV_SCENARIOS[scenario] ?: fail("unknown scenario '$scenario'")
    val target = File(dir)
    if (target.exists()) target.deleteRecursively()
    target.mkdirs()
    gen(target)
    println("generated '$scenario' in ${target.absolutePath}")
}

/**
 * Opening an environment rewrites `startup-metadata` even in read-only mode,
 * so every dump works on a throw-away copy and fixtures stay byte-exact.
 */
fun <T> onCopy(dir: File, body: (File) -> T): T {
    val tmp = Files.createTempDirectory("xodus-dump").toFile()
    try {
        dir.listFiles()!!.filter { it.isFile && it.name != "xd.lck" }.forEach { it.copyTo(File(tmp, it.name)) }
        return body(tmp)
    } finally {
        tmp.deleteRecursively()
    }
}

/**
 * Log dump: files, startup metadata (read without opening the environment)
 * and every loggable in address order. Runs of null loggables are collapsed.
 *
 * ```
 * file <name> <address> <length>
 * meta <file> version=<v> env=<e> root=<r> page=<p> filesize=<s> closed=<0|1>
 * high <highReadAddress>
 * rec <address> <type> <structureId> <dataLength> <end> <xxh64(seed 0) of data, hex>
 * null <address> <count> <end>
 * ```
 */
fun dumpLog(dir: File): String {
    val sb = StringBuilder()
    for (f in LogUtil.listFiles(dir).sortedBy { it.name }) {
        sb.append("file ${f.name} ${LogUtil.getAddress(f.name)} ${f.length()}\n")
    }
    for (name in listOf(StartupMetadata.ZERO_FILE_NAME, StartupMetadata.FIRST_FILE_NAME)) {
        val f = File(dir, name)
        if (!f.exists()) continue
        val content = ByteBuffer.wrap(f.readBytes())
        val version = StartupMetadata.getFileVersion(content)
        if (version < 0) {
            sb.append("meta $name invalid\n")
            continue
        }
        val m = StartupMetadata.deserialize(content, version, false)
        sb.append(
            "meta $name version=$version env=${m.environmentFormatVersion} root=${m.rootAddress} " +
                "page=${m.pageSize} filesize=${m.fileLengthBoundary} closed=${if (m.isCorrectlyClosed) 1 else 0}\n"
        )
    }
    onCopy(dir) { copy ->
        val env = Environments.newInstance(copy, fixtureConfig().setEnvIsReadonly(true)) as EnvironmentImpl
        try {
            val log = env.log
            val high = log.highReadAddress
            sb.append("high $high\n")
            val start = log.allFileAddresses.minOrNull() ?: 0L
            val it = log.getLoggableIterator(start)
            var nullStart = -1L
            var nullCount = 0
            var nullEnd = 0L
            fun flushNulls() {
                if (nullCount > 0) sb.append("null $nullStart $nullCount $nullEnd\n")
                nullCount = 0
            }
            while (it.hasNext()) {
                val l = it.next() ?: break
                if (l.type.toInt() == 0) {
                    if (nullCount == 0) nullStart = l.address
                    nullCount++
                    nullEnd = l.end()
                    continue
                }
                flushNulls()
                val data = l.data
                val bytes = data.bytesUnsafe
                val hash = BufferedDataWriter.xxHash.hash(bytes, 0, data.length, 0L)
                sb.append("rec ${l.address} ${l.type} ${l.structureId} ${l.dataLength} ${l.end()} ${"%016x".format(hash)}\n")
            }
            flushNulls()
        } finally {
            env.close()
        }
    }
    return sb.toString()
}

/** Writes the store "java" (key "written-by" -> "java") into [dir] in place. */
fun appendFromJava(dir: File) {
    withEnv(dir) { env ->
        env.executeInTransaction { txn ->
            val store = env.openStore("java", StoreConfig.WITHOUT_DUPLICATES_WITH_PREFIXING, txn)
            store.put(txn, strVal("written-by"), strVal("java"))
            for (i in 0 until 100) store.put(txn, intKey(i), strVal("java-$i"))
        }
    }
    println("appended")
}

/** Opens [dir] and keeps the lock until the process is killed. */
fun lockHold(dir: File) {
    Environments.newInstance(dir, fixtureConfig())
    println("locked")
    System.out.flush()
    while (true) Thread.sleep(1000)
}

/** Exit code 0 and "opened" if the environment could be opened, 3 and "locked" if not. */
fun tryOpen(dir: File) {
    try {
        Environments.newInstance(dir, fixtureConfig()).close()
        println("opened")
    } catch (e: jetbrains.exodus.ExodusException) {
        if (e.message?.contains("lock") == true) {
            println("locked")
            System.out.flush()
            kotlin.system.exitProcess(3)
        }
        throw e
    }
}

/**
 * Opens a copy with Java's default configuration (GC enabled), so Java loads
 * the utilization profile: an inconsistent profile makes Java log
 * "Queueing ComputeUtilizationFromScratchJob". Returns the dump.
 */
fun verifyWithGc(dir: File): String {
    // One open only: a second open would see the profile Java itself saved at close.
    return dumpEnvWith(dir, EnvironmentConfig().setGcStartIn(60_000))
}
