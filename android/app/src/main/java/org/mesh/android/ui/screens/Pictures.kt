package org.mesh.android.ui.screens

import android.animation.ValueAnimator
import android.graphics.BitmapFactory
import android.graphics.ImageDecoder
import android.graphics.drawable.Animatable
import android.graphics.drawable.BitmapDrawable
import android.graphics.drawable.Drawable
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputConnectionWrapper
import android.view.inputmethod.InputContentInfo
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.ExperimentalComposeUiApi
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.drawIntoCanvas
import androidx.compose.ui.graphics.nativeCanvas
import androidx.compose.ui.graphics.painter.Painter
import androidx.compose.ui.platform.InterceptPlatformTextInput
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.PlatformTextInputInterceptor
import androidx.compose.ui.platform.PlatformTextInputMethodRequest
import androidx.compose.ui.platform.PlatformTextInputSession
import java.io.File
import java.nio.ByteBuffer
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.mesh.android.core.MediaPrep
import org.mesh.android.core.MediaTooLargeException
import org.mesh.android.core.PICTURE_HEAD
import org.mesh.android.core.mayMove
import org.mesh.android.core.mayShare
import org.mesh.android.core.start
import org.mesh.android.core.userMessage
import org.mesh.ffi.MediaItem

// ───── from the keyboard ─────

/** What a keyboard may hand over: its GIFs and stickers, and pictures the user copied. */
private val PICTURE_TYPES = arrayOf("image/gif", "image/webp", "image/png", "image/jpeg", "image/*")

/**
 * Lets the keyboard put pictures into the text field in [content]. Compose
 * offers this only to its newer text fields, so it is added on the way to
 * the keyboard. [onPicture] says whether it took the picture.
 */
@OptIn(ExperimentalComposeUiApi::class)
@Composable
internal fun TakesPictures(onPicture: (InputContentInfo) -> Boolean, content: @Composable () -> Unit) {
    val current by rememberUpdatedState(onPicture)
    // The same one all along: another would start the keyboard over.
    InterceptPlatformTextInput(remember { PictureInput { current(it) } }, content)
}

@OptIn(ExperimentalComposeUiApi::class)
private class PictureInput(private val onPicture: (InputContentInfo) -> Boolean) : PlatformTextInputInterceptor {
    override suspend fun interceptStartInputMethod(request: PlatformTextInputMethodRequest, nextHandler: PlatformTextInputSession): Nothing =
        nextHandler.startInputMethod(object : PlatformTextInputMethodRequest {
            override fun createInputConnection(outAttributes: EditorInfo): InputConnection {
                val field = request.createInputConnection(outAttributes)
                outAttributes.contentMimeTypes = PICTURE_TYPES
                return object : InputConnectionWrapper(field, false) {
                    override fun commitContent(inputContentInfo: InputContentInfo, flags: Int, opts: Bundle?): Boolean {
                        if (flags and InputConnection.INPUT_CONTENT_GRANT_READ_URI_PERMISSION != 0) {
                            try {
                                inputContentInfo.requestPermission()
                            } catch (e: RuntimeException) {
                                return false // the keyboard is gone
                            }
                        }
                        return onPicture(inputContentInfo)
                    }
                }
            }
        })
}

/** Why the keyboard's pictures have to wait, when the paperclip has to as well. */
internal fun noPicture(editing: Boolean, preparing: Boolean): String? = when {
    editing -> "Finish editing the message first."
    preparing -> "Wait until the last one is on its way."
    else -> null
}

/**
 * Takes a picture from the keyboard and offers it for sending, like one that
 * was picked: nothing goes out by a tap on the keyboard alone. [refusal] says
 * why there can't be one now, if so, and [asking] whether one waits for the
 * user's answer already: another tap was too quick, and is left alone.
 */
@Composable
internal fun rememberKeyboardPictures(
    refusal: String?,
    asking: () -> Boolean,
    onError: (String) -> Unit,
    onPicked: (List<PendingMedia>) -> Unit,
): (InputContentInfo) -> Boolean {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var copying by remember { mutableStateOf(false) }
    return take@{ content ->
        val uri = content.contentUri
        if (!mayShare(uri.scheme, uri.authority, context.packageName)) return@take false
        if (refusal != null) onError(refusal)
        if (refusal != null || copying || asking()) {
            content.releasePermission()
            return@take true
        }
        copying = true
        scope.launch {
            // Copied at once: the keyboard may take it back later.
            val copy = MediaPrep.keyboardFile(context)
            var kept = false
            try {
                val kind = withContext(Dispatchers.IO) { MediaPrep.copyPicture(context, uri, copy) }
                kept = true
                onPicked(listOf(PendingMedia(Uri.fromFile(copy), kind)))
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                onError(if (e is MediaTooLargeException) e.userMessage() else "Can't read that picture.")
            } finally {
                if (!kept) copy.delete()
                content.releasePermission()
                copying = false
            }
        }
        true
    }
}

// ───── on the screen ─────

/** Pictures up to this size, like stickers, are shown in the chat as they are: their preview is too coarse. */
internal const val SMALL_SIDE = 640

/** What is shown whole in a chat is held in memory, for each one in sight. */
private const val WHOLE_CAP = 8L * 1024 * 1024

/**
 * Whether a moving picture is small enough to play where a still one gets
 * [maxSide]. A file of a few KB can declare huge ones, and Android holds
 * three or four of them in memory, not sampled down.
 */
internal fun canPlay(width: Int, height: Int, maxSide: Int): Boolean =
    width.toLong() * height <= minOf(2048L * 2048L, 4L * maxSide * maxSide)

internal val MediaItem.isGif get() = mime == "image/gif"

/** Whether a chat shows the picture itself once it is on this phone, not only its preview. */
internal val MediaItem.shownWhole: Boolean
    get() = size <= WHOLE_CAP.toULong() && (isGif || mime.startsWith("image/") && maxOf(width, height) in 1u..SMALL_SIDE.toUInt())

/** Draws [drawable] in Compose, and again whenever its next picture is due. */
internal class DrawablePainter(private val drawable: Drawable) : Painter(), Drawable.Callback {
    private val main = Handler(Looper.getMainLooper())
    private val width = drawable.intrinsicWidth.coerceAtLeast(1)
    private val height = drawable.intrinsicHeight.coerceAtLeast(1)
    private var drawn by mutableIntStateOf(0)
    /** Not one that stands still, for whatever reason. */
    val moves = drawable is Animatable
    override val intrinsicSize = Size(width.toFloat(), height.toFloat())

    init {
        drawable.setBounds(0, 0, width, height)
        drawable.callback = this
    }

    fun play(playing: Boolean) {
        (drawable as? Animatable)?.let { if (playing) it.start() else it.stop() }
    }

    override fun DrawScope.onDraw() {
        drawn // read here, so that a change draws it again
        drawIntoCanvas { canvas ->
            canvas.save()
            // Not by its bounds: before Android 12 a moving one ignores them.
            canvas.scale(size.width / width, size.height / height)
            drawable.draw(canvas.nativeCanvas)
            canvas.restore()
        }
    }

    override fun invalidateDrawable(who: Drawable) {
        drawn++
    }

    override fun scheduleDrawable(who: Drawable, what: Runnable, at: Long) {
        main.postAtTime(what, at)
    }

    override fun unscheduleDrawable(who: Drawable, what: Runnable) = main.removeCallbacks(what)
}

/**
 * Decode a picture somebody sent us, moving if it does; before Android 9
 * they all stand still. With the same care as in [decodeUntrusted].
 */
internal fun decodePicture(bytes: ByteArray, maxSide: Int): Drawable? {
    val moving = if (Build.VERSION.SDK_INT < 28 || !mayMove(bytes)) null else runCatching {
        ImageDecoder.decodeDrawable(ImageDecoder.createSource(ByteBuffer.wrap(bytes))) { _, info, _ ->
            check(canPlay(info.size.width, info.size.height, maxSide)) { "too large to play" }
        }
    }.getOrNull()
    return moving ?: decodeUntrusted(maxSide) { BitmapFactory.decodeByteArray(bytes, 0, bytes.size, it) }?.let { BitmapDrawable(null, it) }
}

/** The same for a [file], which may be a large photo. */
internal fun decodePicture(file: File, maxSide: Int): Drawable? {
    val moves = file.length() <= MediaPrep.FILE_CAP && file.inputStream().use { mayMove(it.start(PICTURE_HEAD)) }
    if (moves) return decodePicture(file.readBytes(), maxSide)
    return decodeUntrusted(maxSide) { BitmapFactory.decodeFile(file.absolutePath, it) }?.let { BitmapDrawable(null, it) }
}

/** The picture [load] finds, playing while it is on the screen if [plays]. Null until it is there, and if there is none to show. */
@Composable
internal fun rememberPicture(key: Any?, plays: Boolean = true, load: suspend () -> Drawable?): DrawablePainter? {
    val painter by produceState<DrawablePainter?>(null, key) {
        value = try {
            withContext(Dispatchers.Default) { load()?.let(::DrawablePainter) }
        } catch (e: CancellationException) {
            throw e // or it would take the next one's place
        } catch (e: Throwable) {
            null // too large for this phone, too
        }
    }
    val shown = painter
    DisposableEffect(shown, plays) {
        shown?.play(plays)
        onDispose { shown?.play(false) }
    }
    return shown
}

/** Whether pictures may move by themselves: not if the user turned animations off for the phone. */
internal fun mayPlay(): Boolean = ValueAnimator.areAnimatorsEnabled()
