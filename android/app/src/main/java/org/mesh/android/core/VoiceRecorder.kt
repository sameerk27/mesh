package org.mesh.android.core

import android.content.Context
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.media.MediaRecorder
import android.os.Build
import android.os.SystemClock
import android.util.Log
import java.io.File
import java.util.UUID
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import org.mesh.ffi.MediaItem

/** What voice messages are sent as (§8.1): plain AAC frames, no container. */
const val VOICE_MIME = "audio/aac"

/** A voice message, rather than a sound file: files carry a name. */
val MediaItem.isVoice get() = mime == VOICE_MIME && fileName == null

/**
 * A voice message that is being recorded ([durationMs] null), or waits to be
 * sent. [startedAt] is [SystemClock.elapsedRealtime].
 */
data class VoiceNote(val file: File, val startedAt: Long, val durationMs: Long? = null)

/**
 * Records voice messages (§8.1), one at a time and at most one waiting per
 * chat. They outlive the chat's screen, not the process: the files are
 * plaintext in the app's cache, and [MediaPrep.cleanUp] removes what a crash
 * left. UI thread only, except [giveBack].
 */
class VoiceRecorder(private val context: Context) {
    private val _notes = MutableStateFlow<Map<Long, VoiceNote>>(emptyMap())
    /** By chat key ([groupKey] for groups). */
    val notes: StateFlow<Map<Long, VoiceNote>> = _notes.asStateFlow()

    private var active: Pair<Long, MediaRecorder>? = null
    private val audio = context.getSystemService(AudioManager::class.java)
    /** Music stops while we record. */
    private val focus = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN_TRANSIENT_EXCLUSIVE).build()

    /** Needs the microphone permission. Does nothing if a recording for [chat] still waits. */
    fun start(chat: Long) {
        finish()
        if (chat in _notes.value) return
        val file = File(MediaPrep.outDir(context), "${UUID.randomUUID()}.aac")
        @Suppress("DEPRECATION") // the only one before Android 12
        val recorder = if (Build.VERSION.SDK_INT >= 31) MediaRecorder(context) else MediaRecorder()
        try {
            recorder.setAudioSource(MediaRecorder.AudioSource.MIC)
            // An MP4 file would carry the time and the Android version.
            recorder.setOutputFormat(MediaRecorder.OutputFormat.AAC_ADTS)
            recorder.setAudioEncoder(MediaRecorder.AudioEncoder.AAC)
            recorder.setAudioChannels(1)
            recorder.setAudioSamplingRate(44_100)
            recorder.setAudioEncodingBitRate(32_000)
            recorder.setMaxDuration(MAX_MS.toInt())
            recorder.setOnInfoListener { r, what, _ ->
                if (what == MediaRecorder.MEDIA_RECORDER_INFO_MAX_DURATION_REACHED && active?.second === r) finish()
            }
            recorder.setOutputFile(file.absolutePath)
            recorder.prepare()
            audio.requestAudioFocus(focus)
            recorder.start()
        } catch (e: Exception) {
            Log.w(TAG, "could not record", e)
            recorder.release()
            audio.abandonAudioFocusRequest(focus)
            file.delete()
            throw IllegalStateException("Couldn't start recording. Another app may be using the microphone.", e)
        }
        active = chat to recorder
        _notes.update { it + (chat to VoiceNote(file, SystemClock.elapsedRealtime())) }
    }

    /** Stop recording and keep what there is, waiting to be sent. */
    fun finish() {
        val (chat, recorder) = active ?: return
        active = null
        // It throws if it recorded nothing, or stopped by itself at the limit.
        runCatching { recorder.stop() }.onFailure { Log.i(TAG, "recorder stopped early", it) }
        recorder.release()
        audio.abandonAudioFocusRequest(focus)
        val note = _notes.value[chat] ?: return
        val ms = (SystemClock.elapsedRealtime() - note.startedAt).coerceAtMost(MAX_MS)
        if (ms < MIN_MS || note.file.length() == 0L) discard(chat)
        else _notes.update { it + (chat to note.copy(durationMs = ms)) }
    }

    /** Delete the recording for [chat], also while it is being made. */
    fun discard(chat: Long) {
        val note = _notes.value[chat]
        _notes.update { it - chat }
        if (active?.first == chat) finish()
        note?.file?.delete()
    }

    /** The finished recording for [chat], to send; the caller deletes its file. */
    fun take(chat: Long): VoiceNote? {
        if (active?.first == chat) finish()
        val note = _notes.value[chat] ?: return null
        _notes.update { it - chat }
        return note
    }

    /** Sending [note] failed: let it wait again, unless a newer one does. */
    fun giveBack(chat: Long, note: VoiceNote) {
        _notes.update { if (chat in it) it else it + (chat to note) }
        if (_notes.value[chat]?.file != note.file) note.file.delete()
    }

    companion object {
        private const val TAG = "Mesh"
        /** Under this it was a slip of the finger. */
        private const val MIN_MS = 700L
        /** About 2.5 MB. */
        const val MAX_MS = 10 * 60_000L
    }
}
