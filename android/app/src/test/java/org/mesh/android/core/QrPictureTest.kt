package org.mesh.android.core

import com.google.zxing.BarcodeFormat
import com.google.zxing.EncodeHintType
import com.google.zxing.RGBLuminanceSource
import com.google.zxing.qrcode.QRCodeWriter
import com.google.zxing.qrcode.decoder.ErrorCorrectionLevel
import kotlin.random.Random
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Test

/** Reading a contact's code from a picture saved on the phone. */
class QrPictureTest {
    /** As long as a real card's code (PROTOCOL.md §4.2: 400–600 bytes, in Base45). */
    private val code = "MESH1:" + Random(1).let { r ->
        String(CharArray(800) { "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ $%*+-./:".random(r) })
    }

    private val w = 1080
    private val h = 1600

    /** A screenshot with the code on a white card, drawn like the app's own QrCode. */
    private fun screenshot(text: String, background: Int = 0xFFF2F4F5.toInt()): IntArray {
        val m = QRCodeWriter().encode(
            text, BarcodeFormat.QR_CODE, 0, 0,
            mapOf(EncodeHintType.ERROR_CORRECTION to ErrorCorrectionLevel.M, EncodeHintType.MARGIN to 0),
        )
        val cell = 640 / m.width
        val left = (w - m.width * cell) / 2
        val top = 300
        val edge = 40
        val card = m.width * cell + edge
        val pixels = IntArray(w * h) { background }
        for (y in -edge until card) for (x in -edge until card) {
            val dark = x >= 0 && y >= 0 && x / cell < m.width && y / cell < m.width && m[x / cell, y / cell]
            pixels[(top + y) * w + left + x] = if (dark) 0xFF12201F.toInt() else 0xFFFFFFFF.toInt()
        }
        return pixels
    }

    @Test
    fun readsTheCodeInAScreenshot() {
        assertEquals(code, readQr(RGBLuminanceSource(w, h, screenshot(code))))
        // Dark theme.
        assertEquals(code, readQr(RGBLuminanceSource(w, h, screenshot(code, background = 0xFF101414.toInt()))))
    }

    @Test
    fun readsAPictureThatIsSideways() {
        val upright = screenshot(code)
        val turned = IntArray(w * h) { i -> upright[(h - 1 - i % h) * w + i / h] }
        assertEquals(code, readQr(RGBLuminanceSource(h, w, turned)))
    }

    @Test
    fun aPictureWithoutACodeGivesNothing() {
        assertNull(readQr(RGBLuminanceSource(w, h, IntArray(w * h) { -1 })))
        // Half a code, as when the screenshot was cropped.
        assertNull(readQr(RGBLuminanceSource(w, 600, screenshot(code).copyOf(w * 600))))
    }

    @Test
    fun onlyAContactsCodeIsTaken() {
        assertEquals(code, contactCode(code))
        // Someone's web link, and codes for nodes: adding a contact must not act on those.
        for (other in listOf("https://example.org", "MESHNODE1:ABC", "MESHNODE2:ABC", "")) {
            assertThrows(QrPictureException::class.java) { contactCode(other) }
        }
    }
}
