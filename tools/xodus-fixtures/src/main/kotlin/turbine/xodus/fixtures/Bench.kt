package turbine.xodus.fixtures

import jetbrains.exodus.entitystore.EntityId
import jetbrains.exodus.entitystore.PersistentEntityStoreConfig
import jetbrains.exodus.entitystore.PersistentEntityStoreImpl
import java.io.ByteArrayInputStream
import java.io.File
import java.nio.file.Files

/*
 * The workloads of `crates/turbine/benches/entitystore.rs` on Java Xodus (docs/entitystore/BENCH.md).
 * GC and the entity iterable cache are off, like on the Rust side. Each workload runs a few
 * warm-up rounds (JIT), then the median of the measured rounds is printed.
 */

private const val ENTITIES = 100_000
private const val BATCH = 10_000
private const val BLOB = 1 shl 20

private fun benchConfig() = PersistentEntityStoreConfig().setCachingDisabled(true)

private fun insert(dir: File): PersistentEntityStoreImpl {
    val store = openEntityStore(dir, config = benchConfig())
    for (b in 0 until ENTITIES / BATCH) {
        store.executeInTransaction { tx ->
            for (i in b * BATCH until (b + 1) * BATCH) {
                val e = tx.newEntity("Item")
                e.setProperty("name", "item-$i")
                e.setProperty("seq", i % 1000)
                e.setProperty("value", (i.toLong() * 7919 % 100_000) / 100.0)
                e.setProperty("ts", 1_760_000_000_000L + i)
                e.setProperty("group", i % 7)
            }
        }
    }
    return store
}

private fun median(warmup: Int, rounds: Int, body: () -> Unit): Double {
    repeat(warmup) { body() }
    val times = (0 until rounds).map {
        val t0 = System.nanoTime()
        body()
        (System.nanoTime() - t0) / 1e6
    }.sorted()
    return times[times.size / 2]
}

private fun tmpDir(): File = Files.createTempDirectory("xodus-bench").toFile()

fun bench(): String {
    val sb = StringBuilder()
    fun report(name: String, ms: Double) {
        sb.append("%-45s %12.3f ms\n".format(name, ms))
        System.err.println("%-45s %12.3f ms".format(name, ms))
    }

    report("insert 100k entities x 5 properties", median(2, 10) {
        val dir = tmpDir()
        insert(dir).close()
        dir.deleteRecursively()
    })

    val dir = tmpDir()
    val store = insert(dir)
    try {
        var owner: EntityId? = null
        store.executeInTransaction { tx ->
            val e = tx.newEntity("Plan")
            e.setBlob("data", ByteArrayInputStream(ByteArray(BLOB) { (it % 251).toByte() }))
            owner = e.id
        }
        report("find by index x 1000 (100 hits each)", median(20, 50) {
            store.executeInReadonlyTransaction { tx ->
                var n = 0L
                for (k in 0 until 1000) for (id in tx.find("Item", "seq", k)) n++
                check(n == ENTITIES.toLong())
            }
        })
        // Java counts an equality result without iterating it (cursor dup count).
        report("  same, size() only", median(20, 50) {
            store.executeInReadonlyTransaction { tx ->
                var n = 0L
                for (k in 0 until 1000) n += tx.find("Item", "seq", k).size()
                check(n == ENTITIES.toLong())
            }
        })
        report("find_range + sort x 100 (1000 hits each)", median(3, 10) {
            store.executeInReadonlyTransaction { tx ->
                var n = 0
                for (q in 0 until 100) {
                    val lo = q * 10.0
                    val it = tx.sort("Item", "seq", tx.find("Item", "value", lo, lo + 10.0), true)
                    for (id in it) n++
                }
                check(n > 0)
            }
        })
        report("read 1 MiB blob", median(2000, 5000) {
            store.executeInReadonlyTransaction { tx ->
                val bytes = tx.getEntity(owner!!).getBlob("data")!!.use { it.readBytes() }
                check(bytes.size == BLOB)
            }
        })
    } finally {
        store.close()
        dir.deleteRecursively()
    }
    return sb.toString()
}
