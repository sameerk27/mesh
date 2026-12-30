package org.mesh.android.core

import java.io.ByteArrayInputStream
import java.io.InputStream
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** What is sent of a GIF or a moving WebP (PROTOCOL.md §8.1). */
class MovingPictureTest {
    private fun file(name: String) = javaClass.classLoader!!.getResourceAsStream(name)!!.use { it.readBytes() }

    /** What goes out for the picture [b]. */
    private fun sent(b: ByteArray): ByteArray? = movingPicture(b)?.let { p -> p.parts.map { b.copyOfRange(it.first, it.last + 1) }.fold(ByteArray(0), ByteArray::plus) }

    /** Both were written by the same program, three pictures each; one with a place and comments in it. */
    @Test
    fun aGifLosesItsNotesAndNothingElse() {
        val noted = file("noted.gif")
        assertTrue(String(noted, Charsets.ISO_8859_1).let { "GPSLatitude" in it && "Taken at home" in it })
        assertArrayEquals(file("clean.gif"), sent(noted))
        val p = movingPicture(noted)!!
        assertEquals("image/gif 12x8", "${p.mime} ${p.width}x${p.height}")
        assertArrayEquals("nothing to leave out", file("clean.gif"), sent(file("clean.gif")))
    }

    @Test
    fun nothingAfterTheEndOfAGifIsSent() {
        val clean = file("clean.gif")
        assertArrayEquals(clean, sent(clean + "written behind it".toByteArray()))
        // Many end without saying so.
        val open = clean.copyOf(clean.size - 1)
        assertArrayEquals(open, sent(open))
        assertArrayEquals("padding", open, sent(open + ByteArray(3)))
    }

    /** Then it goes as a photo, which is decoded and encoded anew. */
    @Test
    fun aGifThatStandsStillOrIsBrokenIsAPhoto() {
        val clean = file("clean.gif")
        /** Where each of its pictures ends. */
        val ends = movingPicture(clean)!!.parts.filter { clean[it.first] == 0x2C.toByte() }.map { it.last + 1 }
        assertEquals(3, ends.size)
        assertNull("one picture", movingPicture(clean.copyOf(ends[0])))
        assertNotNull("two", movingPicture(clean.copyOf(ends[1])))
        // Cut off anywhere else, or not a GIF at all: never a crash.
        for (n in 0 until clean.size) movingPicture(clean.copyOf(n))
        assertNull("in the middle of the last picture", movingPicture(clean.copyOf(ends[2] - 3)))
        assertNull("an unknown block", movingPicture(clean.copyOf(ends[1]) + byteArrayOf(0x55, 1, 2)))
        assertNull(movingPicture(ByteArray(0)))
        assertNull(movingPicture("not a picture at all".toByteArray()))
    }

    private fun le(n: Int, bytes: Int) = ByteArray(bytes) { (n shr (8 * it)).toByte() }
    private fun chunk(name: String, data: ByteArray) = name.toByteArray() + le(data.size, 4) + data + ByteArray(data.size and 1)
    private fun webp(flags: Int, vararg chunks: ByteArray): ByteArray {
        val all = chunks.fold(chunk("VP8X", byteArrayOf(flags.toByte(), 0, 0, 0) + le(511, 3) + le(255, 3)), ByteArray::plus)
        return "RIFF".toByteArray() + le(all.size + 4, 4) + "WEBP".toByteArray() + all
    }

    @Test
    fun aStickerLosesItsNotesToo() {
        val loop = chunk("ANIM", ByteArray(6))
        val frames = arrayOf(chunk("ANMF", ByteArray(21) { 1 }), chunk("ANMF", ByteArray(30) { 2 }))
        // Colour profile, transparency, EXIF, XMP, animation.
        val noted = webp(0x3E, chunk("ICCP", ByteArray(5) { 9 }), loop, *frames, chunk("EXIF", ByteArray(7) { 7 }), chunk("XMP ", ByteArray(4) { 8 }))
        assertTrue(mayMove(noted))
        assertArrayEquals(webp(0x12, loop, *frames), sent(noted))
        val p = movingPicture(webp(0x02, loop, *frames))!!
        assertEquals("image/webp 512x256", "${p.mime} ${p.width}x${p.height}")

        assertNull("one picture", movingPicture(webp(0x02, loop, frames[0])))
        assertFalse("says it stands still", mayMove(webp(0x10, frames[0])))
        assertNull(movingPicture(noted.copyOf(noted.size - 20)))
        for (n in noted.indices) movingPicture(noted.copyOf(n))
        // A length that reaches past the end, or wraps around.
        for (size in listOf(1_000, -9, -1, Int.MIN_VALUE)) {
            assertNull(movingPicture(webp(0x02, *frames) + "JUNK".toByteArray() + le(size, 4)))
        }
    }

    @Test
    fun onlyTheStartSaysWhetherItMayMove() {
        assertTrue(mayMove(file("clean.gif").copyOf(PICTURE_HEAD)))
        for (other in listOf("\u0089PNG\r\n", "RIFF1234WEBPVP8 ", "RIFF", "GIF", "")) assertFalse(other, mayMove(other.toByteArray(Charsets.ISO_8859_1)))
        // Streams hand over as little as they like.
        val slow = object : InputStream() {
            private val all = ByteArrayInputStream(ByteArray(40) { it.toByte() })
            override fun read() = all.read()
            override fun read(b: ByteArray, off: Int, len: Int) = all.read(b, off, minOf(len, 3))
        }
        assertArrayEquals(ByteArray(32) { it.toByte() }, slow.start(32))
        assertArrayEquals(ByteArray(8) { (32 + it).toByte() }, slow.start(32))
    }

    @Test
    fun kinds() {
        assertEquals(MediaKind.GIF, MediaPrep.kindOf("image/gif"))
        assertEquals(MediaKind.IMAGE, MediaPrep.kindOf("image/webp"))
        assertEquals(MediaKind.VIDEO, MediaPrep.kindOf("video/mp4"))
        assertEquals(MediaKind.FILE, MediaPrep.kindOf(""))
    }
}
