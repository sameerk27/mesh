package org.mesh.android.core

import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.ImageDecoder
import android.graphics.Matrix
import android.media.MediaMetadataRetriever
import android.net.Uri
import android.os.Build
import android.provider.OpenableColumns
import androidx.exifinterface.media.ExifInterface
import androidx.annotation.OptIn
import androidx.media3.common.MediaItem
import androidx.media3.common.Metadata
import androidx.media3.common.util.UnstableApi
import androidx.media3.common.MimeTypes
import androidx.media3.effect.Presentation
import androidx.media3.transformer.Composition
import androidx.media3.transformer.DefaultEncoderFactory
import androidx.media3.transformer.DefaultMuxer
import androidx.media3.transformer.EditedMediaItem
import androidx.media3.transformer.Effects
import androidx.media3.transformer.ExportException
import androidx.media3.transformer.ExportResult
import androidx.media3.transformer.Muxer
import androidx.media3.transformer.Transformer
import androidx.media3.transformer.VideoEncoderSettings
import java.io.ByteArrayOutputStream
import java.io.File
import java.util.UUID
import kotlin.coroutines.resume
import kotlin.coroutines.resumeWithException
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withContext

/** What the user picked. */
enum class MediaKind { IMAGE, GIF, VIDEO, FILE }

/** A file ready for [org.mesh.ffi.MeshClient.sendMedia]; delete [file] once sent. */
class PreparedMedia(
    val file: File,
    val mime: String,
    val width: Int,
    val height: Int,
    val durationMs: Int,
    val thumbnail: ByteArray,
    /** For files. Photos and videos go without: their names say when they were taken. */
    val name: String? = null,
)

class MediaTooLargeException(msg: String) : Exception(msg)

/**
 * PROTOCOL.md §8.1: prepare media on the device before it is encrypted.
 *
 * - Image: decode (EXIF rotation applied) → longest side 2048 px → WebP 80.
 *   Re-encoding from pixels drops EXIF and every other metadata block.
 * - GIF or moving WebP: as is, or it would stand still, but without
 *   metadata ([movingPicture]).
 * - Video: Media3 Transformer → H.264/AAC, 720p, about 1.5 Mbps.
 * - File: as is.
 *
 * "Send original" keeps up to [ORIGINAL_MAX_SIDE] px (images are still
 * re-encoded, at WebP quality 100, so metadata is still dropped) and keeps
 * the caps.
 */
object MediaPrep {
    const val IMAGE_MAX_SIDE = 2048
    /**
     * "Send original" still has a ceiling (A5, D17): a 50 MP photo decoded
     * whole is a 200 MB bitmap, enough to crash a small phone, and at WebP
     * quality 100 anything much larger fails [IMAGE_CAP] anyway.
     */
    const val ORIGINAL_MAX_SIDE = 4096
    const val IMAGE_QUALITY = 80
    const val IMAGE_CAP = 10L * 1024 * 1024
    const val VIDEO_HEIGHT = 720
    const val VIDEO_BITRATE = 1_500_000
    const val VIDEO_MAX_MS = 3 * 60 * 1000L
    const val VIDEO_CAP = 50L * 1024 * 1024
    const val FILE_CAP = 25L * 1024 * 1024
    private const val THUMB_SIDE = 160
    private const val THUMB_CAP = 8 * 1024
    private const val PREVIEW_SIDE = 1024
    private const val PREVIEW_CAP = 8 * 1024 * 1024
    private const val PHOTO_SIDE = 384
    /** What the core takes (`MAX_PHOTO`). */
    private const val PHOTO_CAP = 32 * 1024

    internal fun outDir(context: Context) = File(context.cacheDir, "outgoing").apply { mkdirs() }

    /** Guess the kind from the content type the picker reports. */
    fun kindOf(context: Context, uri: Uri): MediaKind = kindOf(context.contentResolver.getType(uri).orEmpty())

    fun kindOf(mime: String): MediaKind = when {
        mime == "image/gif" -> MediaKind.GIF
        mime.startsWith("image/") -> MediaKind.IMAGE
        mime.startsWith("video/") -> MediaKind.VIDEO
        else -> MediaKind.FILE
    }

    suspend fun prepare(context: Context, uri: Uri, kind: MediaKind, original: Boolean): PreparedMedia = when (kind) {
        MediaKind.IMAGE, MediaKind.GIF -> withContext(Dispatchers.Default) { moving(context, uri) ?: image(context, uri, original) }
        MediaKind.VIDEO -> video(context, uri, original)
        MediaKind.FILE -> withContext(Dispatchers.IO) { file(context, uri) }
    }

    // ───── images ─────

    private fun image(context: Context, uri: Uri, original: Boolean): PreparedMedia {
        val bitmap = decodeImage(context, uri, if (original) ORIGINAL_MAX_SIDE else IMAGE_MAX_SIDE)
        try {
            val out = File(outDir(context), "${UUID.randomUUID()}.webp")
            out.outputStream().use { bitmap.compress(webp(), if (original) 100 else IMAGE_QUALITY, it) }
            if (out.length() > IMAGE_CAP) {
                out.delete()
                throw MediaTooLargeException("That image is over 10 MB even after compression.")
            }
            return PreparedMedia(out, "image/webp", bitmap.width, bitmap.height, 0, thumbnail(bitmap))
        } finally {
            bitmap.recycle()
        }
    }

    /** A picture that moves, or null if this one doesn't. */
    private fun moving(context: Context, uri: Uri): PreparedMedia? {
        val head = context.contentResolver.openInputStream(uri).use { it?.start(PICTURE_HEAD) }
        if (head == null || !mayMove(head)) return null
        val out = File(outDir(context), UUID.randomUUID().toString())
        var ready = false
        try {
            copy(context, uri, out, "GIFs can be up to 25 MB.")
            val bytes = out.readBytes()
            val picture = movingPicture(bytes) ?: return null
            val still = decodeImage(context, Uri.fromFile(out), THUMB_SIDE)
            val thumb = try { thumbnail(still) } finally { still.recycle() }
            out.outputStream().use { o -> picture.parts.forEach { o.write(bytes, it.first, it.last - it.first + 1) } }
            ready = true
            return PreparedMedia(out, picture.mime, picture.width, picture.height, 0, thumb)
        } finally {
            if (!ready) out.delete()
        }
    }

    /** Decode with EXIF orientation applied, longest side ≤ [maxSide]. */
    internal fun decodeImage(context: Context, uri: Uri, maxSide: Int): Bitmap {
        if (Build.VERSION.SDK_INT >= 28) {
            // ImageDecoder applies EXIF orientation itself.
            val src = ImageDecoder.createSource(context.contentResolver, uri)
            return ImageDecoder.decodeBitmap(src) { decoder, info, _ ->
                decoder.allocator = ImageDecoder.ALLOCATOR_SOFTWARE
                val (w, h) = info.size.width to info.size.height
                val scale = maxSide.toFloat() / max(w, h)
                if (scale < 1f) decoder.setTargetSize((w * scale).roundToInt().coerceAtLeast(1), (h * scale).roundToInt().coerceAtLeast(1))
            }
        }
        val cr = context.contentResolver
        val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
        cr.openInputStream(uri).use { BitmapFactory.decodeStream(it, null, bounds) }
        var sample = 1
        while (max(bounds.outWidth, bounds.outHeight) / (sample * 2) >= maxSide) sample *= 2
        val decoded = cr.openInputStream(uri).use { BitmapFactory.decodeStream(it, null, BitmapFactory.Options().apply { inSampleSize = sample }) }
            ?: throw IllegalArgumentException("Can't read that image.")
        val exif = cr.openInputStream(uri).use { s -> s?.let { ExifInterface(it) } }
        return upright(decoded, maxSide, exif?.rotationDegrees ?: 0, exif?.isFlipped ?: false)
    }

    /** Scaled down, mirrored if [flipped] (a photo of the front camera), then turned by [rotation]. */
    private fun upright(b: Bitmap, maxSide: Int, rotation: Int, flipped: Boolean): Bitmap {
        val scale = (maxSide.toFloat() / max(b.width, b.height)).coerceAtMost(1f)
        if (scale == 1f && rotation == 0 && !flipped) return b
        val m = Matrix().apply { postScale(if (flipped) -scale else scale, scale); postRotate(rotation.toFloat()) }
        return Bitmap.createBitmap(b, 0, 0, b.width, b.height, m, true).also { if (it !== b) b.recycle() }
    }

    @Suppress("DEPRECATION")
    private fun webp(): Bitmap.CompressFormat =
        if (Build.VERSION.SDK_INT >= 30) Bitmap.CompressFormat.WEBP_LOSSY else Bitmap.CompressFormat.WEBP

    /** ≤ 8 KiB WebP for the manifest (§8.2), shown before the download finishes. */
    fun thumbnail(src: Bitmap): ByteArray {
        val scale = (THUMB_SIDE.toFloat() / max(src.width, src.height)).coerceAtMost(1f)
        val small = Bitmap.createScaledBitmap(src, (src.width * scale).roundToInt().coerceAtLeast(1), (src.height * scale).roundToInt().coerceAtLeast(1), true)
        try {
            for (q in intArrayOf(50, 35, 20, 10, 5)) {
                val bytes = ByteArrayOutputStream().also { small.compress(webp(), q, it) }.toByteArray()
                if (bytes.size <= THUMB_CAP) return bytes
            }
            return ByteArray(0)
        } finally {
            if (small !== src) small.recycle()
        }
    }

    // ───── video ─────

    private suspend fun video(context: Context, uri: Uri, original: Boolean): PreparedMedia {
        val durationMs = withContext(Dispatchers.IO) {
            retriever { r ->
                r.setDataSource(context, uri)
                r.extractMetadata(MediaMetadataRetriever.METADATA_KEY_DURATION)?.toLongOrNull() ?: 0L
            }
        }
        if (durationMs > VIDEO_MAX_MS) throw MediaTooLargeException("Videos can be up to 3 minutes long.")
        val out = File(outDir(context), "${UUID.randomUUID()}.mp4")
        transcode(context, uri, out, original)
        if (out.length() > VIDEO_CAP) {
            out.delete()
            throw MediaTooLargeException("That video is over 50 MB even after compression.")
        }
        return withContext(Dispatchers.IO) {
            retriever { r ->
                r.setDataSource(out.absolutePath)
                val w = r.extractMetadata(MediaMetadataRetriever.METADATA_KEY_VIDEO_WIDTH)?.toIntOrNull() ?: 0
                val h = r.extractMetadata(MediaMetadataRetriever.METADATA_KEY_VIDEO_HEIGHT)?.toIntOrNull() ?: 0
                val rot = r.extractMetadata(MediaMetadataRetriever.METADATA_KEY_VIDEO_ROTATION)?.toIntOrNull() ?: 0
                val frame = r.getFrameAtTime(0)
                val thumb = frame?.let { f -> thumbnail(f).also { f.recycle() } } ?: ByteArray(0)
                val (dw, dh) = if (rot == 90 || rot == 270) h to w else w to h
                PreparedMedia(out, "video/mp4", dw, dh, durationMs.toInt(), thumb)
            }
        }
    }

    /** `MediaMetadataRetriever` is only `AutoCloseable` from API 29. */
    private inline fun <T> retriever(block: (MediaMetadataRetriever) -> T): T {
        val r = MediaMetadataRetriever()
        try {
            return block(r)
        } finally {
            r.release()
        }
    }

    /**
     * Transformer hands every input metadata entry (Format.metadata) to the
     * muxer, and Android's muxer writes the recording location into the MP4.
     * That happens whether the video is re-encoded or, for "original",
     * copied as is. Drop them all: location, creation time, XMP, maker data
     * (§8.1). Rotation is not metadata here (Format.rotationDegrees), so it
     * survives. Delegation forwards every other muxer call unchanged.
     */
    @OptIn(UnstableApi::class)
    private class NoMetadataMuxer(private val inner: Muxer) : Muxer by inner {
        override fun addMetadataEntry(metadataEntry: Metadata.Entry) = Unit
    }

    @OptIn(UnstableApi::class)
    private fun noMetadataMuxers(): Muxer.Factory {
        val base = DefaultMuxer.Factory()
        return object : Muxer.Factory by base {
            override fun create(path: String): Muxer = NoMetadataMuxer(base.create(path))
        }
    }

    /** Media3 Transformer runs on a Looper thread: start it from Main. */
    @OptIn(UnstableApi::class)
    private suspend fun transcode(context: Context, uri: Uri, out: File, original: Boolean) = withContext(Dispatchers.Main) {
        suspendCancellableCoroutine { cont ->
            val encoders = DefaultEncoderFactory.Builder(context.applicationContext)
                .setRequestedVideoEncoderSettings(VideoEncoderSettings.Builder().setBitrate(VIDEO_BITRATE).build())
                .build()
            val transformer = Transformer.Builder(context.applicationContext)
                .setVideoMimeType(MimeTypes.VIDEO_H264)
                .setAudioMimeType(MimeTypes.AUDIO_AAC)
                .setEncoderFactory(encoders)
                .setMuxerFactory(noMetadataMuxers())
                .addListener(object : Transformer.Listener {
                    override fun onCompleted(composition: Composition, exportResult: ExportResult) {
                        if (cont.isActive) cont.resume(Unit)
                    }

                    override fun onError(composition: Composition, exportResult: ExportResult, exportException: ExportException) {
                        out.delete()
                        if (cont.isActive) cont.resumeWithException(exportException)
                    }
                })
                .build()
            // "Original" keeps the resolution. With no effects Transformer may copy
            // the samples without re-encoding; the muxer above still drops metadata.
            val effects = if (original) Effects.EMPTY else Effects(listOf(), listOf(Presentation.createForHeight(VIDEO_HEIGHT)))
            val item = EditedMediaItem.Builder(MediaItem.fromUri(uri)).setEffects(effects).build()
            transformer.start(item, out.absolutePath)
            cont.invokeOnCancellation {
                transformer.cancel()
                out.delete()
            }
        }
    }

    // ───── other files ─────

    private fun file(context: Context, uri: Uri): PreparedMedia {
        val cr = context.contentResolver
        val size = cr.query(uri, arrayOf(OpenableColumns.SIZE), null, null, null)?.use { c ->
            if (c.moveToFirst() && !c.isNull(0)) c.getLong(0) else -1L
        } ?: -1L
        if (size > FILE_CAP) throw MediaTooLargeException("Files can be up to 25 MB.")
        val out = File(outDir(context), UUID.randomUUID().toString())
        copy(context, uri, out, "Files can be up to 25 MB.")
        val mime = cr.getType(uri) ?: "application/octet-stream"
        return PreparedMedia(out, mime, 0, 0, 0, ByteArray(0), fileName(context, uri))
    }

    /** Copy what [uri] points to, or say [tooLarge] once it is over [FILE_CAP]. */
    private fun copy(context: Context, uri: Uri, out: File, tooLarge: String) {
        context.contentResolver.openInputStream(uri).use { input ->
            requireNotNull(input) { "Can't read that file." }
            out.outputStream().use { o ->
                val buf = ByteArray(64 * 1024)
                var total = 0L
                while (true) {
                    val n = input.read(buf)
                    if (n < 0) break
                    total += n
                    if (total > FILE_CAP) {
                        out.delete()
                        throw MediaTooLargeException(tooLarge)
                    }
                    o.write(buf, 0, n)
                }
            }
        }
    }

    /** What the picked file is called, if its app says so. */
    fun fileName(context: Context, uri: Uri): String? = runCatching {
        context.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { c ->
            if (c.moveToFirst() && !c.isNull(0)) c.getString(0) else null
        }
    }.getOrNull()?.takeIf { it.isNotBlank() }

    /** Where the camera in Mesh puts a photo, or a video ("mp4"), until it is prepared; nothing goes to the gallery. */
    fun cameraFile(context: Context, type: String = "jpg") = File(outDir(context), "camera-${UUID.randomUUID()}.$type")

    /** The same for a picture from the keyboard. */
    fun keyboardFile(context: Context) = File(outDir(context), "keyboard-${UUID.randomUUID()}")

    /** Copy a picture from the keyboard into [out], and say what it is. */
    fun copyPicture(context: Context, uri: Uri, out: File): MediaKind {
        copy(context, uri, out, "Pictures can be up to 25 MB.")
        return if (out.inputStream().use { mayMove(it.start(PICTURE_HEAD)) }) MediaKind.GIF else MediaKind.IMAGE
    }

    /** Done with [uri]: if it is a [cameraFile] or a [keyboardFile], delete it. Anything else belongs to the user. */
    fun discard(context: Context, uri: Uri) {
        val file = uri.takeIf { it.scheme == "file" }?.path?.let(::File) ?: return
        val ours = file.name.startsWith("camera-") || file.name.startsWith("keyboard-")
        if (file.parentFile == outDir(context) && ours) file.delete()
    }

    /** A GIF the user picked, to see it move before sending. Null if it is large: then its first picture has to do. */
    fun readSmall(context: Context, uri: Uri): ByteArray? =
        context.contentResolver.openInputStream(uri).use { it?.start(PREVIEW_CAP + 1) }?.takeIf { it.size <= PREVIEW_CAP }

    /** A picture the user picked, small, to look at before sending. */
    fun preview(context: Context, uri: Uri): Bitmap = decodeImage(context, uri, PREVIEW_SIDE)

    /**
     * A person's photo (PROTOCOL.md §5.6): the middle of the picture, square,
     * and small enough to travel inside a message. Without metadata, like
     * every picture.
     */
    suspend fun profilePhoto(context: Context, uri: Uri): ByteArray = withContext(Dispatchers.Default) {
        val whole = decodeImage(context, uri, PHOTO_SIDE * 3)
        val side = min(whole.width, whole.height)
        val square = Bitmap.createBitmap(whole, (whole.width - side) / 2, (whole.height - side) / 2, side, side)
        for (px in intArrayOf(PHOTO_SIDE, 256, 128)) {
            val small = Bitmap.createScaledBitmap(square, px, px, true)
            for (q in intArrayOf(80, 60, 40)) {
                val bytes = ByteArrayOutputStream().also { small.compress(webp(), q, it) }.toByteArray()
                if (bytes.size <= PHOTO_CAP) return@withContext bytes
            }
        }
        throw IllegalArgumentException("Can't use that picture. Try another one.")
    }

    /** Remove prepared files left behind by a crash. */
    fun cleanUp(context: Context) {
        outDir(context).listFiles()?.forEach { it.delete() }
    }
}
