package org.mesh.android.ui.screens

import android.Manifest
import android.annotation.SuppressLint
import android.content.pm.ActivityInfo
import android.content.pm.PackageManager
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.net.Uri
import android.view.OrientationEventListener
import android.view.Surface
import androidx.activity.compose.BackHandler
import androidx.activity.compose.LocalActivity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.camera.core.Camera
import androidx.camera.core.CameraSelector
import androidx.camera.core.ImageCapture
import androidx.camera.core.ImageCaptureException
import androidx.camera.core.MirrorMode
import androidx.camera.core.Preview
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.camera.video.FallbackStrategy
import androidx.camera.video.FileOutputOptions
import androidx.camera.video.Quality
import androidx.camera.video.QualitySelector
import androidx.camera.video.Recorder
import androidx.camera.video.Recording
import androidx.camera.video.VideoCapture
import androidx.camera.video.VideoRecordEvent
import androidx.camera.view.PreviewView
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.outlined.Cameraswitch
import androidx.compose.material.icons.outlined.FlashOff
import androidx.compose.material.icons.outlined.FlashOn
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.core.content.ContextCompat
import androidx.lifecycle.compose.LifecycleResumeEffect
import androidx.lifecycle.compose.LocalLifecycleOwner
import java.util.concurrent.atomic.AtomicBoolean
import org.mesh.android.core.MediaKind
import org.mesh.android.core.MediaPrep
import org.mesh.android.ui.theme.Mesh
import org.mesh.android.ui.components.bottomBarPadding
import org.mesh.android.ui.components.topBarPadding

/** A moment less than what can be sent: a recording may run on a little after it was stopped. */
private const val RECORD_MAX_MS = MediaPrep.VIDEO_MAX_MS - 1_000

/**
 * Take a photo or a video without leaving Mesh. Neither the gallery nor
 * another app gets to see it: [onTaken] gets a file of ours, which goes once
 * it is sent or dropped ([MediaPrep.discard]).
 */
@Composable
internal fun CameraDialog(onTaken: (Uri, MediaKind) -> Unit, onDismiss: () -> Unit) {
    Dialog(
        onDismissRequest = onDismiss,
        properties = DialogProperties(usePlatformDefaultWidth = false, decorFitsSystemWindows = false),
    ) { CameraContent(onTaken, onDismiss) }
}

/** How the screen would have to turn for a phone held at [degrees]; null while it lies flat. */
internal fun surfaceRotation(degrees: Int): Int? = when (degrees) {
    OrientationEventListener.ORIENTATION_UNKNOWN -> null
    in 45 until 135 -> Surface.ROTATION_270
    in 135 until 225 -> Surface.ROTATION_180
    in 225 until 315 -> Surface.ROTATION_90
    else -> Surface.ROTATION_0
}

/**
 * What to say about a recording that ended with [error]; null if there is a
 * video to send. One that was cut short, by the limit or because the user left
 * Mesh, is a video all the same.
 */
internal fun recordingProblem(error: Int, hasFile: Boolean): String? = when (error) {
    VideoRecordEvent.Finalize.ERROR_NONE,
    VideoRecordEvent.Finalize.ERROR_DURATION_LIMIT_REACHED,
    VideoRecordEvent.Finalize.ERROR_FILE_SIZE_LIMIT_REACHED,
    VideoRecordEvent.Finalize.ERROR_SOURCE_INACTIVE,
    -> if (hasFile) null else "The video couldn't be recorded. Try again."
    VideoRecordEvent.Finalize.ERROR_INSUFFICIENT_STORAGE -> if (hasFile) null else "There isn't enough space on this phone for a video."
    VideoRecordEvent.Finalize.ERROR_NO_VALID_DATA -> "That was too short. Tap once to start, and again to stop."
    else -> "The video couldn't be recorded. Try again."
}

@SuppressLint("MissingPermission") // for the microphone: asked only if [mic]
@Composable
private fun CameraContent(onTaken: (Uri, MediaKind) -> Unit, onClose: () -> Unit) {
    val context = LocalContext.current
    val owner = LocalLifecycleOwner.current
    val taken by rememberUpdatedState(onTaken)
    var granted by remember {
        mutableStateOf(ContextCompat.checkSelfPermission(context, Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED)
    }
    val ask = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted = it }
    LaunchedEffect(Unit) { if (!granted) ask.launch(Manifest.permission.CAMERA) }
    fun mayHear() = ContextCompat.checkSelfPermission(context, Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED
    var mic by remember { mutableStateOf(mayHear()) }
    val askMic = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { mic = it }
    // It can be allowed in Android's settings meanwhile.
    LifecycleResumeEffect(Unit) {
        mic = mayHear()
        onPauseOrDispose { }
    }
    var video by rememberSaveable { mutableStateOf(false) }
    var recording by remember { mutableStateOf<Recording?>(null) }
    var recordedMs by remember { mutableLongStateOf(0L) }
    var front by rememberSaveable { mutableStateOf(false) }
    var flash by rememberSaveable { mutableStateOf(false) }
    var busy by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<String?>(null) }
    val view = remember { PreviewView(context) }
    var camera by remember { mutableStateOf<Camera?>(null) }
    val capture = remember { ImageCapture.Builder().build() }
    // What is sent is no larger than 720p anyway ([MediaPrep]).
    val film = remember {
        val quality = QualitySelector.from(Quality.HD, FallbackStrategy.lowerQualityOrHigherThan(Quality.HD))
        // Like the photos: from the front as the user saw themselves.
        VideoCapture.Builder(Recorder.Builder().setQualitySelector(quality).build()).setMirrorMode(MirrorMode.MIRROR_MODE_ON_FRONT_ONLY).build()
    }
    val audio = remember { context.getSystemService(AudioManager::class.java) }
    /** Music, and a voice message played here, stop while we record. */
    val focus = remember { AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN_TRANSIENT_EXCLUSIVE).build() }
    // Which way is up, also if the screen doesn't turn with the phone.
    DisposableEffect(capture, film) {
        val listener = object : OrientationEventListener(context) {
            override fun onOrientationChanged(orientation: Int) {
                surfaceRotation(orientation)?.let {
                    if (capture.targetRotation != it) capture.targetRotation = it
                    if (film.targetRotation != it) film.targetRotation = it // a running recording keeps its own
                }
            }
        }
        listener.enable()
        onDispose { listener.disable() }
    }
    // A photo or video can still arrive after the user closed the camera.
    val closed = remember { AtomicBoolean(false) }
    DisposableEffect(Unit) {
        onDispose {
            closed.set(true)
            recording?.stop()
        }
    }

    if (granted) {
        DisposableEffect(owner, front, video) {
            val future = ProcessCameraProvider.getInstance(context)
            val gone = AtomicBoolean(false)
            future.addListener({
                if (!gone.get()) {
                    val opened = runCatching {
                        val provider = future.get()
                        val preview = Preview.Builder().build().also { it.setSurfaceProvider(view.surfaceProvider) }
                        provider.unbindAll()
                        val which = if (front) CameraSelector.DEFAULT_FRONT_CAMERA else CameraSelector.DEFAULT_BACK_CAMERA
                        // Not every phone can do all three at once.
                        provider.bindToLifecycle(owner, which, preview, if (video) film else capture)
                    }
                    camera = opened.getOrNull()
                    error = if (opened.isSuccess) null else "This camera can't be opened."
                }
            }, ContextCompat.getMainExecutor(context))
            onDispose {
                gone.set(true)
                camera = null
                if (future.isDone) runCatching { future.get().unbindAll() }
            }
        }
    }

    // A video has no flash, but a light that stays on.
    LaunchedEffect(camera, video, flash) {
        camera?.let { if (video && it.cameraInfo.hasFlashUnit()) it.cameraControl.enableTorch(flash) }
    }

    fun record() {
        if (recording != null) return
        error = null
        recordedMs = 0
        val file = MediaPrep.cameraFile(context, "mp4")
        val options = FileOutputOptions.Builder(file).apply { setDurationLimitMillis(RECORD_MAX_MS) }.build()
        if (mic) audio.requestAudioFocus(focus)
        recording = runCatching {
            film.output.prepareRecording(context, options)
                .let { if (mic) it.withAudioEnabled() else it }
                .start(ContextCompat.getMainExecutor(context)) { event ->
                    if (event is VideoRecordEvent.Finalize) {
                        recording = null
                        audio.abandonAudioFocusRequest(focus)
                        val problem = recordingProblem(event.error, hasFile = file.length() > 0)
                        if (problem != null || closed.get()) file.delete()
                        if (!closed.get()) {
                            if (problem == null) taken(Uri.fromFile(file), MediaKind.VIDEO) else error = problem
                        }
                    } else {
                        recordedMs = event.recordingStats.recordedDurationNanos / 1_000_000
                    }
                }
        }.onFailure {
            audio.abandonAudioFocusRequest(focus)
            file.delete()
            error = "The video couldn't be recorded. Another app may be using the microphone."
        }.getOrNull()
    }

    if (recording != null) {
        // Back ends the recording. What to do with it is asked next.
        BackHandler { recording?.stop() }
        val activity = LocalActivity.current
        DisposableEffect(Unit) {
            // Turning the phone starts the screen over, which would end the recording.
            val before = activity?.requestedOrientation ?: ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED
            activity?.requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_LOCKED
            view.keepScreenOn = true
            onDispose {
                view.keepScreenOn = false
                activity?.requestedOrientation = before
            }
        }
    }

    fun take() {
        if (busy) return
        busy = true
        error = null
        val file = MediaPrep.cameraFile(context)
        val options = ImageCapture.OutputFileOptions.Builder(file)
            .setMetadata(ImageCapture.Metadata().apply { isReversedHorizontal = front })
            .build()
        capture.flashMode = if (flash) ImageCapture.FLASH_MODE_ON else ImageCapture.FLASH_MODE_OFF
        capture.takePicture(
            options, ContextCompat.getMainExecutor(context),
            object : ImageCapture.OnImageSavedCallback {
                override fun onImageSaved(outputFileResults: ImageCapture.OutputFileResults) {
                    busy = false
                    if (closed.get()) file.delete() else taken(Uri.fromFile(file), MediaKind.IMAGE)
                }

                override fun onError(exception: ImageCaptureException) {
                    file.delete()
                    busy = false
                    error = "The photo couldn't be taken. Try again."
                }
            },
        )
    }

    Box(Modifier.fillMaxSize().background(Color.Black)) {
        if (granted) AndroidView({ view }, Modifier.fillMaxSize())
        else Text(
            "Mesh needs the camera to take photos and videos. You can allow it in Android's settings for Mesh.",
            color = Color.White, textAlign = TextAlign.Center, modifier = Modifier.align(Alignment.Center).padding(32.dp),
        )
        if (recording == null) IconButton(onClick = onClose, modifier = Modifier.topBarPadding().padding(4.dp)) {
            Icon(Icons.Filled.Close, contentDescription = "Close the camera", tint = Color.White)
        }
        Column(
            Modifier.align(Alignment.BottomCenter).fillMaxWidth().background(Color.Black.copy(alpha = 0.35f)).bottomBarPadding().padding(vertical = 20.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            error?.let { Text(it, color = Color.White, fontSize = 14.sp, textAlign = TextAlign.Center, modifier = Modifier.padding(horizontal = 24.dp)) }
            if (video && !mic) Text(
                "The video will have no sound, because Mesh isn't allowed to use the microphone. You can change that in Android's settings for Mesh.",
                color = Color.White, fontSize = 13.sp, textAlign = TextAlign.Center, modifier = Modifier.padding(horizontal = 24.dp),
            )
            if (recording != null) Row(
                Modifier.heightIn(min = 48.dp), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Box(Modifier.size(10.dp).clip(CircleShape).background(RecordRed))
                Text("${durationLabel(recordedMs)} of ${durationLabel(MediaPrep.VIDEO_MAX_MS)}", color = Color.White, fontSize = 15.sp)
            } else Row {
                Mode("Photo", selected = !video, enabled = granted && !busy) { video = false }
                Mode("Video", selected = video, enabled = granted && !busy) {
                    video = true
                    if (!mic) askMic.launch(Manifest.permission.RECORD_AUDIO)
                }
            }
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceEvenly, verticalAlignment = Alignment.CenterVertically) {
                IconButton(onClick = { flash = !flash }, enabled = granted) {
                    Icon(
                        if (flash) Icons.Outlined.FlashOn else Icons.Outlined.FlashOff,
                        contentDescription = "Turn the ${if (video) "light" else "flash"} ${if (flash) "off" else "on"}", tint = Color.White,
                    )
                }
                val ready = granted && !busy && camera != null
                val label = if (!video) "Take the photo" else if (recording == null) "Start recording" else "Stop recording"
                Box(
                    Modifier.size(72.dp).border(4.dp, Color.White, CircleShape).clip(CircleShape)
                        .clickable(enabled = ready, onClickLabel = label, role = Role.Button) {
                            when {
                                !video -> take()
                                recording == null -> record()
                                else -> recording?.stop()
                            }
                        },
                    contentAlignment = Alignment.Center,
                ) {
                    val stop = recording != null
                    Box(
                        Modifier.size(if (stop) 28.dp else 56.dp).clip(if (stop) RoundedCornerShape(6.dp) else CircleShape)
                            .background((if (video) RecordRed else Color.White).copy(alpha = if (ready) 1f else 0.3f)),
                    )
                    if (busy) CircularProgressIndicator(color = Mesh.Teal, strokeWidth = 3.dp, modifier = Modifier.size(28.dp))
                }
                IconButton(onClick = { front = !front }, enabled = granted && !busy && recording == null) {
                    val tint = Color.White.copy(alpha = if (recording == null) 1f else 0.3f)
                    Icon(Icons.Outlined.Cameraswitch, contentDescription = "Switch the camera", tint = tint)
                }
            }
        }
    }
}

/** The same in the light and the dark theme: it lies on the camera's picture. */
private val RecordRed = Color(0xFFE5484D)

@Composable
private fun Mode(text: String, selected: Boolean, enabled: Boolean, onClick: () -> Unit) {
    Box(
        Modifier.heightIn(min = 48.dp).selectable(selected, enabled = enabled, role = Role.Tab, onClick = onClick).padding(horizontal = 20.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(
            text, color = Color.White.copy(alpha = if (selected) 1f else 0.65f), fontSize = 15.sp,
            fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Normal,
        )
    }
}
