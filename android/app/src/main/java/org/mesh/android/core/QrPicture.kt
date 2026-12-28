package org.mesh.android.core

import android.content.Context
import android.net.Uri
import com.google.zxing.BinaryBitmap
import com.google.zxing.DecodeHintType
import com.google.zxing.LuminanceSource
import com.google.zxing.RGBLuminanceSource
import com.google.zxing.common.HybridBinarizer
import com.google.zxing.qrcode.QRCodeReader
import kotlin.math.max
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.withContext

/** Why a picture gave no contact code; the message is for the user. */
class QrPictureException(msg: String) : Exception(msg)

/**
 * Longest sides to read a picture at, in this order. Screenshots read at the
 * first; a blurred photo, or one of a screen, often reads better smaller; and
 * a code that is small in a large photo needs more pixels.
 */
private val SIDES = intArrayOf(2048, 1024, 3072)

/** The contact code in a picture saved on the phone. Throws [QrPictureException] if it has none. */
suspend fun contactCodeInPicture(context: Context, uri: Uri): String =
    withContext(Dispatchers.Default) {
        val tried = mutableSetOf<Int>()
        for (side in SIDES) {
            ensureActive()
            val bitmap = try {
                MediaPrep.decodeImage(context, uri, side)
            } catch (_: Exception) {
                throw QrPictureException("That picture can't be opened.")
            }
            val source = try {
                // Never scaled up: a small picture is the same every time.
                if (!tried.add(max(bitmap.width, bitmap.height))) continue
                val pixels = IntArray(bitmap.width * bitmap.height)
                bitmap.getPixels(pixels, 0, bitmap.width, 0, 0, bitmap.width, bitmap.height)
                RGBLuminanceSource(bitmap.width, bitmap.height, pixels)
            } finally {
                bitmap.recycle()
            }
            readQr(source)?.let { return@withContext contactCode(it) }
        }
        throw QrPictureException("No QR code found in that picture. Pick one that shows the whole code, sharp and close up.")
    }

/** [text] if it is a contact's code. */
internal fun contactCode(text: String): String =
    if (text.startsWith("MESH1:")) text else throw QrPictureException("The QR code in that picture isn't a contact's code.")

/** The text of the QR code in [source], or null if none can be read. */
internal fun readQr(source: LuminanceSource): String? = try {
    QRCodeReader().decode(BinaryBitmap(HybridBinarizer(source)), mapOf(DecodeHintType.TRY_HARDER to true)).text
} catch (_: Exception) {
    // Not found, or only part of one; ZXing also trips over some odd pictures.
    null
}
