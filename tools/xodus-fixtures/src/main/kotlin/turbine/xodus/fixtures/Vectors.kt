package turbine.xodus.fixtures

import jetbrains.exodus.ByteIterable
import jetbrains.exodus.bindings.BooleanBinding
import jetbrains.exodus.bindings.ByteBinding
import jetbrains.exodus.bindings.CompressedUnsignedLongArrayByteIterable
import jetbrains.exodus.bindings.DoubleBinding
import jetbrains.exodus.bindings.FloatBinding
import jetbrains.exodus.bindings.IntegerBinding
import jetbrains.exodus.bindings.LongBinding
import jetbrains.exodus.bindings.ShortBinding
import jetbrains.exodus.bindings.SignedDoubleBinding
import jetbrains.exodus.bindings.SignedFloatBinding
import jetbrains.exodus.bindings.StringBinding
import jetbrains.exodus.log.CompressedUnsignedLongByteIterable
import jetbrains.exodus.util.LightOutputStream
import java.io.File

/**
 * Encoding test vectors produced by the real Xodus classes (milestone M1).
 *
 * Output: `{"xodus_version": "...", "vectors": [{"enc": ..., "input": ..., "hex": ...}]}`.
 * `input` is a JSON string for every encoding: decimal for integers,
 * `0x`-prefixed raw IEEE bits for floats (so NaN payloads and -0.0 survive),
 * comma-separated decimals for `long_array`, the literal text for `string`
 * (JSON `null` for the Java null string). `hex` is JSON `null` when Xodus
 * rejects the input (throws), e.g. zigzag-encoded values that overflow.
 */
fun genVectors(out: File) {
    val v = mutableListOf<Triple<String, String?, ByteIterable?>>()

    val longs = boundaryLongs()
    for (l in longs.filter { it >= 0 }) {
        v += Triple("varint", l.toString(), CompressedUnsignedLongByteIterable.getIterable(l))
        v += Triple("long_compressed", l.toString(), LongBinding.longToCompressedEntry(l))
    }
    for (l in longs) {
        v += Triple("long_compressed_signed", l.toString(), orError { LongBinding.signedLongToCompressedEntry(l) })
        v += Triple("long", l.toString(), LongBinding.longToEntry(l))
    }
    val ints = longs.filter { it in Int.MIN_VALUE..Int.MAX_VALUE }.map { it.toInt() }
    for (i in ints.filter { it >= 0 }) {
        v += Triple("int_compressed", i.toString(), IntegerBinding.intToCompressedEntry(i))
    }
    for (i in ints) {
        v += Triple("int_compressed_signed", i.toString(), orError { IntegerBinding.signedIntToCompressedEntry(i) })
        v += Triple("int", i.toString(), IntegerBinding.intToEntry(i))
    }
    for (s in ints.filter { it in Short.MIN_VALUE..Short.MAX_VALUE }) {
        v += Triple("short", s.toString(), ShortBinding.shortToEntry(s.toShort()))
    }
    for (b in ints.filter { it in Byte.MIN_VALUE..Byte.MAX_VALUE }) {
        v += Triple("byte", b.toString(), ByteBinding.byteToEntry(b.toByte()))
    }
    for (b in listOf(false, true)) {
        v += Triple("bool", b.toString(), BooleanBinding.booleanToEntry(b))
    }

    for (d in boundaryDoubles()) {
        val bits = "0x%016x".format(java.lang.Double.doubleToRawLongBits(d))
        v += Triple("double_signed", bits, SignedDoubleBinding.doubleToEntry(d))
        if (d >= 0 || d.isNaN()) {
            v += Triple("double_unsigned", bits, DoubleBinding.doubleToEntry(d))
        }
    }
    for (f in boundaryFloats()) {
        val bits = "0x%08x".format(java.lang.Float.floatToRawIntBits(f))
        v += Triple("float_signed", bits, SignedFloatBinding.floatToEntry(f))
        if (f >= 0 || f.isNaN()) {
            v += Triple("float_unsigned", bits, FloatBinding.floatToEntry(f))
        }
    }

    for (s in boundaryStrings()) {
        // null goes through LightOutputStream like StringBinding does internally.
        val entry = if (s == null) {
            LightOutputStream().also { it.writeString(null) }.asArrayByteIterable()
        } else {
            StringBinding.stringToEntry(s)
        }
        v += Triple("string", s, entry)
    }

    for (arr in boundaryArrays()) {
        v += Triple(
            "long_array", arr.joinToString(","),
            CompressedUnsignedLongArrayByteIterable.getIterable(arr)
        )
    }

    val sb = StringBuilder()
    sb.append("{\n  \"xodus_version\": \"").append(xodusVersion()).append("\",\n  \"vectors\": [\n")
    v.forEachIndexed { idx, (enc, input, bytes) ->
        sb.append("    {\"enc\": \"").append(enc).append("\", \"input\": ")
            .append(if (input == null) "null" else jsonString(input))
            .append(", \"hex\": ").append(if (bytes == null) "null" else "\"" + hexOf(bytes) + "\"").append("}")
            .append(if (idx == v.size - 1) "\n" else ",\n")
    }
    sb.append("  ]\n}\n")
    out.parentFile?.mkdirs()
    out.writeText(sb.toString())
    println("wrote ${v.size} vectors to ${out.absolutePath}")
}

/** `null` when Xodus throws `IllegalArgumentException` for the input. */
private fun orError(f: () -> ByteIterable): ByteIterable? =
    try { f() } catch (_: IllegalArgumentException) { null }

private fun boundaryLongs(): List<Long> {
    val s = sortedSetOf<Long>()
    // Spec §4.1 boundary values plus every byte/nibble/7-bit boundary.
    s += listOf(0L, 1L, 15L, 16L, 31L, 32L, 127L, 128L, 255L, 256L, 4095L, 4096L, 8191L, 8192L, 16383L, 16384L)
    for (bits in listOf(12, 13, 14, 20, 21, 24, 28, 29, 31, 32, 35, 36, 40, 42, 44, 48, 49, 52, 56, 60, 62, 63)) {
        val p = 1L shl bits
        s += p - 1; s += p; if (bits < 63) s += p + 1
    }
    s += Long.MAX_VALUE
    s += Int.MAX_VALUE.toLong(); s += Int.MAX_VALUE.toLong() + 1
    val neg = s.filter { it > 0 }.map { -it }
    s += neg
    s += Long.MIN_VALUE; s += Int.MIN_VALUE.toLong(); s += Short.MIN_VALUE.toLong(); s += Byte.MIN_VALUE.toLong()
    s += Short.MAX_VALUE.toLong(); s += Byte.MAX_VALUE.toLong()
    return s.toList()
}

private fun boundaryDoubles(): List<Double> = listOf(
    0.0, -0.0, 1.0, -1.0, 0.5, -0.5, 52.23, 21.01, 87.5, -87.5, 1e-300, -1e-300,
    java.lang.Double.MIN_VALUE, -java.lang.Double.MIN_VALUE, java.lang.Double.MIN_NORMAL,
    Double.MAX_VALUE, -Double.MAX_VALUE, Double.POSITIVE_INFINITY, Double.NEGATIVE_INFINITY,
    Double.NaN,
    // Non-canonical NaN payloads: Java's doubleToLongBits canonicalizes them.
    java.lang.Double.longBitsToDouble(0x7ff0000000000001L),
    java.lang.Double.longBitsToDouble(-0x0000000000000001L), // 0xffffffffffffffff
)

private fun boundaryFloats(): List<Float> = listOf(
    0.0f, -0.0f, 1.0f, -1.0f, 0.5f, -0.5f, 52.23f, 87.5f, -87.5f,
    java.lang.Float.MIN_VALUE, -java.lang.Float.MIN_VALUE, java.lang.Float.MIN_NORMAL,
    Float.MAX_VALUE, -Float.MAX_VALUE, Float.POSITIVE_INFINITY, Float.NEGATIVE_INFINITY,
    Float.NaN,
    java.lang.Float.intBitsToFloat(0x7f800001),
    java.lang.Float.intBitsToFloat(-1),
)

private fun boundaryStrings(): List<String?> = listOf(
    null, "", "a", "hawk-1", "HAWK-1", "Patrol north field",
    "\u0000", "a\u0000b", "\u007f", "\u0080", "߿", "ࠀ", "￿", "퟿", "",
    "zażółć gęślą jaźń", "ßİ",
    "🚁",                  // helicopter emoji (outside the BMP)
    "drone 🛸 ok 😀",
    "𐀀", "􏿿",  // U+10000, U+10FFFF
)

private fun boundaryArrays(): List<LongArray> = listOf(
    longArrayOf(),
    longArrayOf(0),
    longArrayOf(1, 2, 3),
    longArrayOf(255),
    longArrayOf(256),
    longArrayOf(0, 65535),
    longArrayOf(65536, 1),
    longArrayOf(0x800000, 0x1000000, 7),
    longArrayOf(Long.MAX_VALUE, 0),
    longArrayOf(0xffffffffL, 0x100000000L),
)

private fun xodusVersion(): String =
    LongBinding::class.java.`package`.implementationVersion ?: System.getProperty("xodus.version", "unknown")

private fun hexOf(b: ByteIterable): String {
    val bytes = b.bytesUnsafe
    val sb = StringBuilder(b.length * 2)
    for (i in 0 until b.length) sb.append("%02x".format(bytes[i]))
    return sb.toString()
}

/** JSON string literal; everything outside printable ASCII as `\uXXXX` UTF-16 units. */
private fun jsonString(s: String): String {
    val sb = StringBuilder("\"")
    for (c in s) {
        when {
            c == '"' -> sb.append("\\\"")
            c == '\\' -> sb.append("\\\\")
            c.code in 0x20..0x7e -> sb.append(c)
            else -> sb.append("\\u%04x".format(c.code))
        }
    }
    return sb.append('"').toString()
}
