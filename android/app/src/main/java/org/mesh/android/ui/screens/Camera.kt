package org.mesh.android.ui.screens

import android.Manifest
import android.content.pm.PackageManager
import android.net.Uri
import android.view.OrientationEventListener
import android.view.Surface
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.camera.core.CameraSelector
import androidx.camera.core.ImageCapture
import androidx.camera.core.ImageCaptureException
import androidx.camera.core.Preview
import androidx.camera.lifecycle.ProcessCameraProvider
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
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.shape.CircleShape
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
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.core.content.ContextCompat
import androidx.lifecycle.compose.LocalLifecycleOwner
import java.util.concurrent.atomic.AtomicBoolean
import org.mesh.android.core.MediaPrep
import org.mesh.android.ui.theme.Mesh

/**
 * Take a photo without leaving Mesh. Neither the gallery nor another app
 * gets to see it: [onTaken] gets a file of ours, which goes once the photo
 * is sent or dropped ([MediaPrep.discard]).
 */
@Composable
internal fun CameraDialog(onTaken: (Uri) -> Unit, onDismiss: () -> Unit) {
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

@Composable
private fun CameraContent(onTaken: (Uri) -> Unit, onClose: () -> Unit) {
    val context = LocalContext.current
    val owner = LocalLifecycleOwner.current
    val taken by rememberUpdatedState(onTaken)
    var granted by remember {
        mutableStateOf(ContextCompat.checkSelfPermission(context, Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED)
    }
    val ask = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted = it }
    LaunchedEffect(Unit) { if (!granted) ask.launch(Manifest.permission.CAMERA) }
    var front by rememberSaveable { mutableStateOf(false) }
    var flash by rememberSaveable { mutableStateOf(false) }
    var busy by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<String?>(null) }
    val view = remember { PreviewView(context) }
    val capture = remember { ImageCapture.Builder().build() }
    // Which way is up, also if the screen doesn't turn with the phone.
    DisposableEffect(capture) {
        val listener = object : OrientationEventListener(context) {
            override fun onOrientationChanged(orientation: Int) {
                surfaceRotation(orientation)?.let { if (capture.targetRotation != it) capture.targetRotation = it }
            }
        }
        listener.enable()
        onDispose { listener.disable() }
    }
    // A photo can still arrive after the user closed the camera.
    val closed = remember { AtomicBoolean(false) }
    DisposableEffect(Unit) { onDispose { closed.set(true) } }

    if (granted) {
        DisposableEffect(owner, front) {
            val future = ProcessCameraProvider.getInstance(context)
            val gone = AtomicBoolean(false)
            future.addListener({
                if (!gone.get()) {
                    val opened = runCatching {
                        val provider = future.get()
                        val preview = Preview.Builder().build().also { it.setSurfaceProvider(view.surfaceProvider) }
                        provider.unbindAll()
                        val which = if (front) CameraSelector.DEFAULT_FRONT_CAMERA else CameraSelector.DEFAULT_BACK_CAMERA
                        provider.bindToLifecycle(owner, which, preview, capture)
                    }
                    error = if (opened.isSuccess) null else "This camera can't be opened."
                }
            }, ContextCompat.getMainExecutor(context))
            onDispose {
                gone.set(true)
                if (future.isDone) runCatching { future.get().unbindAll() }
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
                    if (closed.get()) file.delete() else taken(Uri.fromFile(file))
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
            "Mesh needs the camera to take a photo. You can allow it in Android's settings for Mesh.",
            color = Color.White, textAlign = TextAlign.Center, modifier = Modifier.align(Alignment.Center).padding(32.dp),
        )
        IconButton(onClick = onClose, modifier = Modifier.statusBarsPadding().padding(4.dp)) {
            Icon(Icons.Filled.Close, contentDescription = "Close the camera", tint = Color.White)
        }
        Column(
            Modifier.align(Alignment.BottomCenter).fillMaxWidth().background(Color.Black.copy(alpha = 0.35f)).navigationBarsPadding().padding(vertical = 20.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            error?.let { Text(it, color = Color.White, fontSize = 14.sp, textAlign = TextAlign.Center, modifier = Modifier.padding(horizontal = 24.dp)) }
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceEvenly, verticalAlignment = Alignment.CenterVertically) {
                IconButton(onClick = { flash = !flash }, enabled = granted) {
                    Icon(
                        if (flash) Icons.Outlined.FlashOn else Icons.Outlined.FlashOff,
                        contentDescription = if (flash) "Turn the flash off" else "Turn the flash on", tint = Color.White,
                    )
                }
                Box(
                    Modifier.size(72.dp).border(4.dp, Color.White, CircleShape).padding(8.dp).clip(CircleShape)
                        .background(if (granted) Color.White else Color.White.copy(alpha = 0.3f))
                        .clickable(enabled = granted && !busy, onClickLabel = "Take the photo", role = Role.Button) { take() },
                    contentAlignment = Alignment.Center,
                ) { if (busy) CircularProgressIndicator(color = Mesh.Teal, strokeWidth = 3.dp, modifier = Modifier.size(28.dp)) }
                IconButton(onClick = { front = !front }, enabled = granted && !busy) {
                    Icon(Icons.Outlined.Cameraswitch, contentDescription = "Switch the camera", tint = Color.White)
                }
            }
        }
    }
}
