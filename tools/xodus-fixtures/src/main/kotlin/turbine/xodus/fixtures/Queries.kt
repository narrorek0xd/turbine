package turbine.xodus.fixtures

import jetbrains.exodus.bindings.ComparableSet
import jetbrains.exodus.entitystore.Entity
import jetbrains.exodus.entitystore.EntityIterable
import jetbrains.exodus.entitystore.PersistentEntityId
import jetbrains.exodus.entitystore.PersistentEntityStoreConfig
import jetbrains.exodus.entitystore.PersistentEntityStoreImpl
import jetbrains.exodus.entitystore.StoreTransaction
import java.io.ByteArrayInputStream
import java.io.File

/** Deterministic generator shared with the Rust replay (64-bit LCG, high bits). */
class Lcg(private var x: Long) {
    fun next(n: Int): Int {
        x = x * 6364136223846793005L + 1442695040888963407L
        return ((x ushr 33) % n).toInt()
    }
}

private val CALLSIGNS = listOf("HAWK", "Owl", "raven", "Kite", "hawk")
private val TAGS = listOf("Alpha", "beta", "GAMMA", "delta", "b")
private val NAMES = listOf("Patrol north", "patrol NORTH", "Survey east", "survey", "Delivery 🚁", "Zażółć", "alpha", "Alpha")

/**
 * The `query` scenario (M8): data for the query set in `queries.txt`. The Rust test
 * `entitystore_compat_query::replay_query_scenario` replays exactly these steps; keep both in sync.
 */
fun genQuery(dir: File) {
    dir.deleteRecursively()
    val store = openEntityStore(dir)
    try {
        store.executeInTransaction { txn ->
            val r = Lcg(42)
            val drones = (0 until 25).map { i ->
                val d = txn.newEntity("Drone")
                d.setProperty("callsign", CALLSIGNS[r.next(5)] + "-" + i)
                if (i % 7 != 3) d.setProperty("battery_pct", (r.next(2001) - 500) / 10.0)
                if (i % 5 != 0) d.setProperty("model", r.next(4))
                if (r.next(2) == 0) d.setProperty("active", true)
                d.setProperty("serial", i * 1_000_003L - 5_000_000L)
                d.setProperty("weight", r.next(100) / 4.0f - 5.0f)
                val tags = (0 until r.next(4)).map { TAGS[r.next(5)] }
                if (tags.isNotEmpty()) d.setProperty("tags", ComparableSet(tags))
                if (i % 4 == 0) d.setBlob("log", ByteArrayInputStream(blobBytes(50 + i, i)))
                if (i % 9 == 0) d.setBlob("dump", ByteArrayInputStream(blobBytes(12_000, i)))
                d
            }
            val missions = (0 until 40).map { j ->
                val m = txn.newEntity("Mission")
                m.setProperty("name", NAMES[r.next(8)] + " " + (j % 6))
                if (j % 8 != 7) m.setProperty("priority", r.next(6))
                m.setProperty("created_at", 1_760_000_000_000L + r.next(100_000) * 1000L)
                val ratio = when {
                    j % 10 == 0 -> -0.0
                    j % 10 == 1 -> 0.0
                    j == 7 -> Double.NaN
                    j == 13 -> Double.POSITIVE_INFINITY
                    j == 17 -> Double.NEGATIVE_INFINITY
                    else -> (r.next(200) - 100) / 8.0
                }
                m.setProperty("ratio", ratio)
                m.setProperty("level", (r.next(256) - 128).toByte())
                m.setProperty("code", (r.next(65536) - 32768).toShort())
                val slots = (0 until r.next(4)).map { r.next(20) - 10 }
                if (slots.isNotEmpty()) m.setProperty("slots", ComparableSet(slots))
                repeat(r.next(4)) { m.addLink("assigned", drones[r.next(25)]) }
                if (j % 3 == 0) m.setLink("leader", drones[r.next(25)])
                m
            }
            for (k in 0 until 120) {
                val wp = txn.newEntity("Waypoint")
                wp.setProperty("seq", k % 10)
                wp.setProperty("lat", 52.0 + r.next(1000) / 1000.0)
                wp.setProperty("label", "WP-$k")
                val owner = missions[k / 3]
                owner.addLink("waypoints", wp)
                wp.setLink("mission", owner)
            }
        }
        store.executeInTransaction { txn ->
            for (l in listOf(3L, 17L)) byLocalId(txn, "Drone", l).delete()
            for (l in listOf(5L, 22L)) byLocalId(txn, "Mission", l).delete()
            for (l in 10L..14L) byLocalId(txn, "Waypoint", l).delete()
            byLocalId(txn, "Drone", 0).setProperty("battery_pct", 100.0)
            byLocalId(txn, "Mission", 1).deleteProperty("priority")
            byLocalId(txn, "Waypoint", 20).setProperty("seq", 99)
            val d = txn.newEntity("Drone")
            d.setProperty("callsign", "NEW-25")
            d.setProperty("battery_pct", 55.5)
        }
    } finally {
        store.close()
    }
}

// --- the query language of queries.txt --------------------------------------

private sealed interface Expr
private data class Atom(val text: String) : Expr
private data class Str(val text: String) : Expr
private data class ListExpr(val items: List<Expr>) : Expr

private fun parse(src: String): Expr {
    var pos = 0
    fun skipWs() {
        while (pos < src.length && src[pos].isWhitespace()) pos++
    }

    fun expr(): Expr {
        skipWs()
        when (src[pos]) {
            '(' -> {
                pos++
                val items = ArrayList<Expr>()
                while (true) {
                    skipWs()
                    if (src[pos] == ')') {
                        pos++
                        return ListExpr(items)
                    }
                    items.add(expr())
                }
            }
            '"' -> {
                pos++
                val sb = StringBuilder()
                while (src[pos] != '"') {
                    if (src[pos] == '\\') {
                        when (src[pos + 1]) {
                            'u' -> {
                                sb.append(src.substring(pos + 2, pos + 6).toInt(16).toChar())
                                pos += 6
                            }
                            else -> {
                                sb.append(src[pos + 1])
                                pos += 2
                            }
                        }
                    } else {
                        sb.append(src[pos++])
                    }
                }
                pos++
                return Str(sb.toString())
            }
            else -> {
                val start = pos
                while (pos < src.length && !src[pos].isWhitespace() && src[pos] != '(' && src[pos] != ')' && src[pos] != '"') pos++
                val text = src.substring(start, pos)
                // `type:"string"`: a typed string literal.
                if (text.endsWith(":") && pos < src.length && src[pos] == '"') {
                    return Atom(text + (expr() as Str).text)
                }
                return Atom(text)
            }
        }
    }
    return expr()
}

private fun value(text: String): Comparable<*> {
    val (type, v) = text.split(":", limit = 2)
    return when (type) {
        "int" -> v.toInt()
        "long" -> v.toLong()
        "short" -> v.toShort()
        "byte" -> v.toByte()
        "bool" -> v.toBoolean()
        "string" -> v
        "double" -> when (v) {
            "nan" -> Double.NaN
            "inf" -> Double.POSITIVE_INFINITY
            "-inf" -> Double.NEGATIVE_INFINITY
            else -> v.toDouble()
        }
        "float" -> when (v) {
            "inf" -> Float.POSITIVE_INFINITY
            "-inf" -> Float.NEGATIVE_INFINITY
            else -> v.toFloat()
        }
        else -> error("bad value $text")
    }
}

private fun text(e: Expr): String = when (e) {
    is Atom -> e.text
    is Str -> e.text
    else -> error("expected an atom")
}

private fun entity(store: PersistentEntityStoreImpl, txn: StoreTransaction, ref: String): Entity {
    val (type, local) = ref.split(":")
    return txn.getEntity(PersistentEntityId(store.getEntityTypeId(type), local.toLong()))
}

private fun eval(store: PersistentEntityStoreImpl, txn: StoreTransaction, e: Expr): EntityIterable {
    val l = (e as ListExpr).items
    val op = text(l[0])
    fun a(i: Int) = text(l[i])
    fun sub(i: Int) = eval(store, txn, l[i])
    return when (op) {
        "all" -> txn.getAll(a(1))
        "find" -> txn.find(a(1), a(2), value(a(3)))
        "range" -> txn.find(a(1), a(2), value(a(3)), value(a(4)))
        "starts" -> txn.findStartingWith(a(1), a(2), a(3))
        "with-prop" -> txn.findWithProp(a(1), a(2))
        "with-blob" -> txn.findWithBlob(a(1), a(2))
        "with-links" -> txn.findWithLinks(a(1), a(2))
        "links" -> entity(store, txn, a(1)).getLinks(a(2))
        "find-links" -> txn.findLinks(a(1), sub(3), a(2))
        "find-links-to" -> txn.findLinks(a(1), entity(store, txn, a(3)), a(2))
        "sort" -> txn.sort(a(1), a(2), sub(4), a(3) == "asc")
        "union" -> sub(1).union(sub(2))
        "intersect" -> sub(1).intersect(sub(2))
        "minus" -> sub(1).minus(sub(2))
        "concat" -> sub(1).concat(sub(2))
        "skip" -> sub(2).skip(a(1).toInt())
        "take" -> sub(2).take(a(1).toInt())
        "reverse" -> sub(1).reverse()
        "distinct" -> sub(1).distinct()
        else -> error("unknown operator $op")
    }
}

/**
 * Runs every query of [queries] (lines `<id> <expression>`, `#` comments) on the store in
 * [dir] and prints `<id> <count> <ids in iteration order>`. The query cache is disabled:
 * Java's iteration order then comes from the non-cached iterators, which is what the Rust
 * engine reproduces (a cached range result may be reordered by id, see SPEC-ERRATA).
 */
fun runQueries(dir: File, queries: File): String {
    val sb = StringBuilder()
    val store = openEntityStore(dir, readOnly = true, config = PersistentEntityStoreConfig().setCachingDisabled(true))
    try {
        store.executeInReadonlyTransaction { txn ->
            for (line in queries.readLines()) {
                val t = line.trim()
                if (t.isEmpty() || t.startsWith("#")) continue
                val id = t.substringBefore(' ')
                val ids = eval(store, txn, parse(t.substringAfter(' '))).map { it.id.toString() }
                sb.append(id).append(' ').append(ids.size)
                for (x in ids) sb.append(' ').append(x)
                sb.append('\n')
            }
        }
    } finally {
        store.close()
    }
    return sb.toString()
}

/**
 * Opens the entity store in [dir] read-write with Java's default configuration and closes it;
 * fails if that changed any store. Java writes a settings entry for every refactoring it applies,
 * so an unchanged environment proves that none ran.
 */
fun verifyNoRefactoring(dir: File): String {
    val before = dumpEnv(dir)
    openEntityStore(dir).close()
    val after = dumpEnv(dir)
    if (before != after) {
        val b = before.lines().toSet()
        val a = after.lines().toSet()
        val changed = after.lines().filter { it !in b }.map { "+ $it" } + before.lines().filter { it !in a }.map { "- $it" }
        fail("opening the store in Java changed it:\n" + changed.take(40).joinToString("\n"))
    }
    return "unchanged\n"
}
