package org.mesh.android.core

import android.content.ClipData
import android.content.Intent
import android.net.Uri
import androidx.core.content.IntentCompat
import org.mesh.ffi.MessageItem
import org.mesh.ffi.TransferStatus

/** Something to send to chats the user still has to pick, on the "Send to" screen. */
sealed interface ToSend {
    /** A copy: the people it goes to aren't told that it was forwarded, or from whom. */
    data class Forward(val message: MessageItem) : ToSend

    /** Handed over by another app's share button. */
    data class Shared(val text: String?, val files: List<Uri>) : ToSend
}

/** Text, or media that is on this phone. */
val MessageItem.canForward: Boolean
    get() {
        val file = media ?: return !isSystem && !text.isNullOrBlank()
        return outgoing || file.download == TransferStatus.DONE
    }

/** Files taken from one share: preparing them takes time and room. */
const val MAX_SHARED_FILES = 30

/**
 * Whether another app may have us send what this address points to. Any app
 * can name any address, and we would read it as ourselves: so no paths,
 * which could lead into our own storage, and nothing we provide ourselves.
 */
internal fun mayShare(scheme: String?, authority: String?, ownPackage: String): Boolean {
    if (!"content".equals(scheme, ignoreCase = true)) return false
    val host = authority?.substringAfterLast('@')?.lowercase().orEmpty() // "10@host" is another user's
    return host.isNotEmpty() && host != ownPackage && !host.startsWith("$ownPackage.")
}

/** What another app's share [intent] holds, reduced to what Mesh can send. */
fun sharedFrom(intent: Intent, ownPackage: String): ToSend.Shared? {
    val files = when (intent.action) {
        Intent.ACTION_SEND -> listOfNotNull(IntentCompat.getParcelableExtra(intent, Intent.EXTRA_STREAM, Uri::class.java))
        Intent.ACTION_SEND_MULTIPLE -> IntentCompat.getParcelableArrayListExtra(intent, Intent.EXTRA_STREAM, Uri::class.java).orEmpty()
        else -> return null
    }.filter { mayShare(it.scheme, it.authority, ownPackage) }.take(MAX_SHARED_FILES)
    val text = intent.getCharSequenceExtra(Intent.EXTRA_TEXT)?.toString()?.trim()?.ifEmpty { null }
    return if (files.isEmpty() && text == null) null else ToSend.Shared(text, files)
}

/** Put into our own intent: the files as clip data, so that permission to read them goes along. */
fun ToSend.Shared.into(intent: Intent) {
    text?.let { intent.putExtra(Intent.EXTRA_TEXT, it) }
    if (files.isNotEmpty()) {
        intent.clipData = ClipData.newRawUri(null, files.first()).apply { files.drop(1).forEach { addItem(ClipData.Item(it)) } }
        intent.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
    }
}

/** The reverse of [into]. */
fun sharedOut(intent: Intent): ToSend.Shared? {
    val clip = intent.clipData
    val files = if (clip == null) emptyList() else (0 until clip.itemCount).mapNotNull { clip.getItemAt(it).uri }
    val text = intent.getStringExtra(Intent.EXTRA_TEXT)
    return if (files.isEmpty() && text == null) null else ToSend.Shared(text, files)
}
