package org.mesh.android.core

import java.io.InputStream

/**
 * A GIF or a moving WebP (an animated sticker), as it is sent: decoded and
 * encoded anew like a photo, it would stand still. So it goes as it is, but
 * only the [parts] of the file that are needed to show it (PROTOCOL.md §8.1).
 */
internal class MovingPicture(val mime: String, val width: Int, val height: Int, val parts: List<IntRange>)

/** How much of a file [mayMove] wants to see. */
internal const val PICTURE_HEAD = 32

/** The first [n] bytes, or as many as there are. */
internal fun InputStream.start(n: Int): ByteArray {
    val b = ByteArray(n)
    var have = 0
    while (have < n) {
        val got = read(b, have, n - have)
        if (got < 0) break
        have += got
    }
    return b.copyOf(have)
}

/** Whether a picture that starts with [head] could move: any GIF, and a WebP that says so. */
internal fun mayMove(head: ByteArray): Boolean = head.has(0, "GIF8") || head.isMovingWebp()

/**
 * What to send of the picture [b], or null if it doesn't move, or isn't a
 * whole GIF or WebP: then it is a photo like any other. The header of a WebP
 * is changed in [b] to match what is left of it.
 */
internal fun movingPicture(b: ByteArray): MovingPicture? = try {
    when {
        b.has(0, "GIF87a") || b.has(0, "GIF89a") -> gif(b)
        b.isMovingWebp() -> webp(b)
        else -> null
    }
} catch (e: IndexOutOfBoundsException) {
    null // cut off
}

private fun ByteArray.has(at: Int, text: String) = size >= at + text.length && text.indices.all { this[at + it] == text[it].code.toByte() }
private fun ByteArray.u8(at: Int) = this[at].toInt() and 0xFF
private fun ByteArray.u16(at: Int) = u8(at) or (u8(at + 1) shl 8)
private fun ByteArray.u24(at: Int) = u16(at) or (u8(at + 2) shl 16)

// ───── GIF ─────

/** The only extensions that say how to play it. Others hold comments, XMP and whatever a program likes to note. */
private val GIF_LOOPS = listOf("NETSCAPE2.0", "ANIMEXTS1.0")

private fun gif(b: ByteArray): MovingPicture? {
    /** Where the blocks of data from [at] on end. */
    fun afterBlocks(at: Int): Int {
        var i = at
        while (b.u8(i) != 0) i += 1 + b.u8(i)
        return i + 1
    }
    /** How many bytes of colours follow, from the flags of a header. */
    fun colours(flags: Int) = if (flags and 0x80 != 0) 3 * (2 shl (flags and 7)) else 0

    val parts = mutableListOf<IntRange>()
    var frames = 0
    var at = 13 + colours(b.u8(10))
    parts += 0 until at
    // Many a GIF ends without saying so. That is fine after a whole block.
    while (at < b.size) {
        val from = at
        when (b.u8(at)) {
            0x2C -> { // a frame: its header, colours, and the size of its first codes
                at = afterBlocks(at + 10 + colours(b.u8(at + 9)) + 1)
                parts += from until at
                frames++
            }
            0x21 -> {
                val timing = b.u8(at + 1) == 0xF9
                val loops = b.u8(at + 1) == 0xFF && b.u8(at + 2) == 11 && GIF_LOOPS.any { b.has(from + 3, it) }
                at = afterBlocks(at + 2)
                if (timing || loops) parts += from until at
            }
            0x3B -> { // the end, whatever follows
                parts += from..from
                break
            }
            0 -> at++ // padding some programs leave
            else -> return null
        }
    }
    val (w, h) = b.u16(6) to b.u16(8)
    return if (frames < 2 || w == 0 || h == 0 || parts.last().last >= b.size) null else MovingPicture("image/gif", w, h, parts)
}

// ───── WebP ─────

private const val WEBP_MOVES = 0x02
private const val WEBP_ALPHA = 0x10

private fun ByteArray.isMovingWebp() =
    has(0, "RIFF") && has(8, "WEBP") && has(12, "VP8X") && size > 20 && u8(20) and WEBP_MOVES != 0

private fun webp(b: ByteArray): MovingPicture? {
    val parts = mutableListOf(0 until 12)
    var frames = 0
    var at = 12
    while (at + 8 <= b.size) {
        // Up to 4 GB by its header, which must not wrap around.
        val size = b.u24(at + 4).toLong() or (b.u8(at + 7).toLong() shl 24)
        val end = at + 8 + size + (size and 1)
        if (end > b.size) return null
        if (b.has(at, "ANMF")) frames++
        if (b.has(at, "VP8X") && size < 10) return null
        // Not EXIF, XMP or anything else. Nor a colour profile, which a photo loses too.
        if (b.has(at, "VP8X") || b.has(at, "ANIM") || b.has(at, "ANMF")) parts += at until end.toInt()
        at = end.toInt()
    }
    if (frames < 2) return null
    b[20] = (b.u8(20) and (WEBP_MOVES or WEBP_ALPHA)).toByte()
    val length = parts.sumOf { it.last - it.first + 1 } - 8
    for (i in 0..3) b[4 + i] = (length shr (8 * i)).toByte()
    return MovingPicture("image/webp", b.u24(24) + 1, b.u24(27) + 1, parts)
}
