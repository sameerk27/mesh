package org.mesh.android.ui.components

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.filled.Done
import androidx.compose.material.icons.filled.DoneAll
import androidx.compose.material.icons.filled.ErrorOutline
import androidx.compose.material.icons.outlined.Email
import androidx.compose.material.icons.outlined.Schedule
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import android.app.Activity
import android.graphics.BitmapFactory
import android.util.LruCache
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalView
import androidx.core.view.WindowCompat
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.google.zxing.BarcodeFormat
import com.google.zxing.EncodeHintType
import com.google.zxing.qrcode.QRCodeWriter
import com.google.zxing.qrcode.decoder.ErrorCorrectionLevel
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.mesh.android.MeshApp
import org.mesh.android.ui.attempt
import org.mesh.android.ui.screens.decodeUntrusted
import org.mesh.ffi.MessageStatus
import org.mesh.android.ui.theme.Mesh

/** Light status and navigation bar icons while a dark screen (scanner, viewer) is shown. */
@Composable
fun DarkSystemBars() {
    val view = LocalView.current
    DisposableEffect(view, Mesh.dark) {
        val window = (view.context as? Activity)?.window
        val bars = window?.let { WindowCompat.getInsetsController(it, view) }
        bars?.isAppearanceLightStatusBars = false
        bars?.isAppearanceLightNavigationBars = false
        onDispose {
            bars?.isAppearanceLightStatusBars = !Mesh.dark
            bars?.isAppearanceLightNavigationBars = !Mesh.dark
        }
    }
}

/** Decoded photos of people, by who and which one. Each is at most 512 px a side. */
private val photoCache = object : LruCache<String, ImageBitmap>(12 * 1024 * 1024) {
    override fun sizeOf(key: String, value: ImageBitmap) = value.width * value.height * 4
}
private const val PHOTO_MAX_SIDE = 512

/** The photo of contact [id], or ours for 0, if there is one. */
@Composable
internal fun rememberPhoto(id: Long): ImageBitmap? {
    if (id < 0) return null // a group
    val repo = (LocalContext.current.applicationContext as? MeshApp)?.readyRepo() ?: return null
    val which = repo.photos.collectAsState().value[id] ?: return null
    val cached = "$id:$which"
    // Keyed, or someone else's photo would show until this one is loaded.
    return key(cached) {
        val decoded by produceState<ImageBitmap?>(photoCache.get(cached)) {
            if (value != null) return@produceState
            value = attempt {
                val bytes = repo.io { photo(id) }
                withContext(Dispatchers.Default) {
                    bytes?.let { b -> decodeUntrusted(PHOTO_MAX_SIDE) { BitmapFactory.decodeByteArray(b, 0, b.size, it) }?.asImageBitmap() }
                }
            }.getOrNull()?.also { photoCache.put(cached, it) }
        }
        decoded
    }
}

/** A person's photo, or their first letter; [id] is a contact, 0 for us, negative for a group. */
@Composable
fun Avatar(id: Long, name: String, size: Dp = 48.dp) {
    val photo = rememberPhoto(id)
    if (photo != null) {
        // The name is right beside it.
        Image(photo, contentDescription = null, contentScale = ContentScale.Crop, modifier = Modifier.size(size).clip(CircleShape))
        return
    }
    val (bg, fg) = Mesh.Avatars[Math.floorMod(id, Mesh.Avatars.size.toLong()).toInt()]
    Box(
        Modifier.size(size).clip(CircleShape).background(bg),
        contentAlignment = Alignment.Center,
    ) {
        Text(
            name.trim().take(1).uppercase().ifEmpty { "?" },
            color = fg,
            fontFamily = Mesh.Display,
            fontWeight = FontWeight.SemiBold,
            fontSize = (size.value * 0.38f).sp,
        )
    }
}

@Composable
fun BackButton(label: String, onClick: () -> Unit) {
    IconButton(onClick = onClick) {
        Icon(Icons.AutoMirrored.Filled.ArrowBack, contentDescription = label, tint = Mesh.Ink)
    }
}

@Composable
fun PrimaryButton(text: String, onClick: () -> Unit, modifier: Modifier = Modifier, enabled: Boolean = true, height: Dp = 56.dp) {
    Button(
        onClick = onClick,
        enabled = enabled,
        modifier = modifier.fillMaxWidth().height(height),
        shape = RoundedCornerShape(16.dp),
        colors = ButtonDefaults.buttonColors(containerColor = Mesh.Teal, contentColor = Color.White),
    ) { Text(text, style = MaterialTheme.typography.labelLarge) }
}

@Composable
fun SecondaryButton(
    text: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    danger: Boolean = false,
    height: Dp = 52.dp,
    enabled: Boolean = true,
) {
    OutlinedButton(
        onClick = onClick,
        enabled = enabled,
        modifier = modifier.fillMaxWidth().height(height),
        shape = RoundedCornerShape(16.dp),
        border = BorderStroke(1.5.dp, (if (danger) Mesh.RedLine else Mesh.Outline).copy(alpha = if (enabled) 1f else 0.4f)),
        colors = ButtonDefaults.outlinedButtonColors(contentColor = if (danger) Mesh.Red else Mesh.Ink),
    ) { Text(text, fontWeight = FontWeight.SemiBold, fontSize = 15.sp) }
}

/** A tinted info strip (amber warning, teal success, grey note). */
@Composable
fun Notice(bg: Color, fg: Color, modifier: Modifier = Modifier, content: @Composable RowScope.() -> Unit) {
    Row(
        modifier.fillMaxWidth().clip(RoundedCornerShape(12.dp)).background(bg).padding(horizontal = 14.dp, vertical = 12.dp),
        horizontalArrangement = Arrangement.spacedBy(10.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        androidx.compose.runtime.CompositionLocalProvider(
            androidx.compose.material3.LocalContentColor provides fg,
        ) { content() }
    }
}

/** Status ticks for an outgoing bubble (screens 3 and 11). */
@Composable
fun StatusIcon(status: MessageStatus, tint: Color, readTint: Color) {
    val (icon, label) = when (status) {
        MessageStatus.QUEUED -> Icons.Outlined.Schedule to "Queued"
        // In their mailbox, or in a group with a member who passes it on.
        MessageStatus.MAILBOX -> Icons.Outlined.Email to "On its way"
        MessageStatus.SENT -> Icons.Filled.Done to "Sent"
        MessageStatus.DELIVERED -> Icons.Filled.DoneAll to "Delivered"
        MessageStatus.READ -> Icons.Filled.DoneAll to "Read"
        MessageStatus.FAILED -> Icons.Filled.ErrorOutline to "Failed"
    }
    val color = when (status) {
        // Red would hardly show on the bubble; the line under it is red.
        MessageStatus.READ, MessageStatus.FAILED -> readTint
        else -> tint
    }
    Icon(icon, contentDescription = label, tint = color, modifier = Modifier.size(15.dp))
}

/** A QR code drawn from [text] with ZXing; dark modules on white. */
@Composable
fun QrCode(text: String, modifier: Modifier = Modifier, description: String) {
    val matrix = remember(text) {
        QRCodeWriter().encode(
            text, BarcodeFormat.QR_CODE, 0, 0,
            mapOf(EncodeHintType.ERROR_CORRECTION to ErrorCorrectionLevel.M, EncodeHintType.MARGIN to 0),
        )
    }
    // On a dark screen the code brings its own white edge: scanners need one.
    val edge = if (Mesh.dark) Modifier.clip(RoundedCornerShape(12.dp)).background(Color.White).padding(14.dp) else Modifier.background(Color.White)
    Canvas(modifier.then(edge).semantics { contentDescription = description }) {
        val n = matrix.width
        val cell = size.minDimension / n
        for (y in 0 until n) for (x in 0 until n) {
            if (matrix[x, y]) drawRect(Mesh.QrInk, Offset(x * cell, y * cell), Size(cell + 0.5f, cell + 0.5f))
        }
    }
}

/** How long ago a day was, as far as the labels below care. */
internal enum class Ago { TODAY, YESTERDAY, THIS_WEEK, EARLIER }

internal fun agoOf(ms: Long, now: Long = System.currentTimeMillis()): Ago {
    fun day(at: Long, back: Int = 0) = java.util.Calendar.getInstance()
        .apply { timeInMillis = at; add(java.util.Calendar.DAY_OF_YEAR, -back) }
        .let { it.get(java.util.Calendar.YEAR) to it.get(java.util.Calendar.DAY_OF_YEAR) }
    return when {
        day(ms) == day(now) -> Ago.TODAY
        day(ms) == day(now, back = 1) -> Ago.YESTERDAY
        now - ms < 6L * 24 * 3600 * 1000 -> Ago.THIS_WEEK
        else -> Ago.EARLIER
    }
}

private fun dated(pattern: String, ms: Long) = java.text.SimpleDateFormat(pattern, java.util.Locale.getDefault()).format(java.util.Date(ms))

/** The time of day as the phone's own clock shows it, with 12 or 24 hours. */
@Composable
fun clockLabel(ms: Long): String = android.text.format.DateFormat.getTimeFormat(LocalContext.current).format(java.util.Date(ms))

/** When something was, in short: the time if it was today, or else the day. */
@Composable
fun timeLabel(ms: Long): String = when (agoOf(ms)) {
    Ago.TODAY -> clockLabel(ms)
    Ago.YESTERDAY -> "Yesterday"
    Ago.THIS_WEEK -> dated("EEE", ms)
    Ago.EARLIER -> dated("d MMM", ms)
}

fun dayLabel(ms: Long): String = when (agoOf(ms)) {
    Ago.TODAY -> "Today"
    Ago.YESTERDAY -> "Yesterday"
    Ago.THIS_WEEK, Ago.EARLIER -> dated("EEEE d MMM", ms)
}

/** For the buttons on top of a full-screen picture: below the status bar, and clear of the sides when the phone is turned. */
@Composable
internal fun Modifier.topBarPadding(): Modifier =
    windowInsetsPadding(WindowInsets.safeDrawing.only(WindowInsetsSides.Top + WindowInsetsSides.Horizontal))

/** The same for what stands at the bottom. */
@Composable
internal fun Modifier.bottomBarPadding(): Modifier =
    windowInsetsPadding(WindowInsets.safeDrawing.only(WindowInsetsSides.Bottom + WindowInsetsSides.Horizontal))
