package org.mesh.android.core

import android.Manifest
import android.annotation.SuppressLint
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import android.os.SystemClock
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.app.RemoteInput
import androidx.core.content.ContextCompat
import org.mesh.android.MainActivity
import org.mesh.android.R

/**
 * Message and contact-request notifications (screen 14).
 *
 * With previews shown, each chat gets its own notification with the
 * sender's name and the last few lines; on the lock screen only "New
 * message" is visible until the phone is unlocked. With previews hidden,
 * there is a single notification that says how many messages arrived and
 * nothing else, so neither names nor text reach the system UI.
 */
class Notifier(private val context: Context, private val settings: AppSettings) {
    private val nm = NotificationManagerCompat.from(context)
    private val lines = HashMap<Long, ArrayDeque<Line>>()

    /** One line of a chat's notification, and the message it is about. */
    private class Line(val id: String?, val text: String)

    /** What it takes to show a chat's notification again without its last line. */
    private class Shown(val name: String, val canReply: Boolean, val at: Long = SystemClock.elapsedRealtime())

    private val shown = HashMap<Long, Shown>()

    /** When the user last answered on a chat's notification. */
    private val repliedAt = HashMap<Long, Long>()
    private var hiddenCount = 0

    /** Notifications are allowed (API 33+ asks at runtime). */
    fun allowed(): Boolean =
        nm.areNotificationsEnabled() && (
            Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU ||
                ContextCompat.checkSelfPermission(context, Manifest.permission.POST_NOTIFICATIONS) ==
                PackageManager.PERMISSION_GRANTED
            )

    /**
     * [canReply] adds "Reply" and "Mark as read". Not while the app lock is
     * on: they would let anyone holding the phone write as its owner.
     */
    @Synchronized
    fun message(contact: Long, name: String, preview: String, canReply: Boolean = false, id: String? = null) {
        if (!allowed()) return
        if (settings.hidePreviews.value) {
            hiddenCount++
            val text = context.resources.getQuantityString(R.plurals.new_messages, hiddenCount, hiddenCount)
            post(HIDDEN_ID, base(MESSAGES, null).setContentTitle(context.getString(R.string.app_name)).setContentText(text).setNumber(hiddenCount))
            return
        }
        show(contact, name, Line(id, preview), canReply)
    }

    /** The messages a chat's notification shows. */
    @Synchronized
    fun shownIn(contact: Long): List<String> {
        recall(contact)
        return lines[contact].orEmpty().mapNotNull { it.id }
    }

    /** The chats that have a notification with messages, also if it is from before Mesh was last closed. */
    @Synchronized
    fun chatsShown(): List<Long> = runCatching {
        context.getSystemService(NotificationManager::class.java).activeNotifications
            .filter { it.id.isChatId() && it.notification.extras.getStringArray(SHOWN_IDS) != null }
            .map { it.notification.extras.getLong(SHOWN_CHAT) }.filter { it != 0L }
    }.getOrDefault(emptyList())

    /**
     * A notification outlives the process that posted it, so what it shows
     * may have to come from Android: a message deleted later must go from it,
     * and a new one mustn't push the others out.
     */
    private fun recall(contact: Long) {
        if (contact in lines) return
        val old = runCatching { posted(contact) }.getOrNull()?.extras ?: return
        val ids = old.getStringArray(SHOWN_IDS) ?: return
        val texts = old.getStringArray(SHOWN_TEXTS) ?: return
        if (ids.isEmpty() || ids.size != texts.size) return
        lines[contact] = ArrayDeque(ids.zip(texts) { id, text -> Line(id.ifEmpty { null }, text) })
        shown[contact] = Shown(old.getString(SHOWN_NAME).orEmpty(), old.getBoolean(SHOWN_REPLY))
    }

    /** A chat's notification as Android has it; null if there is none, or the user swiped it away. */
    private fun posted(contact: Long): Notification? =
        context.getSystemService(NotificationManager::class.java).activeNotifications.firstOrNull { it.id == chatId(contact) }?.notification

    /** Message [id] was deleted, or its time was up: it must not stay readable here. */
    @Synchronized
    fun gone(contact: Long, id: String) = change(contact) { recent -> recent.filter { it.id != id } }

    /** Message [id] says something else now. */
    @Synchronized
    fun edited(contact: Long, id: String, text: String) =
        change(contact) { recent -> recent.map { if (it.id == id && it.text != text) Line(id, text) else it } }

    private fun change(contact: Long, to: (List<Line>) -> List<Line>) {
        val s = shown[contact] ?: return
        val old = lines[contact]?.toList() ?: return
        val left = to(old)
        if (left == old) return
        // Android lists a notification only a moment after it was posted.
        val dismissed = SystemClock.elapsedRealtime() - s.at > SETTLED_MS && runCatching { posted(contact) == null }.getOrDefault(false)
        if (left.isEmpty() || dismissed) {
            lines.remove(contact)
            shown.remove(contact)
            nm.cancel(chatId(contact))
        } else if (allowed() && !settings.hidePreviews.value) {
            lines[contact] = ArrayDeque(left)
            build(contact, s.name, s.canReply) { setSilent(true) }
        }
    }

    /**
     * The user answered from the notification. Android wants to see it
     * updated, or keeps it there; it goes away by itself soon after.
     */
    @Synchronized
    fun replied(contact: Long, name: String, text: String) {
        if (allowed() && !settings.hidePreviews.value) {
            show(contact, name, Line(null, context.getString(R.string.notify_you, text)), canReply = false) {
                setSilent(true).setTimeoutAfter(REPLIED_MS)
                extras.remove(SHOWN_IDS) // dealt with: the next message starts anew
            }
        } else {
            nm.cancel(chatId(contact))
        }
        lines.remove(contact)
        shown.remove(contact)
        repliedAt[contact] = SystemClock.elapsedRealtime()
    }

    /** What the user answered from the notification waits in the chat as a draft. */
    @Synchronized
    fun notSent(contact: Long, name: String) {
        if (!allowed()) return
        if (settings.hidePreviews.value) nm.cancel(chatId(contact))
        else show(contact, name, Line(null, context.getString(R.string.notify_not_sent)), canReply = false)
    }

    /** Add [line] to the chat's notification. */
    private fun show(contact: Long, name: String, line: Line, canReply: Boolean, more: NotificationCompat.Builder.() -> Unit = {}) {
        recall(contact)
        val recent = lines.getOrPut(contact) { ArrayDeque() }
        recent.addLast(line)
        while (recent.size > MAX_LINES) recent.removeFirst()
        shown[contact] = Shown(name, canReply)
        build(contact, name, canReply, more)
    }

    /** Post a chat's notification with the [lines] it has. */
    private fun build(contact: Long, name: String, canReply: Boolean, more: NotificationCompat.Builder.() -> Unit) {
        val recent = lines[contact].orEmpty()
        // Before Android 14 the timeout of an answered notification goes on
        // when it is updated, and would take a message that came meanwhile.
        val fading = repliedAt.remove(contact)?.let { SystemClock.elapsedRealtime() - it < 2 * REPLIED_MS } == true
        val style = NotificationCompat.InboxStyle()
        recent.forEach { style.addLine(it.text) }
        val public = base(MESSAGES, contact)
            .setContentTitle(context.getString(R.string.app_name))
            .setContentText(context.getString(R.string.notify_new_message))
            .build()
        post(
            chatId(contact),
            base(MESSAGES, contact)
                .setContentTitle(name)
                .setContentText(recent.lastOrNull()?.text)
                .setStyle(style)
                .setNumber(recent.size)
                .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
                .setPublicVersion(public)
                .addExtras(
                    Bundle().apply {
                        putStringArray(SHOWN_IDS, recent.map { it.id.orEmpty() }.toTypedArray())
                        putStringArray(SHOWN_TEXTS, recent.map { it.text }.toTypedArray())
                        putLong(SHOWN_CHAT, contact)
                        putString(SHOWN_NAME, name)
                        putBoolean(SHOWN_REPLY, canReply)
                    },
                )
                .apply { if (canReply) addAction(replyAction(contact)).addAction(readAction(contact)) }
                .apply { if (fading) setTimeoutAfter(KEPT_MS) }
                .apply(more),
        )
    }

    private fun replyAction(contact: Long): NotificationCompat.Action {
        val label = context.getString(R.string.notify_reply)
        // Mutable, since Android adds the text to it; the target is fixed.
        val mutable = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) PendingIntent.FLAG_MUTABLE else 0
        return NotificationCompat.Action.Builder(0, label, toReceiver(ReplyReceiver.REPLY, contact, mutable))
            .addRemoteInput(RemoteInput.Builder(ReplyReceiver.KEY_TEXT).setLabel(label).build())
            .setAllowGeneratedReplies(false) // or Android reads the messages to suggest some
            .setSemanticAction(NotificationCompat.Action.SEMANTIC_ACTION_REPLY)
            .setShowsUserInterface(false)
            .setAuthenticationRequired(true)
            .build()
    }

    private fun readAction(contact: Long): NotificationCompat.Action =
        NotificationCompat.Action.Builder(
            0, context.getString(R.string.notify_mark_read), toReceiver(ReplyReceiver.READ, contact, PendingIntent.FLAG_IMMUTABLE),
        )
            .setSemanticAction(NotificationCompat.Action.SEMANTIC_ACTION_MARK_AS_READ)
            .setShowsUserInterface(false)
            .setAuthenticationRequired(true)
            .build()

    private fun toReceiver(action: String, contact: Long, flags: Int): PendingIntent =
        PendingIntent.getBroadcast(
            context, contact.toInt(),
            Intent(context, ReplyReceiver::class.java).setAction(action).putExtra(ReplyReceiver.EXTRA_CHAT, contact),
            flags or PendingIntent.FLAG_UPDATE_CURRENT,
        )

    @Synchronized
    fun contactRequest(contact: Long, name: String) {
        if (!allowed()) return
        val b = base(REQUESTS, contact).setContentTitle(context.getString(R.string.notify_request_title))
        if (settings.hidePreviews.value) {
            b.setContentText(context.getString(R.string.notify_request_hidden))
        } else {
            b.setContentText(context.getString(R.string.notify_request_text, name))
                .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
        }
        post(REQUEST_ID_BASE + (contact % 100_000).toInt(), b)
    }

    /** Automatic backups keep failing. */
    fun backupFailed(why: String) {
        if (!allowed()) return
        post(
            BACKUP_ID,
            base(BACKUPS, null)
                .setContentTitle(context.getString(R.string.notify_backup_failed))
                .setContentText(why)
                .setStyle(NotificationCompat.BigTextStyle().bigText(why))
                .setCategory(NotificationCompat.CATEGORY_ERROR)
                .setPriority(NotificationCompat.PRIORITY_DEFAULT),
        )
    }

    /** They work again, or in another folder, or are off: no longer news. */
    fun backupFailureOver() = nm.cancel(BACKUP_ID)

    /**
     * "Always connected" is on, but Android stopped it and won't let us start
     * it again. Said once, until it was back: this is found out every 15
     * minutes, and whoever swiped it away knows.
     */
    fun connectionStopped() {
        if (settings.toldStopped || !allowed()) return
        settings.toldStopped = true
        val text = context.getString(R.string.notify_stopped_text)
        post(
            STOPPED_ID,
            base(PROBLEMS, null)
                .setContentTitle(context.getString(R.string.notify_stopped))
                .setContentText(text)
                .setStyle(NotificationCompat.BigTextStyle().bigText(text))
                .setCategory(NotificationCompat.CATEGORY_ERROR)
                .setPriority(NotificationCompat.PRIORITY_DEFAULT),
        )
    }

    /** It runs again. */
    fun connectionBack() {
        settings.toldStopped = false
        nm.cancel(STOPPED_ID)
    }

    /** The user is looking at this chat: its notification has done its job. */
    @Synchronized
    fun clear(contact: Long) {
        lines.remove(contact)
        shown.remove(contact)
        nm.cancel(chatId(contact))
        nm.cancel(REQUEST_ID_BASE + (contact % 100_000).toInt())
        if (hiddenCount > 0) {
            hiddenCount = 0
            nm.cancel(HIDDEN_ID)
        }
    }

    /** The app came to the front: the hidden summary is no longer news. */
    @Synchronized
    fun clearHidden() {
        hiddenCount = 0
        nm.cancel(HIDDEN_ID)
    }

    /**
     * Previews were just hidden (A9): take down every chat and request
     * notification that already shows a name or text. Read from the system,
     * not from [lines], which a process restart empties.
     */
    @Synchronized
    fun hideShown() {
        lines.clear()
        this.shown.clear()
        val shown = runCatching {
            context.getSystemService(NotificationManager::class.java).activeNotifications.map { it.id }
        }.getOrDefault(emptyList())
        shown.filter { it.isChatId() || it.isRequestId() }.forEach { nm.cancel(it) }
    }

    private fun chatId(contact: Long) = CHAT_ID_BASE + (contact % 100_000).toInt()

    // Groups use negative keys, so chat IDs sit on both sides of the base.
    private fun Int.isChatId() = this > CHAT_ID_BASE - 100_000 && this < CHAT_ID_BASE + 100_000
    private fun Int.isRequestId() = this > REQUEST_ID_BASE - 100_000 && this < REQUEST_ID_BASE + 100_000

    private fun base(channel: String, contact: Long?): NotificationCompat.Builder {
        // Through the non-exported alias: MainActivity trusts the chat extra only from it (A7).
        val intent = Intent().setComponent(ComponentName(context, MainActivity.OPEN_CHAT))
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP)
        if (contact != null) intent.putExtra(MainActivity.EXTRA_CONTACT, contact)
        val open = PendingIntent.getActivity(
            // One PendingIntent per chat: contacts positive, groups negative, none 0.
            context, (contact ?: 0L).toInt(), intent,
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        return NotificationCompat.Builder(context, channel)
            .setSmallIcon(R.drawable.ic_stat_mesh)
            .setContentIntent(open)
            .setAutoCancel(true)
            .setCategory(NotificationCompat.CATEGORY_MESSAGE)
            .setPriority(NotificationCompat.PRIORITY_HIGH)
    }

    @SuppressLint("MissingPermission") // checked in allowed()
    private fun post(id: Int, b: NotificationCompat.Builder) {
        runCatching { nm.notify(id, b.build()) }
    }

    companion object {
        const val MESSAGES = "messages"
        const val REQUESTS = "requests"
        const val CONNECTION = "connection"
        const val BACKUPS = "backups"
        const val PROBLEMS = "problems"
        private const val MAX_LINES = 6
        private const val REPLIED_MS = 4_000L
        private const val KEPT_MS = 30 * 24 * 60 * 60 * 1_000L
        private const val SETTLED_MS = 2_000L
        private const val SHOWN_CHAT = "org.mesh.android.CHAT"
        private const val SHOWN_IDS = "org.mesh.android.IDS"
        private const val SHOWN_TEXTS = "org.mesh.android.TEXTS"
        private const val SHOWN_NAME = "org.mesh.android.NAME"
        private const val SHOWN_REPLY = "org.mesh.android.CAN_REPLY"
        private const val HIDDEN_ID = 10
        private const val BACKUP_ID = 11
        private const val STOPPED_ID = 12
        private const val CHAT_ID_BASE = 1_000_000
        private const val REQUEST_ID_BASE = 2_000_000

        /** Create every channel the app posts to. Safe to call repeatedly. */
        fun createChannels(context: Context) {
            val nm = context.getSystemService(NotificationManager::class.java)
            nm.createNotificationChannels(
                listOf(
                    NotificationChannel(MESSAGES, context.getString(R.string.channel_messages), NotificationManager.IMPORTANCE_HIGH),
                    NotificationChannel(REQUESTS, context.getString(R.string.channel_requests), NotificationManager.IMPORTANCE_DEFAULT),
                    NotificationChannel(BACKUPS, context.getString(R.string.channel_backups), NotificationManager.IMPORTANCE_DEFAULT),
                    NotificationChannel(PROBLEMS, context.getString(R.string.channel_problems), NotificationManager.IMPORTANCE_DEFAULT),
                    NotificationChannel(CONNECTION, context.getString(R.string.service_channel), NotificationManager.IMPORTANCE_MIN),
                ),
            )
        }
    }
}
