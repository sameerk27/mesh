package org.mesh.android.ui.screens

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.net.Uri
import android.os.SystemClock
import androidx.activity.compose.LocalActivity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.annotation.OptIn
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.Send
import androidx.compose.material.icons.filled.Download
import androidx.compose.material.icons.filled.Mic
import androidx.compose.material.icons.filled.Pause
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.outlined.Delete
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.semantics.ProgressBarRangeInfo
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.progressBarRangeInfo
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.setProgress
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.content.ContextCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.media3.common.AudioAttributes
import androidx.media3.common.C
import androidx.media3.common.MediaItem as PlayerItem
import androidx.media3.common.PlaybackException
import androidx.media3.common.Player
import androidx.media3.common.util.UnstableApi
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.source.DefaultMediaSourceFactory
import androidx.media3.extractor.DefaultExtractorsFactory
import java.io.File
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import org.mesh.android.core.MeshRepository
import org.mesh.android.core.TransferProgress
import org.mesh.android.core.VOICE_MIME
import org.mesh.android.core.VoiceNote
import org.mesh.android.core.userMessage
import org.mesh.android.ui.ChatWindow
import org.mesh.android.ui.theme.Mesh
import org.mesh.ffi.MessageItem
import org.mesh.ffi.TransferStatus

/**
 * Plays the voice messages of one chat, one at a time, from a decrypted copy
 * that is deleted when it stops (§9). Main thread only; get it from
 * [rememberVoicePlayer], which stops it in time.
 */
class VoicePlayer(
    private val context: Context,
    private val repo: MeshRepository,
    private val scope: CoroutineScope,
    private val onError: (String) -> Unit,
) {
    /** The message that is playing or paused. */
    var current by mutableStateOf<String?>(null)
        private set
    var playing by mutableStateOf(false)
        private set
    var positionMs by mutableLongStateOf(0L)
        private set
    var speed by mutableFloatStateOf(1f)
        private set

    private var player: ExoPlayer? = null
    private var opening: Job? = null

    /** Play message [id], or pause it if it plays. */
    fun toggle(id: String) {
        repo.voice.finish() // or we'd record what we play
        if (id == current) {
            player?.let { if (it.playWhenReady) it.pause() else it.play() }
            return
        }
        stop()
        current = id
        opening = scope.launch {
            try {
                player = open(repo.openMedia(id, extensionFor(VOICE_MIME)))
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                stop()
                onError(e.userMessage())
            }
        }
    }

    fun pause() {
        player?.pause()
    }

    fun seek(ms: Long) {
        player?.seekTo(ms)
        positionMs = ms
    }

    fun changeSpeed() {
        speed = when (speed) {
            1f -> 1.5f
            1.5f -> 2f
            else -> 1f
        }
        player?.setPlaybackSpeed(speed)
    }

    fun stop() {
        opening?.cancel()
        opening = null
        player?.release()
        player = null
        current?.let { repo.closeMedia(it, extensionFor(VOICE_MIME)) }
        current = null
        playing = false
        positionMs = 0
    }

    internal fun tick() {
        player?.let { positionMs = it.currentPosition }
    }

    @OptIn(UnstableApi::class)
    private fun open(file: File): ExoPlayer {
        // Bare AAC has no index: positions are worked out from its bit rate.
        val sources = DefaultMediaSourceFactory(context, DefaultExtractorsFactory().setConstantBitrateSeekingEnabled(true))
        return ExoPlayer.Builder(context, sources)
            .setAudioAttributes(
                AudioAttributes.Builder().setUsage(C.USAGE_MEDIA).setContentType(C.AUDIO_CONTENT_TYPE_SPEECH).build(),
                /* handleAudioFocus = */ true,
            )
            .setHandleAudioBecomingNoisy(true)
            .build().apply {
                addListener(object : Player.Listener {
                    override fun onPlayWhenReadyChanged(playWhenReady: Boolean, reason: Int) {
                        playing = playWhenReady
                    }

                    override fun onPlaybackStateChanged(playbackState: Int) {
                        // Ours, not the player's: it also deletes the decrypted copy.
                        if (playbackState == Player.STATE_ENDED) this@VoicePlayer.stop()
                    }

                    override fun onPlayerError(error: PlaybackException) {
                        this@VoicePlayer.stop()
                        onError("Couldn't play this voice message.")
                    }
                })
                setMediaItem(PlayerItem.fromUri(Uri.fromFile(file)))
                setPlaybackSpeed(speed)
                prepare()
                play()
            }
    }
}

/**
 * The [VoicePlayer] of a chat's screen. Like a video, a voice message stops
 * when Mesh leaves the screen or the app lock covers it (A2), and so does a
 * recording for [chat], which then waits to be sent. Turning the phone ends
 * the playing, not the recording. The screen stays on meanwhile, or its
 * timeout would end both.
 */
@Composable
fun rememberVoicePlayer(repo: MeshRepository, chat: Long, onError: (String) -> Unit): VoicePlayer {
    val context = LocalContext.current.applicationContext
    val scope = rememberCoroutineScope()
    val report by rememberUpdatedState(onError)
    val player = remember(chat) { VoicePlayer(context, repo, scope) { report(it) } }
    val activity = LocalActivity.current
    fun finishRecording() {
        if (activity?.isChangingConfigurations != true) repo.voice.finish()
    }
    DisposableEffect(player) {
        onDispose {
            player.stop()
            finishRecording()
        }
    }
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    DisposableEffect(player, lifecycle) {
        val observer = LifecycleEventObserver { _, event ->
            if (event == Lifecycle.Event.ON_STOP) {
                player.pause()
                finishRecording()
            }
        }
        lifecycle.addObserver(observer)
        onDispose { lifecycle.removeObserver(observer) }
    }
    val locked by repo.lock.locked.collectAsState()
    LaunchedEffect(player, locked) { if (locked) player.pause() }
    LaunchedEffect(player, player.playing) {
        while (player.playing) {
            player.tick()
            delay(100)
        }
    }
    val note = repo.voice.notes.collectAsState().value[chat]
    val busy = player.playing || (note != null && note.durationMs == null)
    val view = LocalView.current
    DisposableEffect(view, busy) {
        view.keepScreenOn = busy
        onDispose { view.keepScreenOn = false }
    }
    return player
}

/** Stop once the message that plays is gone from [window]: deleted, or its time was up. */
@Composable
internal fun StopWhenGone(player: VoicePlayer, window: ChatWindow) {
    val list = window.messages
    LaunchedEffect(player, list) {
        val id = player.current
        if (id != null && list.none { it.id == id && it.media != null }) player.stop()
    }
}

/** Stands where Send does while nothing is typed. */
@Composable
fun MicButton(repo: MeshRepository, chat: Long, player: VoicePlayer, onError: (String) -> Unit) {
    val context = LocalContext.current
    val focus = LocalFocusManager.current
    fun record() {
        player.stop()
        runCatching { repo.voice.start(chat) }.onFailure { onError(it.userMessage()) }
    }
    val ask = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        if (granted) record() else onError("To record a voice message, allow Mesh to use the microphone in Android's settings.")
    }
    IconButton(
        onClick = {
            // Off the text box: or Android brings the keyboard back over the
            // recording once its question about the microphone is answered.
            focus.clearFocus()
            if (ContextCompat.checkSelfPermission(context, Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED) record()
            else ask.launch(Manifest.permission.RECORD_AUDIO)
        },
        modifier = Modifier.size(44.dp).clip(CircleShape).background(Mesh.Teal),
    ) { Icon(Icons.Filled.Mic, contentDescription = "Record a voice message", tint = Color.White, modifier = Modifier.size(22.dp)) }
}

/** Replaces the input row while [note] is recorded, and until it is sent or deleted. */
@Composable
fun VoiceBar(note: VoiceNote, onDiscard: () -> Unit, onSend: () -> Unit) {
    val elapsed by produceState(note.durationMs ?: 0L, note) {
        value = note.durationMs ?: 0L
        while (note.durationMs == null) {
            value = SystemClock.elapsedRealtime() - note.startedAt
            delay(200)
        }
    }
    Row(
        Modifier.fillMaxWidth().background(Mesh.Surface).navigationBarsPadding().padding(10.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        IconButton(onClick = onDiscard) { Icon(Icons.Outlined.Delete, contentDescription = "Delete the recording", tint = Mesh.Red) }
        if (note.durationMs == null) Box(Modifier.size(10.dp).clip(CircleShape).background(Mesh.Red))
        Text(
            if (note.durationMs == null) "Recording  ${durationLabel(elapsed)}" else "Voice message  ${durationLabel(elapsed)} · not sent",
            fontSize = 15.sp, color = Mesh.Ink, modifier = Modifier.weight(1f),
        )
        IconButton(onClick = onSend, modifier = Modifier.size(44.dp).clip(CircleShape).background(Mesh.Teal)) {
            Icon(Icons.AutoMirrored.Filled.Send, contentDescription = "Send the voice message", tint = Color.White, modifier = Modifier.size(20.dp))
        }
    }
}

/** A voice message in a bubble: play or pause, where it is, and how fast. */
@Composable
internal fun VoiceContent(m: MessageItem, player: VoicePlayer, progress: TransferProgress?, fg: Color, onHold: (() -> Unit)?, onDownload: () -> Unit) {
    val media = m.media ?: return
    val size = media.size.toLong()
    val have = progress?.done ?: media.haveBytes.toLong()
    val state = if (m.outgoing) TransferStatus.DONE else media.download
    val total = media.durationMs.toLong()
    val current = player.current == m.id
    val position = if (current) player.positionMs else 0L
    val click = when (state) {
        TransferStatus.DONE -> ({ player.toggle(m.id) })
        TransferStatus.IDLE, TransferStatus.FAILED -> onDownload
        TransferStatus.PENDING -> ({})
    }
    Row(
        Modifier.width(240.dp).padding(vertical = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Box(Modifier.size(42.dp).clip(CircleShape).background(Mesh.TealTint).tapOrHold(onHold, onClick = click), contentAlignment = Alignment.Center) {
            when (state) {
                TransferStatus.PENDING -> CircularProgressIndicator(
                    progress = { if (size == 0L) 0f else (have.toFloat() / size).coerceIn(0f, 1f) },
                    color = Mesh.Teal, modifier = Modifier.size(28.dp), strokeWidth = 3.dp,
                )
                TransferStatus.IDLE -> Icon(Icons.Filled.Download, contentDescription = "Download voice message", tint = Mesh.TealDark)
                TransferStatus.FAILED -> Icon(Icons.Filled.Refresh, contentDescription = "Retry download", tint = Mesh.Red)
                TransferStatus.DONE ->
                    if (current && player.playing) Icon(Icons.Filled.Pause, contentDescription = "Pause voice message", tint = Mesh.TealDark)
                    else Icon(Icons.Filled.PlayArrow, contentDescription = "Play voice message", tint = Mesh.TealDark)
            }
        }
        Column(Modifier.weight(1f)) {
            SeekBar(
                if (total > 0) (position.toFloat() / total).coerceIn(0f, 1f) else 0f,
                enabled = current && total > 0, color = fg,
            ) { player.seek((it * total).toLong()) }
            Row(verticalAlignment = Alignment.CenterVertically) {
                val moving = if (m.outgoing) media.upload == TransferStatus.PENDING || media.upload == TransferStatus.FAILED else state != TransferStatus.DONE
                Text(
                    when {
                        current -> "${durationLabel(position)} / ${durationLabel(total)}"
                        moving -> "${durationLabel(total)} · ${statusLine(m, media, have)}"
                        else -> durationLabel(total)
                    },
                    color = fg.copy(alpha = 0.75f), fontSize = 12.sp, modifier = Modifier.weight(1f),
                )
                if (current) {
                    Text(
                        if (player.speed == 1.5f) "1.5×" else "${player.speed.toInt()}×",
                        color = fg, fontSize = 12.sp, fontWeight = FontWeight.SemiBold,
                        modifier = Modifier.clip(RoundedCornerShape(8.dp)).clickable(onClickLabel = "Change speed") { player.changeSpeed() }
                            .padding(horizontal = 8.dp, vertical = 4.dp),
                    )
                }
            }
        }
    }
}

/** [fraction] of a line, which a tap or a drag changes. Material's slider is too tall for a bubble. */
@Composable
private fun SeekBar(fraction: Float, enabled: Boolean, color: Color, onSeek: (Float) -> Unit) {
    val seek by rememberUpdatedState(onSeek)
    Canvas(
        Modifier.fillMaxWidth().height(24.dp)
            .semantics {
                contentDescription = "Position"
                progressBarRangeInfo = ProgressBarRangeInfo(fraction, 0f..1f)
                if (enabled) setProgress { seek(it.coerceIn(0f, 1f)); true }
            }
            .pointerInput(enabled) {
                if (enabled) detectTapGestures { seek((it.x / size.width).coerceIn(0f, 1f)) }
            }
            .pointerInput(enabled) {
                if (enabled) detectHorizontalDragGestures { change, _ ->
                    change.consume()
                    seek((change.position.x / size.width).coerceIn(0f, 1f))
                }
            },
    ) {
        val r = 6.dp.toPx()
        val y = size.height / 2
        val from = r
        val to = size.width - r
        val at = from + (to - from) * fraction
        drawLine(color.copy(alpha = 0.3f), Offset(from, y), Offset(to, y), 3.dp.toPx(), StrokeCap.Round)
        drawLine(color, Offset(from, y), Offset(at, y), 3.dp.toPx(), StrokeCap.Round)
        drawCircle(color, r, Offset(at, y))
    }
}
