package org.mesh.android.ui.screens

import android.graphics.BitmapFactory
import android.net.Uri
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.rememberTransformableState
import androidx.compose.foundation.gestures.transformable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.AttachFile
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Download
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.outlined.Description
import androidx.compose.material.icons.outlined.Image
import androidx.compose.material.icons.outlined.Movie
import androidx.compose.material.icons.outlined.SaveAlt
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Checkbox
import androidx.compose.material3.CheckboxDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.MutableState
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.listSaver
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.painter.BitmapPainter
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import android.util.LruCache
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.media3.common.AudioAttributes
import androidx.media3.common.C
import androidx.media3.common.MediaItem as PlayerItem
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.ui.PlayerView
import androidx.navigation.NavHostController
import java.io.File
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.mesh.android.core.MAX_SHARED_FILES
import org.mesh.android.core.MediaKind
import org.mesh.android.core.MediaPrep
import org.mesh.android.core.Mentionable
import org.mesh.android.core.MeshRepository
import org.mesh.android.core.TransferProgress
import org.mesh.android.core.VOICE_MIME
import org.mesh.android.core.trimmed
import org.mesh.android.core.userMessage
import org.mesh.android.ui.components.BackButton
import org.mesh.android.ui.components.DarkSystemBars
import org.mesh.android.ui.components.bottomBarPadding
import org.mesh.android.ui.components.topBarPadding
import org.mesh.android.ui.rememberLoad
import org.mesh.android.ui.theme.Mesh
import org.mesh.ffi.MediaItem
import org.mesh.ffi.Mention
import org.mesh.ffi.MeshException
import org.mesh.ffi.MessageItem
import org.mesh.ffi.TransferStatus

fun sizeLabel(bytes: Long): String = when {
    bytes >= 1_000_000 -> "%.1f MB".format(bytes / 1_000_000.0)
    bytes >= 1_000 -> "${bytes / 1_000} KB"
    else -> "$bytes B"
}

fun durationLabel(ms: Long): String {
    val s = ms / 1000
    return "%d:%02d".format(s / 60, s % 60)
}

/** File extension for a decrypted copy, so viewers and the share sheet recognise it. */
fun extensionFor(mime: String): String = when (mime) {
    "image/webp" -> "webp"
    "image/jpeg" -> "jpg"
    "image/png" -> "png"
    "image/gif" -> "gif"
    "video/mp4" -> "mp4"
    "application/pdf" -> "pdf"
    VOICE_MIME -> "aac"
    else -> android.webkit.MimeTypeMap.getSingleton().getExtensionFromMimeType(mime) ?: "bin"
}

private val MediaItem.isImage get() = mime.startsWith("image/")
private val MediaItem.isVideo get() = mime.startsWith("video/")

/**
 * Decode an image a contact sent us without trusting its header. The core
 * caps the *bytes* of a thumbnail, not its pixel size, and a few KiB of PNG
 * can declare 30000×30000 (3.6 GB once decoded). So: read the bounds first,
 * refuse absurd ones, and sample down until the longest side fits [maxSide].
 */
internal fun decodeUntrusted(maxSide: Int, decode: (BitmapFactory.Options) -> android.graphics.Bitmap?): android.graphics.Bitmap? {
    val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
    decode(bounds)
    val w = bounds.outWidth
    val h = bounds.outHeight
    if (w <= 0 || h <= 0 || w > MAX_DECLARED_SIDE || h > MAX_DECLARED_SIDE) return null
    var sample = 1
    while (maxOf(w, h) / sample > maxSide) sample *= 2
    return decode(BitmapFactory.Options().apply { inSampleSize = sample })
}

/** Larger than any real camera; anything beyond is a malformed or hostile file. */
private const val MAX_DECLARED_SIDE = 1 shl 15
private const val THUMB_MAX_SIDE = 512
private const val VIEWER_MAX_SIDE = 4096

/**
 * Decoded thumbnails by message id. Lists don't carry the bytes any more
 * (P11-a), so each is fetched once and kept while it is likely to scroll
 * back into view. At most 512 px a side, so 16 MiB holds a few dozen.
 */
private val thumbnails = object : LruCache<String, ImageBitmap>(16 * 1024 * 1024) {
    override fun sizeOf(key: String, value: ImageBitmap) = value.width * value.height * 4
}

/** Fetched and decoded off the main thread, once per message. */
@Composable
private fun rememberThumbnail(id: String, has: Boolean): ImageBitmap? {
    val context = LocalContext.current
    val bitmap by androidx.compose.runtime.produceState<ImageBitmap?>(thumbnails.get(id), id, has) {
        if (!has || value != null) return@produceState
        val repo = (context.applicationContext as org.mesh.android.MeshApp).readyRepo() ?: return@produceState
        value = runCatching {
            val bytes = repo.io { thumbnail(id) }
            withContext(Dispatchers.Default) {
                decodeUntrusted(THUMB_MAX_SIDE) { BitmapFactory.decodeByteArray(bytes, 0, bytes.size, it) }?.asImageBitmap()
            }
        }.getOrNull()?.also { thumbnails.put(id, it) }
    }
    return bitmap
}

/**
 * The media part of a bubble (screen 3): thumbnail with tap-to-download,
 * a progress ring while chunks move, play badge for video, or a file row.
 */
@Composable
fun MediaContent(m: MessageItem, progress: TransferProgress?, fg: Color, onHold: (() -> Unit)?, onOpen: () -> Unit, onDownload: () -> Unit) {
    val media = m.media ?: return
    val size = media.size.toLong()
    val have = progress?.done ?: media.haveBytes.toLong()
    val state = if (m.outgoing) TransferStatus.DONE else media.download
    val click = when (state) {
        TransferStatus.DONE -> onOpen
        TransferStatus.IDLE, TransferStatus.FAILED -> onDownload
        TransferStatus.PENDING -> ({})
    }
    val thumb = rememberThumbnail(m.id, media.hasThumbnail)
    val context = LocalContext.current
    val plays = remember { mayPlay() }
    val whole = if (state != TransferStatus.DONE || !media.shownWhole) null else rememberPicture(m.id, plays) {
        (context.applicationContext as org.mesh.android.MeshApp).readyRepo()?.mediaBytes(m.id)?.let { decodePicture(it, SMALL_SIDE) }
    }

    if (!media.isImage && !media.isVideo) {
        Row(
            Modifier.width(240.dp).clip(RoundedCornerShape(12.dp)).tapOrHold(onHold, onClick = click).padding(vertical = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Box(Modifier.size(42.dp).clip(CircleShape).background(Mesh.TealTint), contentAlignment = Alignment.Center) {
                when (state) {
                    TransferStatus.PENDING -> CircularProgressIndicator(progress = { if (size == 0L) 0f else have.toFloat() / size }, color = Mesh.Teal, modifier = Modifier.size(28.dp), strokeWidth = 3.dp)
                    TransferStatus.IDLE -> Icon(Icons.Filled.Download, contentDescription = "Download", tint = Mesh.TealDark)
                    TransferStatus.FAILED -> Icon(Icons.Filled.Refresh, contentDescription = "Retry download", tint = Mesh.Red)
                    TransferStatus.DONE -> Icon(Icons.Outlined.Description, contentDescription = null, tint = Mesh.TealDark)
                }
            }
            Column(Modifier.weight(1f)) {
                Text(
                    media.fileName ?: media.mime.substringAfter('/').uppercase(), color = fg, fontWeight = FontWeight.SemiBold, fontSize = 14.sp,
                    maxLines = 2, overflow = TextOverflow.Ellipsis,
                )
                Text(statusLine(m, media, have), color = fg.copy(alpha = 0.75f), fontSize = 12.sp)
            }
        }
        return
    }

    val ratio = if (media.width > 0u && media.height > 0u) (media.width.toFloat() / media.height.toFloat()).coerceIn(0.5f, 2f) else 4f / 3f
    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
        Box(
            Modifier.width(240.dp).aspectRatio(ratio).clip(RoundedCornerShape(12.dp)).background(Mesh.Ink.copy(alpha = 0.08f)).tapOrHold(onHold, onClick = click),
            contentAlignment = Alignment.Center,
        ) {
            val what = if (media.isVideo) "Video" else if (media.isGif) "GIF" else "Photo"
            if (whole != null) {
                Image(whole, contentDescription = what, contentScale = ContentScale.Crop, modifier = Modifier.fillMaxSize())
            } else if (thumb != null) {
                Image(thumb, contentDescription = what, contentScale = ContentScale.Crop, modifier = Modifier.fillMaxSize())
            } else {
                Icon(if (media.isVideo) Icons.Outlined.Movie else Icons.Outlined.Image, contentDescription = null, tint = Mesh.Muted, modifier = Modifier.size(40.dp))
            }
            val badge = Modifier.size(52.dp).clip(CircleShape).background(Color.Black.copy(alpha = 0.55f))
            when (state) {
                TransferStatus.IDLE -> Box(badge, contentAlignment = Alignment.Center) {
                    Icon(Icons.Filled.Download, contentDescription = "Download ${sizeLabel(size)}", tint = Color.White)
                }
                TransferStatus.PENDING -> Box(badge, contentAlignment = Alignment.Center) {
                    CircularProgressIndicator(
                        progress = { if (size == 0L) 0f else (have.toFloat() / size).coerceIn(0f, 1f) },
                        color = Color.White, trackColor = Color.White.copy(alpha = 0.25f), modifier = Modifier.size(40.dp), strokeWidth = 3.dp,
                    )
                }
                TransferStatus.FAILED -> Box(badge, contentAlignment = Alignment.Center) {
                    Icon(Icons.Filled.Refresh, contentDescription = "Retry download", tint = Color.White)
                }
                TransferStatus.DONE -> if (media.isVideo) Box(badge, contentAlignment = Alignment.Center) {
                    Icon(Icons.Filled.PlayArrow, contentDescription = "Play video", tint = Color.White, modifier = Modifier.size(32.dp))
                }
            }
            // Of a GIF, only while it stands still.
            val label = when {
                media.isVideo && media.durationMs > 0u -> durationLabel(media.durationMs.toLong())
                media.isGif && (whole?.moves != true || !plays) -> "GIF"
                else -> null
            }
            if (label != null) {
                Text(
                    label, color = Color.White, fontSize = 11.sp,
                    modifier = Modifier.align(Alignment.BottomStart).padding(6.dp).clip(RoundedCornerShape(6.dp))
                        .background(Color.Black.copy(alpha = 0.55f)).padding(horizontal = 5.dp, vertical = 1.dp),
                )
            }
        }
        Text(statusLine(m, media, have), color = fg.copy(alpha = 0.8f), fontSize = 12.sp)
    }
}

internal fun statusLine(m: MessageItem, media: MediaItem, have: Long): String {
    val size = media.size.toLong()
    if (m.outgoing) {
        return when (media.upload) {
            TransferStatus.PENDING -> "Copying to their mailbox · ${sizeLabel(media.uploadedBytes.toLong())} of ${sizeLabel(size)}"
            TransferStatus.FAILED -> "${sizeLabel(size)} · they can fetch it while you're online"
            else -> sizeLabel(size)
        }
    }
    return when (media.download) {
        TransferStatus.IDLE -> "${sizeLabel(size)} · tap to download"
        TransferStatus.PENDING -> "${sizeLabel(have)} of ${sizeLabel(size)}"
        TransferStatus.FAILED -> "Download stopped · tap to retry"
        TransferStatus.DONE -> sizeLabel(size)
    }
}

/** A picked item waiting for confirmation (screen 10). */
data class PendingMedia(val uri: Uri, val kind: MediaKind)

/** What the user picked and may still send. Turning the phone back after taking a photo starts the screen over, and must not lose it. */
@Composable
internal fun rememberPendingMedia(): MutableState<List<PendingMedia>?> = rememberSaveable(stateSaver = PENDING_SAVER) { mutableStateOf(null) }

private val PENDING_SAVER = listSaver<List<PendingMedia>?, String>(
    save = { picked -> picked.orEmpty().flatMap { listOf(it.uri.toString(), it.kind.name) } },
    restore = { saved ->
        saved.chunked(2) { (uri, kind) -> PendingMedia(Uri.parse(uri), MediaKind.valueOf(kind)) }
            // Photos taken in Mesh are gone if Android ended the app meanwhile.
            .filter { it.uri.scheme != "file" || File(it.uri.path.orEmpty()).exists() }
            .ifEmpty { null }
    },
)

/** Paperclip button: the camera, the photo/video picker (no storage permission) or any files, several at once. */
@Composable
fun AttachButton(enabled: Boolean, onPicked: (List<PendingMedia>) -> Unit) {
    val context = LocalContext.current
    // Coming back from the picker must not trigger the app lock.
    val lock = (context.applicationContext as org.mesh.android.MeshApp).repo.lock
    var menu by remember { mutableStateOf(false) }
    // Saved: turning the phone to take the photo starts the screen over.
    var camera by rememberSaveable { mutableStateOf(false) }
    val hasCamera = remember { context.packageManager.hasSystemFeature(android.content.pm.PackageManager.FEATURE_CAMERA_ANY) }
    val locked by lock.locked.collectAsState()
    LaunchedEffect(locked) { if (locked) camera = false }
    if (camera) CameraDialog(
        onTaken = {
            camera = false
            onPicked(listOf(PendingMedia(it, MediaKind.IMAGE)))
        },
        onDismiss = { camera = false },
    )
    fun picked(uris: List<Uri>) {
        // The file picker has no limit of its own.
        if (uris.isNotEmpty()) onPicked(uris.take(MAX_SHARED_FILES).map { PendingMedia(it, MediaPrep.kindOf(context, it)) })
        if (uris.size > MAX_SHARED_FILES) {
            android.widget.Toast.makeText(context, "Only the first $MAX_SHARED_FILES are taken", android.widget.Toast.LENGTH_LONG).show()
        }
    }
    val visual = rememberLauncherForActivityResult(ActivityResultContracts.PickMultipleVisualMedia(MAX_SHARED_FILES)) { picked(it) }
    val document = rememberLauncherForActivityResult(ActivityResultContracts.OpenMultipleDocuments()) { picked(it) }
    Box {
        IconButton(onClick = { menu = true }, enabled = enabled) {
            Icon(Icons.Filled.AttachFile, contentDescription = "Attach", tint = if (enabled) Mesh.Muted else Mesh.Outline)
        }
        DropdownMenu(expanded = menu, onDismissRequest = { menu = false }) {
            if (hasCamera) DropdownMenuItem(text = { Text("Take a photo") }, onClick = { menu = false; camera = true })
            DropdownMenuItem(text = { Text("Photo or video") }, onClick = {
                menu = false
                lock.leavingOnPurpose()
                visual.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageAndVideo))
            })
            DropdownMenuItem(text = { Text("File") }, onClick = {
                menu = false
                lock.leavingOnPurpose()
                document.launch(arrayOf("*/*"))
            })
        }
    }
}

/** "photo", "3 videos", or "4 items" for a mix. */
internal fun mediaCount(kinds: List<MediaKind>): String {
    val one = when (kinds.distinct().singleOrNull()) {
        MediaKind.IMAGE -> "photo"
        MediaKind.GIF -> "GIF"
        MediaKind.VIDEO -> "video"
        MediaKind.FILE -> "file"
        null -> "item"
    }
    return if (kinds.size == 1) one else "${kinds.size} ${one}s"
}

@Composable
private fun rememberPreview(pending: PendingMedia): ImageBitmap? {
    val context = LocalContext.current
    val preview by androidx.compose.runtime.produceState<ImageBitmap?>(null, pending) {
        value = withContext(Dispatchers.IO) {
            runCatching {
                when (pending.kind) {
                    MediaKind.IMAGE, MediaKind.GIF -> MediaPrep.preview(context, pending.uri)
                    MediaKind.VIDEO -> android.media.MediaMetadataRetriever().let { r ->
                        try {
                            r.setDataSource(context, pending.uri)
                            r.getFrameAtTime(0)
                        } finally {
                            r.release()
                        }
                    }
                    MediaKind.FILE -> null
                }?.asImageBitmap()
            }.getOrNull()
        }
    }
    return preview
}

/** Screen 10: confirm photos, videos or files before they are prepared and sent. In a group, the caption can mean somebody of [who]. */
@Composable
fun SendMediaDialog(
    pending: List<PendingMedia>,
    name: String,
    onSend: (original: Boolean, caption: String?, picked: List<Mention>) -> Unit,
    onDismiss: () -> Unit,
    who: List<Mentionable> = emptyList(),
) {
    val context = LocalContext.current
    var original by rememberSaveable { mutableStateOf(false) }
    val caption = rememberSaveable(saver = Writing.Saver) { Writing() }
    val found = caption.suggested(who)
    val kinds = pending.map { it.kind }
    val seen = pending.filter { it.kind != MediaKind.FILE }
    val files by androidx.compose.runtime.produceState("", pending) {
        val picked = pending.filter { it.kind == MediaKind.FILE }
        value = withContext(Dispatchers.IO) { sharedSummary(null, picked.map { MediaPrep.fileName(context, it.uri) }) }
    }
    fun drop() {
        pending.forEach { MediaPrep.discard(context, it.uri) } // a photo just taken here
        onDismiss()
    }
    AlertDialog(
        onDismissRequest = ::drop,
        title = { Text("Send ${mediaCount(kinds)} to $name?") },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                if (seen.size == 1) {
                    val one = seen.single()
                    val still = rememberPreview(one)
                    val moving = if (one.kind != MediaKind.GIF) null else rememberPicture(one.uri, remember { mayPlay() }) {
                        MediaPrep.readSmall(context, one.uri)?.let { decodePicture(it, SMALL_SIDE) }
                    }
                    // With the keyboard open there is only room for this or the names.
                    if (still != null && found == null) {
                        // All of a sticker or GIF, but as much of a photo as fits.
                        val small = one.kind == MediaKind.GIF || maxOf(still.width, still.height) <= SMALL_SIDE
                        Image(
                            moving ?: BitmapPainter(still), contentDescription = "Preview", contentScale = if (small) ContentScale.Fit else ContentScale.Crop,
                            modifier = Modifier.fillMaxWidth().aspectRatio(4f / 3f).clip(RoundedCornerShape(12.dp)),
                        )
                    }
                } else if (seen.isNotEmpty() && found == null) {
                    LazyRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        items(seen) { p ->
                            Box(Modifier.size(96.dp).clip(RoundedCornerShape(12.dp)).background(Mesh.Ink.copy(alpha = 0.08f)), contentAlignment = Alignment.Center) {
                                val preview = rememberPreview(p)
                                if (preview != null) Image(preview, contentDescription = null, contentScale = ContentScale.Crop, modifier = Modifier.fillMaxSize())
                                if (p.kind == MediaKind.VIDEO) Icon(Icons.Outlined.Movie, contentDescription = "Video", tint = if (preview != null) Color.White else Mesh.Muted)
                            }
                        }
                    }
                }
                if (found != null) MentionPicker(found, Modifier.heightIn(max = 168.dp)) { caption.pick(found, it) }
                OutlinedTextField(
                    caption.value, { caption.type(it) }, label = { Text("Add a caption") }, maxLines = 4, modifier = Modifier.fillMaxWidth(),
                    visualTransformation = rememberMentionMarks(who, caption.pickedIn(caption.value.text)),
                    shape = RoundedCornerShape(12.dp), keyboardOptions = KeyboardOptions(capitalization = KeyboardCapitalization.Sentences),
                )
                if (files.isNotEmpty()) Text(files, fontWeight = FontWeight.SemiBold, maxLines = 3, overflow = TextOverflow.Ellipsis)
                Text(
                    kinds.distinct().sorted().joinToString(" ") { kind ->
                        when (kind) {
                            MediaKind.IMAGE -> "Location and camera details are removed. Photos are resized to 2048 px, or 4096 px at original size."
                            MediaKind.GIF -> "GIFs that move are sent as they are, without hidden details, up to 25 MB. Others are sent like a photo."
                            MediaKind.VIDEO -> "Videos are converted to 720p (up to 3 minutes, 50 MB)."
                            MediaKind.FILE -> "Files are sent as they are, with their name, up to 25 MB."
                        }
                    },
                    fontSize = 14.sp, color = Mesh.Ink2,
                )
                if (seen.isNotEmpty()) {
                    Row(verticalAlignment = Alignment.CenterVertically, modifier = Modifier.clickable { original = !original }) {
                        Checkbox(checked = original, onCheckedChange = { original = it }, colors = CheckboxDefaults.colors(checkedColor = Mesh.Teal))
                        Text("Send original size", fontSize = 14.sp)
                    }
                }
            }
        },
        confirmButton = { TextButton(onClick = { caption.value.text.let { onSend(original, it.trim().ifEmpty { null }, caption.pickedIn(it).trimmed(it)) } }) { Text("Send", color = Mesh.TealDark, fontWeight = FontWeight.SemiBold) } },
        dismissButton = { TextButton(onClick = ::drop) { Text("Cancel", color = Mesh.Muted) } },
    )
}

/**
 * The media viewer: decrypts into the app cache while open (§9), shows
 * photos (pinch to zoom) and plays video, and saves a copy on request.
 */
@Composable
fun MediaViewerScreen(repo: MeshRepository, nav: NavHostController, contactId: Long, messageId: String) {
    val scope = rememberCoroutineScope()
    val context = LocalContext.current
    // Just this message (P11-a), not the whole chat around it.
    val loaded by rememberLoad(repo, messageId) { message(messageId) }
    val m = loaded?.getOrNull()
    val media = m?.media
    var file by remember { mutableStateOf<File?>(null) }
    var error by remember { mutableStateOf<String?>(null) }

    // Deleted, or its time was up: there is nothing left to show.
    val gone = loaded?.fold({ it.media == null }, { it is MeshException.NotFound }) == true
    val here = LocalLifecycleOwner.current
    LaunchedEffect(gone) {
        // Unless the user is on the way out already: that would close the chat too.
        if (gone && nav.currentBackStackEntry == here) nav.popBackStack()
    }

    LaunchedEffect(media?.download, m?.outgoing) {
        if (media != null && file == null && (m.outgoing || media.download == TransferStatus.DONE)) {
            runCatching { repo.openMedia(messageId, extensionFor(media.mime)) }
                .onSuccess { file = it }
                .onFailure { error = it.userMessage() }
        }
    }
    // By id, even when nothing was opened yet: the export may still finish.
    val ext = media?.mime?.let(::extensionFor)
    DisposableEffect(ext) { onDispose { if (ext != null) repo.closeMedia(messageId, ext) } }
    DarkSystemBars()
    // The viewer stays composed under the app lock: a video must stop there (A2).
    val locked by repo.lock.locked.collectAsState()

    val save = rememberLauncherForActivityResult(ActivityResultContracts.CreateDocument(media?.mime ?: "application/octet-stream")) { uri ->
        val f = file
        if (uri != null && f != null) scope.launch(Dispatchers.IO) {
            runCatching { context.contentResolver.openOutputStream(uri).use { out -> f.inputStream().use { it.copyTo(out!!) } } }
                .onFailure { error = it.userMessage() }
        }
    }

    Box(Modifier.fillMaxSize().background(Color.Black)) {
        val f = file
        when {
            f == null -> {
                val p = repo.transfers.collectAsState().value[messageId]
                Column(Modifier.align(Alignment.Center), horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    if (error == null) CircularProgressIndicator(progress = { p?.fraction ?: 0f }, color = Color.White)
                    Text(error ?: "Downloading…", color = Color.White, fontSize = 14.sp)
                }
            }
            media?.mime?.startsWith("image/") == true -> ZoomableImage(f, if (media.isGif) "GIF" else "Photo")
            media?.mime?.startsWith("video/") == true -> VideoPlayer(f, paused = locked)
            else -> Column(Modifier.align(Alignment.Center), horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(10.dp)) {
                Icon(Icons.Outlined.Description, contentDescription = null, tint = Color.White, modifier = Modifier.size(56.dp))
                media?.fileName?.let { Text(it, color = Color.White, fontWeight = FontWeight.SemiBold, textAlign = TextAlign.Center, modifier = Modifier.padding(horizontal = 24.dp)) }
                Text("${media?.mime} · ${sizeLabel(media?.size?.toLong() ?: 0)}", color = Color.White)
                Text("Save it to open it with another app.", color = Color.White.copy(alpha = 0.7f), fontSize = 13.sp)
            }
        }
        Row(
            Modifier.fillMaxWidth().topBarPadding().padding(4.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            IconButton(onClick = { nav.popBackStack() }) { Icon(Icons.Filled.Close, contentDescription = "Close", tint = Color.White) }
            Box(Modifier.weight(1f))
            if (file != null && media != null) {
                IconButton(onClick = {
                    repo.lock.leavingOnPurpose()
                    save.launch(media.fileName ?: "mesh-${messageId.take(8)}.${extensionFor(media.mime)}")
                }) {
                    Icon(Icons.Outlined.SaveAlt, contentDescription = "Save a copy", tint = Color.White)
                }
            }
        }
        val caption = media?.caption
        if (file != null && error == null && caption != null && media?.mime?.startsWith("image/") == true) {
            Text(
                caption, color = Color.White, fontSize = 15.sp, lineHeight = 21.sp, maxLines = 6, overflow = TextOverflow.Ellipsis,
                modifier = Modifier.align(Alignment.BottomCenter).fillMaxWidth().background(Color.Black.copy(alpha = 0.55f))
                    .bottomBarPadding().padding(horizontal = 20.dp, vertical = 12.dp),
            )
        }
        if (file != null && error != null) {
            Text(error!!, color = Mesh.Red, modifier = Modifier.align(Alignment.BottomCenter).bottomBarPadding().padding(16.dp))
        }
    }
}

@Composable
private fun ZoomableImage(file: File, what: String) {
    val picture = rememberPicture(file) { decodePicture(file, VIEWER_MAX_SIDE) }
    var scale by remember { mutableFloatStateOf(1f) }
    var offset by remember { mutableStateOf(androidx.compose.ui.geometry.Offset.Zero) }
    val state = rememberTransformableState { zoom, pan, _ ->
        scale = (scale * zoom).coerceIn(1f, 6f)
        offset = if (scale == 1f) androidx.compose.ui.geometry.Offset.Zero else offset + pan
    }
    picture?.let {
        Image(
            it, contentDescription = what, contentScale = ContentScale.Fit,
            modifier = Modifier.fillMaxSize().transformable(state).graphicsLayer {
                scaleX = scale; scaleY = scale; translationX = offset.x; translationY = offset.y
            },
        )
    }
}

/**
 * Plays a decrypted video. It stops when Mesh leaves the screen or the app
 * lock covers it ([paused]): a private video must not carry on playing in
 * the background (A2). It takes audio focus like any media player and
 * pauses when headphones are unplugged. Playing again is the user's tap.
 */
@Composable
private fun VideoPlayer(file: File, paused: Boolean) {
    val context = LocalContext.current
    val player = remember(file) {
        ExoPlayer.Builder(context)
            .setAudioAttributes(
                AudioAttributes.Builder().setUsage(C.USAGE_MEDIA).setContentType(C.AUDIO_CONTENT_TYPE_MOVIE).build(),
                /* handleAudioFocus = */ true,
            )
            .setHandleAudioBecomingNoisy(true)
            .build().apply {
                setMediaItem(PlayerItem.fromUri(Uri.fromFile(file)))
                prepare()
                playWhenReady = !paused
            }
    }
    DisposableEffect(player) { onDispose { player.release() } }
    LaunchedEffect(player, paused) { if (paused) player.pause() }
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    DisposableEffect(player, lifecycle) {
        val observer = LifecycleEventObserver { _, event -> if (event == Lifecycle.Event.ON_STOP) player.pause() }
        lifecycle.addObserver(observer)
        onDispose { lifecycle.removeObserver(observer) }
    }
    AndroidView(
        factory = { PlayerView(it).apply { this.player = player } },
        modifier = Modifier.fillMaxSize().bottomBarPadding(),
    )
}
