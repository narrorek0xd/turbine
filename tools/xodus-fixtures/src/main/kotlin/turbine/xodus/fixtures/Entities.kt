package turbine.xodus.fixtures

import jetbrains.exodus.bindings.ComparableSet
import jetbrains.exodus.entitystore.Entity
import jetbrains.exodus.entitystore.PersistentEntityStoreConfig
import jetbrains.exodus.entitystore.PersistentEntityStoreImpl
import jetbrains.exodus.entitystore.PersistentEntityStores
import jetbrains.exodus.entitystore.StoreTransaction
import jetbrains.exodus.env.EnvironmentConfig
import jetbrains.exodus.env.Environments
import java.io.ByteArrayInputStream
import java.io.File
import java.security.MessageDigest

/** Name of the entity store used by every fixture (Java's default). */
const val ENTITY_STORE_NAME = "persistentEntityStore"

/** Deterministic blob content: byte i = (i * 31 + seed) mod 251. */
fun blobBytes(size: Int, seed: Int): ByteArray = ByteArray(size) { ((it * 31 + seed) % 251).toByte() }

fun openEntityStore(
    dir: File,
    readOnly: Boolean = false,
    config: PersistentEntityStoreConfig = PersistentEntityStoreConfig(),
): PersistentEntityStoreImpl {
    // GC off: the fixture stays small and its log deterministic.
    val env = Environments.newInstance(dir, EnvironmentConfig().setGcEnabled(false).setEnvIsReadonly(readOnly))
    return PersistentEntityStores.newInstance(config, env, ENTITY_STORE_NAME).also {
        it.setCloseEnvironment(true)
    }
}

/**
 * The `entity` scenario. The Rust test `entitystore_compat_entity::rust_replay_matches_java`
 * replays exactly these steps through the Rust API; keep both in sync.
 */
fun genEntity(dir: File) {
    dir.deleteRecursively()
    val store = openEntityStore(dir)
    try {
        // Transaction 1: every property type, links, blobs.
        store.executeInTransaction { txn ->
            val m0 = txn.newEntity("Mission")
            m0.setProperty("name", "Patrol north field")
            m0.setProperty("created_at", 1_760_000_000_000L)
            m0.setProperty("priority", 3)
            m0.setProperty("ratio", -2.5)
            m0.setProperty("zero", -0.0)
            m0.setProperty("nan", Double.NaN)
            m0.setProperty("inf", Double.NEGATIVE_INFINITY)
            m0.setProperty("level", 7.toByte())
            m0.setProperty("armed", true)
            m0.setProperty("code", (-12).toShort())
            m0.setProperty("weight", 1.25f)
            m0.setProperty("note", "Zażółć 🚁 a\u0000b MiXeD")
            m0.setProperty("tags", ComparableSet(listOf("b", "Alpha", "c", "beta")))
            m0.setProperty("slots", ComparableSet(listOf(5, -1, 3)))
            m0.setBlob("empty", ByteArrayInputStream(ByteArray(0)))
            m0.setBlob("small", ByteArrayInputStream(blobBytes(100, 1)))
            m0.setBlob("edge", ByteArrayInputStream(blobBytes(10_000, 2)))
            m0.setBlob("file", ByteArrayInputStream(blobBytes(10_001, 3)))
            m0.setBlobString("text", "Plan 🚁 ąę")

            val m1 = txn.newEntity("Mission")
            m1.setProperty("name", "Survey")
            m1.setProperty("priority", 1)
            val m2 = txn.newEntity("Mission")
            m2.setProperty("name", "patrol NORTH field")
            m2.setProperty("priority", 3)

            val d0 = txn.newEntity("Drone")
            d0.setProperty("callsign", "HAWK-1")
            d0.setProperty("battery_pct", 87.5)
            val d1 = txn.newEntity("Drone")
            d1.setProperty("callsign", "Owl-2")
            d1.setProperty("battery_pct", 42.0)
            d1.setBlob("log", ByteArrayInputStream(blobBytes(70_000, 4)))

            for (i in 0 until 5) {
                val wp = txn.newEntity("Waypoint")
                wp.setProperty("seq", i)
                wp.setProperty("lat", 52.23 + i / 100.0)
                wp.setProperty("lon", 21.01 + i / 100.0)
                (if (i < 3) m0 else m1).addLink("waypoints", wp)
            }
            m0.addLink("assigned", d0)
            m0.addLink("assigned", d1)
            m2.addLink("assigned", d0)
            d0.addLink("missions", m0)
            d0.addLink("missions", m2)
            d1.setLink("current", m0)
            d0.setLink("current", m2)
        }
        // Transaction 2: updates and deletions.
        store.executeInTransaction { txn ->
            val m0 = byLocalId(txn, "Mission", 0)
            val m1 = byLocalId(txn, "Mission", 1)
            val d0 = byLocalId(txn, "Drone", 0)
            val d1 = byLocalId(txn, "Drone", 1)
            m0.setProperty("priority", 5) // value index update
            m0.deleteProperty("ratio")
            m0.setProperty("armed", false) // false deletes the property
            m0.setProperty("tags", ComparableSet(listOf("b", "z")))
            m0.setBlob("file", ByteArrayInputStream(blobBytes(20_000, 5))) // replaces a file blob
            m0.deleteBlob("small")
            m1.setProperty("name", "Survey east")
            d1.setLink("current", m1) // moves a single link
            m0.deleteLink("assigned", d1)
            // Waypoint 4 (incoming link from m1 stays, as in Java) and drone 0 (outgoing links).
            byLocalId(txn, "Waypoint", 4).delete()
            d0.delete()
            val wp = txn.newEntity("Waypoint")
            wp.setProperty("seq", 9)
            m1.addLink("waypoints", wp)
        }
    } finally {
        store.close()
    }
}

fun byLocalId(txn: StoreTransaction, type: String, localId: Long): Entity =
    txn.getAll(type).first { it.id.localId == localId }

/**
 * Canonical entity dump: entity types sorted by name; entities by local id;
 * properties, links (then target id) and blobs sorted by name. Values carry
 * their type; strings are escaped per UTF-16 unit, floating point values are
 * written as raw bits. The Rust side produces the same text.
 */
fun dumpEntities(dir: File, readOnly: Boolean = true): String {
    val sb = StringBuilder()
    val store = openEntityStore(dir, readOnly)
    try {
        store.executeInReadonlyTransaction { txn ->
            for (type in txn.entityTypes.sorted()) {
                val all = txn.getAll(type).toList().sortedBy { it.id.localId }
                sb.append("type ").append(type).append(" id=").append(store.getEntityTypeId(type))
                    .append(" count=").append(all.size).append('\n')
                for (e in all) {
                    sb.append("entity ").append(e.id).append('\n')
                    for (name in e.propertyNames.sorted()) {
                        sb.append("  prop ").append(name).append(' ').append(valueRepr(e.getProperty(name)!!)).append('\n')
                    }
                    for (name in e.linkNames.sorted()) {
                        for (id in e.getLinks(name).map { it.id.toString() }.sorted()) {
                            sb.append("  link ").append(name).append(' ').append(id).append('\n')
                        }
                    }
                    for (name in e.blobNames.sorted()) {
                        val bytes = e.getBlob(name)!!.use { it.readBytes() }
                        sb.append("  blob ").append(name).append(" size=").append(e.getBlobSize(name))
                            .append(" sha256=").append(sha256(bytes)).append('\n')
                    }
                }
            }
        }
    } finally {
        store.close()
    }
    return sb.toString()
}

private fun sha256(b: ByteArray): String =
    MessageDigest.getInstance("SHA-256").digest(b).joinToString("") { "%02x".format(it) }

private fun valueRepr(v: Comparable<*>): String = when (v) {
    is Int -> "int:$v"
    is Long -> "long:$v"
    is String -> "string:" + escape(v)
    is Double -> "double:%016x".format(java.lang.Double.doubleToRawLongBits(v))
    is Float -> "float:%08x".format(java.lang.Float.floatToRawIntBits(v))
    is Byte -> "byte:$v"
    is Boolean -> "bool:$v"
    is Short -> "short:$v"
    is ComparableSet<*> -> {
        val items = ArrayList<String>()
        v.forEach { item, _ -> items.add(valueRepr(item)) }
        "set[" + items.joinToString(",") + "]"
    }
    else -> error("unexpected value $v")
}

/** Printable ASCII except `\` and `"` as is, everything else as `\uXXXX` per UTF-16 unit. */
private fun escape(s: String): String {
    val sb = StringBuilder("\"")
    for (c in s) {
        if (c.code in 0x20..0x7e && c != '\\' && c != '"') sb.append(c) else sb.append("\\u%04x".format(c.code))
    }
    return sb.append('"').toString()
}
