package org.mesh.android.core

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import androidx.core.app.RemoteInput
import org.mesh.android.MeshApp

/** "Reply" and "Mark as read" on a chat's notification. Not exported: only our own notifications reach it. */
class ReplyReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val chat = intent.getLongExtra(EXTRA_CHAT, 0L)
        val reply = when (intent.action) {
            READ -> null
            REPLY -> RemoteInput.getResultsFromIntent(intent)?.getCharSequence(KEY_TEXT)?.toString()?.trim().orEmpty()
            else -> return
        }
        if (chat == 0L || reply?.isEmpty() == true) return
        val pending = goAsync()
        (context.applicationContext as MeshApp).whenStarted { repo ->
            if (repo == null) pending.finish() else repo.fromNotification(chat, reply) { pending.finish() }
        }
    }

    companion object {
        const val REPLY = "org.mesh.android.REPLY"
        const val READ = "org.mesh.android.READ"
        const val EXTRA_CHAT = "org.mesh.android.CHAT"
        const val KEY_TEXT = "text"
    }
}
