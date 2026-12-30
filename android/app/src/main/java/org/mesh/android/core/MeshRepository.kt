package org.mesh.android.core

import android.content.Context
import android.net.Uri
import android.net.wifi.WifiManager
import android.os.SystemClock
import android.util.Log
import java.io.File
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong
import kotlin.coroutines.cancellation.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import org.mesh.ffi.ConnectionInfo
import org.mesh.ffi.EventListener
import org.mesh.ffi.LocalNode
import org.mesh.ffi.NodeMode
import org.mesh.ffi.Mention
import org.mesh.ffi.MeshClient
import org.mesh.ffi.MeshException
import org.mesh.ffi.MessageItem
import org.mesh.ffi.MessageStatus
import org.mesh.ffi.MyIdentity
import org.mesh.ffi.OutgoingMedia
import org.mesh.ffi.TransferStatus

/** Bytes moved so far for one media message. */
data class TransferProgress(val done: Long, val total: Long) {
    val fraction: Float get() = if (total <= 0) 1f else (done.toFloat() / total).coerceIn(0f, 1f)
}

/** What kind of network the phone is on, for the connection strip. */
enum class NetKind { NONE, WIFI, MOBILE, OTHER }

/**
 * The app's one [MeshClient] plus observable state for the UI. Screens read
 * through [io] and reload whenever [version] changes (any core event).
 */
class MeshRepository(context: Context) : EventListener {
    val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
    private val app: Context = context.applicationContext

    // Declared before `client`: the core may call back as soon as it opens.
    private val _version = MutableStateFlow(0L)
    /** Bumped on every message, status change, request or resync. */
    val version: StateFlow<Long> = _version.asStateFlow()

    private val _me = MutableStateFlow<MyIdentity?>(null)

    private val _drafts = MutableStateFlow<Map<Long, String>>(emptyMap())
    /** Text typed and not sent, by chat key ([groupKey] for groups). */
    val drafts: StateFlow<Map<Long, String>> = _drafts.asStateFlow()

    private val _mutedContacts = MutableStateFlow<Set<Long>>(emptySet())
    /** Contacts whose messages don't notify; a group carries its own flag. */
    val mutedContacts: StateFlow<Set<Long>> = _mutedContacts.asStateFlow()

    private val _pinned = MutableStateFlow<List<Long>>(emptyList())
    /** Chats kept at the top of the list, by chat key; the last one pinned first. */
    val pinned: StateFlow<List<Long>> = _pinned.asStateFlow()

    private val _archived = MutableStateFlow<Set<Long>>(emptySet())
    /** Chats put away, by chat key. */
    val archived: StateFlow<Set<Long>> = _archived.asStateFlow()

    private val _photos = MutableStateFlow<Map<Long, Int>>(emptyMap())
    private val photoSeq = AtomicInteger()
    /** Contacts who have a photo (0 is us), each with a number that is another one once the photo is. */
    val photos: StateFlow<Map<Long, Int>> = _photos.asStateFlow()

    private val _uiVisible = MutableStateFlow(false)
    /** Some screen of the app is visible (set by [org.mesh.android.MeshApp]). */
    var uiVisible: Boolean
        get() = _uiVisible.value
        set(v) { _uiVisible.value = v }

    private val _noticeVisible = MutableStateFlow(false)
    /** The notification about the connection can be seen (set by [MeshService]). */
    var noticeVisible: Boolean
        get() = _noticeVisible.value
        set(v) { _noticeVisible.value = v }

    // Also before `client`: callbacks use them, and if one of these threw
    // after the core opened, nothing would close it before a start-up retry
    // opened a second core on the same database.
    /** Auto-download rules (screen 6). */
    val mediaRules = MediaRulesStore(context)

    /** Wake-up and notification settings (screens 13, 14). */
    val settings = AppSettings(context)
    val notifier = Notifier(context, settings)

    /** Voice messages being recorded or not sent yet. */
    val voice = VoiceRecorder(context)

    /** App lock (screen 14). */
    val lock = AppLock(context)

    /** Keeps the core online while something needs it (§7.5 tiers). */
    private val presence = Presence(scope, networking(), onUp = { wentOnline() }, onDown = { wentOffline() })
    private val wakeSeq = AtomicLong()

    init {
        MediaPrep.cleanUp(context)
        sweepPlaintext(context)
    }

    val client: MeshClient = DbKey.load(context).let { key ->
        try {
            MeshClient.open(File(context.noBackupFilesDir, DbKey.DATABASE).absolutePath, key, this)
        } finally {
            // The bindings copied it into Rust; don't leave it on the heap (R15).
            key.fill(0)
        }
    }.also { c ->
        c.setTorDialing(settings.torDialing.value)
        _me.value = runCatching { c.me() }.getOrNull()
        loadChatState(c)
    }

    init {
        // Messages whose time was up while Mesh was closed.
        notifier.chatsShown().forEach { followShown(it) }
    }

    val me: StateFlow<MyIdentity?> = _me.asStateFlow()

    private val _connection = MutableStateFlow<ConnectionInfo?>(null)
    val connection: StateFlow<ConnectionInfo?> = _connection.asStateFlow()

    private val _net = MutableStateFlow(NetKind.NONE)
    val net: StateFlow<NetKind> = _net.asStateFlow()

    private var poller: Job? = null


    /** The conversation on screen, if any: no notifications for it. */
    @Volatile private var openChat: Long? = null

    private val _pendingChat = MutableStateFlow<Long?>(null)
    /** A notification was tapped: open this chat, then [chatShown]. */
    val pendingChat: StateFlow<Long?> = _pendingChat.asStateFlow()

    /** Held while online. Without it many phones drop the multicast that finds contacts on the same Wi-Fi. */
    private val multicast by lazy {
        app.getSystemService(WifiManager::class.java)?.createMulticastLock("mesh:mdns")?.apply { setReferenceCounted(false) }
    }

    private val _transfers = MutableStateFlow<Map<String, TransferProgress>>(emptyMap())
    /** Live progress of media transfers, by message ID. */
    val transfers: StateFlow<Map<String, TransferProgress>> = _transfers.asStateFlow()

    @Volatile private var lastTransferRefresh = 0L

    fun refresh() = _version.update { it + 1 }

    private val _preparing = MutableStateFlow<Map<Long, MediaKind>>(emptyMap())
    /** Media being prepared and sent, by chat key ([groupKey] for groups). */
    val preparing: StateFlow<Map<Long, MediaKind>> = _preparing.asStateFlow()

    private val _sendErrors = MutableStateFlow<Map<Long, String>>(emptyMap())
    /** A send failed, by chat key; the chat shows it, then [sendErrorShown]. */
    val sendErrors: StateFlow<Map<Long, String>> = _sendErrors.asStateFlow()

    /**
     * Prepare and send [items] to a chat (a contact, or [groupKey] for a
     * group) in the app's scope, not the screen's: converting a video takes
     * a while, and leaving the chat must not cancel a send the user confirmed.
     */
    fun sendMediaInBackground(
        chat: Long,
        items: List<Pair<Uri, MediaKind>>,
        original: Boolean,
        replyTo: String?,
        caption: String?,
        picked: List<Mention> = emptyList(),
    ) {
        _sendErrors.update { it - chat }
        scope.launch {
            // Before anything is converted: somebody may have another name by then.
            val mentions = if (caption == null) emptyList() else runCatching { io { meant(chat, caption, picked) } }.getOrDefault(emptyList())
            items.forEachIndexed { i, (uri, kind) ->
                // Only the first answers the message, or each would quote it.
                // The caption goes under the last, so that it stands below them all.
                sendMediaTo(listOf(chat), kind, replyTo.takeIf { i == 0 }, caption.takeIf { i == items.lastIndex }, mentions) {
                    try {
                        MediaPrep.prepare(app, uri, kind, original)
                    } finally {
                        MediaPrep.discard(app, uri)
                    }
                }
            }
        }
    }

    /**
     * Prepare one photo, video or file, and send it to each of [chats]; one
     * that can't get it says so, and has the [caption] as its draft.
     */
    private suspend fun sendMediaTo(
        chats: List<Long>,
        kind: MediaKind,
        replyTo: String?,
        caption: String?,
        mentions: List<Mention> = emptyList(),
        prepare: suspend () -> PreparedMedia,
    ) {
        fun failed(chat: Long, e: Exception) {
            Log.w(TAG, "media send failed", e)
            if (caption != null) setDraft(chat, restoredDraft(caption, _drafts.value[chat].orEmpty()))
            _sendErrors.update { it + (chat to e.userMessage()) }
        }
        _preparing.update { it + chats.associateWith { kind } }
        try {
            val p = prepare()
            try {
                for (chat in chats) {
                    try {
                        sendPrepared(chat, p, replyTo, caption, mentions)
                    } catch (e: CancellationException) {
                        throw e
                    } catch (e: Exception) {
                        failed(chat, e)
                    }
                }
            } finally {
                p.file.delete()
            }
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            chats.forEach { failed(it, e) }
        } finally {
            _preparing.update { it - chats.toSet() }
        }
    }

    private val _toSend = MutableStateFlow<ToSend?>(null)
    /** Waits for the user to pick chats: the "Send to" screen is open for it, then [sendDone]. */
    val toSend: StateFlow<ToSend?> = _toSend.asStateFlow()

    fun pickChatsFor(item: ToSend) {
        _toSend.value = item
    }

    fun sendDone() {
        _toSend.value = null
    }

    /** Send [item] to each of [chats] (contacts, or [groupKey] for groups), in the app's scope. */
    fun sendToChats(item: ToSend, chats: List<Long>) {
        _sendErrors.update { it - chats.toSet() }
        fun text(text: String) = chats.forEach { sendTextInBackground(it, text, null, picked = null) {} }
        when (item) {
            is ToSend.Forward -> {
                val media = item.message.media
                if (media == null) text(item.message.text.orEmpty())
                else scope.launch {
                    sendMediaTo(chats, MediaPrep.kindOf(media.mime), null, media.caption) { forwarded(item.message.id, media) }
                }
            }
            is ToSend.Shared -> scope.launch {
                // Words shared with one photo belong to it. Others go first:
                // sending a text clears what the chat says went wrong.
                val caption = item.text.takeIf { item.files.size == 1 }
                if (caption == null) item.text?.let { text(it) }
                for (uri in item.files) {
                    val kind = withContext(Dispatchers.IO) { runCatching { MediaPrep.kindOf(app, uri) }.getOrDefault(MediaKind.FILE) }
                    sendMediaTo(chats, kind, null, caption) { MediaPrep.prepare(app, uri, kind, original = false) }
                }
            }
        }
    }

    /** A decrypted copy of a message's media, as it was: it is encrypted anew, with another key, for each chat. */
    private suspend fun forwarded(id: String, media: org.mesh.ffi.MediaItem): PreparedMedia {
        val file = File(MediaPrep.outDir(app), UUID.randomUUID().toString())
        try {
            io { exportMedia(id, file.absolutePath) }
            val preview = if (media.hasThumbnail) io { thumbnail(id) } else ByteArray(0)
            return PreparedMedia(file, media.mime, media.width.toInt(), media.height.toInt(), media.durationMs.toInt(), preview, media.fileName)
        } catch (e: Exception) {
            file.delete()
            throw e
        }
    }

    /** Send what was recorded for [chat], also in the app's scope. If that fails, it waits in the chat again. */
    fun sendVoiceInBackground(chat: Long, replyTo: String?) {
        val note = voice.take(chat) ?: return
        _sendErrors.update { it - chat }
        scope.launch {
            try {
                sendPrepared(chat, PreparedMedia(note.file, VOICE_MIME, 0, 0, (note.durationMs ?: 0L).toInt(), ByteArray(0)), replyTo, null)
                note.file.delete()
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                Log.w(TAG, "voice send failed", e)
                voice.giveBack(chat, note)
                _sendErrors.update { it + (chat to e.userMessage()) }
            }
        }
    }

    /**
     * Send a text, also in the app's scope: while the core restarts this waits
     * for it, and leaving the chat meanwhile must not lose the message.
     * If it fails the text is the chat's draft again, and [onFailed] gives it
     * to the screen, if still there. [picked] are the names picked in it; null
     * if it wasn't written for this chat, but forwarded or shared: then it
     * means nobody.
     */
    fun sendTextInBackground(chat: Long, text: String, replyTo: String?, picked: List<Mention>? = emptyList(), onFailed: (String) -> Unit) {
        _sendErrors.update { it - chat }
        typingTold = null // the message says so, and what follows is new
        scope.launch {
            try {
                io {
                    if (chat < 0) sendGroupText(-chat, text, replyTo, if (picked == null) emptyList() else meant(chat, text, picked))
                    else sendText(chat, text, replyTo)
                    Unit
                }
                refresh()
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                Log.w(TAG, "text send failed", e)
                val draft = restoredDraft(text, _drafts.value[chat].orEmpty())
                setDraft(chat, draft)
                onFailed(draft)
                _sendErrors.update { it + (chat to e.userMessage()) }
            }
        }
    }

    /**
     * Something the user changed in [chat], also in the app's scope. [done]
     * gets what went wrong, or null; the chat says it too, in case the user
     * left the screen that asked.
     */
    fun change(chat: Long, done: (String?) -> Unit, what: suspend MeshClient.() -> Unit) {
        scope.launch(Dispatchers.Main.immediate) {
            try {
                io(what)
                refresh()
                done(null)
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                Log.w(TAG, "a change in a chat failed", e)
                _sendErrors.update { it + (chat to e.userMessage()) }
                done(e.userMessage())
            }
        }
    }

    /**
     * The user answered on a chat's notification, or marked it read ([reply]
     * null). [done] is called in time for a broadcast receiver, even if the
     * work takes longer.
     */
    fun fromNotification(chat: Long, reply: String?, done: () -> Unit) {
        val work = scope.launch {
            val name = runCatching { io { if (chat < 0) group(-chat).name else contact(chat).displayName } }.getOrDefault("Mesh")
            try {
                // It may have been turned on since the notification was shown.
                check(!lock.enabled.value) { "Open Mesh to answer: the app lock is on" }
                if (reply != null) {
                    io { if (chat < 0) sendGroupText(-chat, reply, null, meant(chat, reply)) else sendText(chat, reply, null) }
                    notifier.replied(chat, name, reply)
                } else {
                    notifier.clear(chat)
                }
                runCatching { io { if (chat < 0) markGroupRead(-chat) else markRead(chat) } }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                Log.w(TAG, "could not answer from the notification", e)
                if (reply != null) {
                    setDraft(chat, restoredDraft(reply, _drafts.value[chat].orEmpty()))
                    _sendErrors.update { it + (chat to e.userMessage()) }
                    notifier.notSent(chat, name)
                }
            }
            refresh()
            Wake.now(app) // the app may be closed: connect, so that it goes out
        }
        scope.launch {
            withTimeoutOrNull(RECEIVER_MS) { work.join() }
            done()
        }
    }

    private fun loadChatState(c: MeshClient) {
        runCatching { c.drafts().associate { it.chat to it.text } }
            .onSuccess { _drafts.value = it }.onFailure { Log.w(TAG, "could not load drafts", it) }
        runCatching { c.mutedContacts().toSet() }
            .onSuccess { _mutedContacts.value = it }.onFailure { Log.w(TAG, "could not load mutes", it) }
        loadPlaces(c)
        loadPhotos(c)
    }

    private fun loadPlaces(c: MeshClient) {
        runCatching { c.pinnedChats() to c.archivedChats().toSet() }.onSuccess { (pinned, archived) ->
            _pinned.value = pinned
            _archived.value = archived
        }.onFailure { Log.w(TAG, "could not load pinned and archived chats", it) }
    }

    suspend fun pinChat(chat: Long, on: Boolean): Unit = io {
        setPinned(chat, on)
        loadPlaces(this)
    }

    suspend fun archiveChat(chat: Long, on: Boolean): Unit = io {
        setArchived(chat, on)
        loadPlaces(this)
    }

    /** A new message in an archived chat brings the chat back, unless it is muted. */
    private fun bringBack(chat: Long, muted: Boolean) {
        if (muted || chat !in _archived.value) return
        scope.launch { runCatching { archiveChat(chat, false) }.onFailure { Log.w(TAG, "could not take a chat out of the archive", it) } }
    }

    /** See who has a photo now; [changed] may have another one than before. */
    private fun loadPhotos(c: MeshClient, changed: Long? = null) {
        runCatching { c.withPhoto() }.onSuccess { ids ->
            _photos.update { old -> ids.associateWith { id -> old[id].takeIf { id != changed } ?: photoSeq.incrementAndGet() } }
        }.onFailure { Log.w(TAG, "could not load who has a photo", it) }
    }

    /** Someone became a contact: the photo they sent may show now. */
    suspend fun contactAccepted(): Unit = io { loadPhotos(this) }

    /** Our photo, from [MediaPrep.profilePhoto]; null takes it away. Our contacts get it. */
    suspend fun changePhoto(photo: ByteArray?): Unit = io {
        setMyPhoto(photo)
        loadPhotos(this, changed = 0L)
    }

    private val draftWrites = ConcurrentHashMap<Long, Job>()

    /**
     * Keep what's typed in a chat, into the encrypted store once typing
     * pauses. In the app's scope: leaving the chat right away must not lose it.
     */
    fun setDraft(chat: Long, text: String) {
        _drafts.update { if (text.isBlank()) it - chat else it + (chat to text) }
        val write = scope.launch {
            delay(DRAFT_SAVE_MS)
            try {
                io { this.setDraft(chat, _drafts.value[chat].orEmpty()) }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                Log.w(TAG, "draft not saved", e)
            }
        }
        draftWrites.put(chat, write)?.cancel()
    }

    /** The core deleted this chat, and its draft with it. */
    fun chatDeleted(chat: Long) {
        draftWrites.remove(chat)?.cancel()
        _drafts.update { it - chat }
        voice.discard(chat)
        notifier.clear(chat)
    }

    /** The core removed this contact and everything it kept about them. */
    fun contactRemoved(contact: Long) {
        chatDeleted(contact)
        _mutedContacts.update { it - contact }
        _pinned.update { it - contact }
        _archived.update { it - contact }
        _photos.update { it - contact }
        settings.forgetContact(contact)
    }

    suspend fun muteContact(contact: Long, muted: Boolean) {
        io { setContactMuted(contact, muted) }
        _mutedContacts.update { if (muted) it + contact else it - contact }
    }

    private fun PreparedMedia.outgoing(replyTo: String?, caption: String?, mentions: List<Mention>) = OutgoingMedia(
        path = file.absolutePath,
        mime = mime,
        width = width.toUInt(),
        height = height.toUInt(),
        durationMs = durationMs.toUInt(),
        thumbnail = thumbnail,
        fileName = name,
        replyTo = replyTo,
        caption = caption,
        mentions = mentions,
    )

    private val _typing = MutableStateFlow<Set<Long>>(emptySet())
    /** Contacts who are typing to us right now. */
    val typing: StateFlow<Set<Long>> = _typing.asStateFlow()
    private val typingEnds = ConcurrentHashMap<Long, Job>()

    override fun onTyping(contact: Long, active: Boolean) = guard("onTyping") {
        // They say it again while they go on; nothing says so when they vanish.
        val end = if (active) scope.launch { delay(TYPING_SHOWN_MS); _typing.update { it - contact } } else null
        (if (end != null) typingEnds.put(contact, end) else typingEnds.remove(contact))?.cancel()
        _typing.update { if (active) it + contact else it - contact }
    }

    /** A message was edited, deleted, reacted to or disappeared, or the chat's timer was set. */
    override fun onChatChanged(contact: Long, group: Long?, message: String?) = guard("onChatChanged") {
        val chat = if (group != null) groupKey(group) else contact
        followShown(chat, message)
        refresh()
    }

    /** What a chat's notification still shows must not outlive the message, or say something else than it. */
    private fun followShown(chat: Long, only: String? = null) {
        val shown = notifier.shownIn(chat).filter { only == null || it == only }
        if (shown.isNotEmpty()) scope.launch {
            for (id in shown) {
                val now = runCatching { io { message(id) } }
                when {
                    now.exceptionOrNull() is MeshException.NotFound || now.getOrNull()?.isDeleted == true -> notifier.gone(chat, id)
                    now.getOrNull()?.edited == true -> now.getOrNull()?.let { notifier.edited(chat, id, notificationLine(it)) }
                }
            }
        }
    }

    /** Whom we last told that we're typing, and when. */
    @Volatile private var typingTold: Pair<Long, Long>? = null

    /**
     * The user changed the text for [contact]: tell them we're typing, at
     * most every [TYPING_REPEAT_MS]. The core leaves it unless we're
     * connected to their phone and the user allows it.
     */
    fun typed(contact: Long, text: String) {
        val now = SystemClock.elapsedRealtime()
        val told = typingTold?.takeIf { (to, at) -> to == contact && now - at < TYPING_SHOWN_MS }
        val active = text.isNotBlank()
        if (active && told != null && now - told.second < TYPING_REPEAT_MS) return
        if (!active && told == null) return // they don't think we are
        typingTold = if (active) contact to now else null
        scope.launch(Dispatchers.IO) { runCatching { client.sendTyping(contact, active) } }
    }

    fun sendErrorShown(chat: Long) = _sendErrors.update { it - chat }

    /** Returns once the core has encrypted [p] into its store; its file can go then. */
    private suspend fun sendPrepared(chat: Long, p: PreparedMedia, replyTo: String?, caption: String?, mentions: List<Mention> = emptyList()) {
        val media = p.outgoing(replyTo, caption, mentions)
        io { if (chat < 0) sendGroupMedia(-chat, media) else sendMedia(chat, media) }
        refresh()
    }

    /** Download whatever the user's rules allow on the current network. */
    fun autoDownload(messages: List<MessageItem>) {
        val rules = mediaRules.rules.value
        val net = _net.value
        messages.filter { m ->
            val media = m.media
            !m.outgoing && media != null && media.download == TransferStatus.IDLE && rules.allows(media, net)
        }.forEach { m -> runCatching { client.downloadMedia(m.id) } }
    }

    /** Decrypt a media message into the app-private cache to show it (§9). */
    suspend fun openMedia(id: String, ext: String): File = withContext(Dispatchers.IO) {
        val file = mediaFile(app, id, ext).apply { parentFile?.mkdirs() }
        if (!file.exists()) client.exportMedia(id, file.absolutePath)
        file
    }

    /** A small picture, decrypted to show it in its chat. The file it takes to get there is gone when this returns. */
    suspend fun mediaBytes(id: String): ByteArray = io {
        // Not the viewer's, which may be open on the same picture.
        val file = mediaFile(app, UUID.randomUUID().toString(), "tmp").apply { parentFile?.mkdirs() }
        try {
            // The core would finish it anyway, after we looked for the file to delete.
            withContext(NonCancellable) { exportMedia(id, file.absolutePath) }
            file.readBytes()
        } finally {
            file.delete()
        }
    }

    /**
     * Forget the decrypted copy once the viewer closes. By name, not by the
     * file [openMedia] returned: the core's export keeps running when the
     * viewer closes first, so the file (or its `.part`) can appear later.
     */
    fun closeMedia(id: String, ext: String) {
        val file = mediaFile(app, id, ext)
        file.delete()
        File(file.parentFile, "$id.part").delete() // the core writes here, then renames
    }

    /**
     * Run a core call off the main thread. While the core swaps sessions
     * (going online, adding a node) calls briefly fail with "Mesh is
     * starting"; wait that out instead of showing an empty screen or error.
     */
    suspend fun <T> io(block: suspend MeshClient.() -> T): T = withContext(Dispatchers.IO) {
        var waited = 0L
        while (true) {
            try {
                return@withContext client.block()
            } catch (e: MeshException.Internal) {
                if (!e.isStarting() || waited >= STARTING_WAIT_MS) throw e
                delay(100)
                waited += 100
            }
        }
        @Suppress("UNREACHABLE_CODE")
        error("unreachable") // while (true) only leaves through return or throw
    }

    /** A new network ID (device key, §4.1); networking restarts on it. */
    suspend fun rotateDeviceKey() {
        io { this.rotateDeviceKey() }
        refresh()
    }

    /** Rename ourselves; contacts and groups get it with our card. */
    suspend fun setDisplayName(name: String): MyIdentity {
        val me = io { this.setDisplayName(name) }
        _me.value = me
        refresh()
        return me
    }

    suspend fun createIdentity(name: String): MyIdentity {
        val me = client.createIdentity(name)
        _me.value = me
        Wake.schedulePeriodic(app)
        refresh()
        return me
    }

    /** A backup being written, and the last result (text, isError) until shown; screen 14. */
    data class BackupState(val busy: Boolean = false, val result: Pair<String, Boolean>? = null)

    private val _backup = MutableStateFlow(BackupState())
    val backup: StateFlow<BackupState> = _backup.asStateFlow()

    /**
     * Write the backup in the app's scope, so rotating the phone mid-way
     * neither cancels it nor loses the result. One at a time.
     */
    fun exportBackupInBackground(dest: Uri, passphrase: String, media: Boolean) {
        if (_backup.value.busy) return
        _backup.value = BackupState(busy = true)
        scope.launch {
            val result = try {
                exportBackup(dest, passphrase, media)
                "Backup saved. Keep the passphrase somewhere safe: without it the file can't be opened." to false
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                e.userMessage() to true
            }
            _backup.value = BackupState(result = result)
        }
    }

    fun backupResultShown() = _backup.update { it.copy(result = null) }

    /** Passphrase and media choice while the backup file picker is open; memory only. */
    @Volatile private var pendingBackup: Pair<String, Boolean>? = null

    fun holdPendingBackup(passphrase: String, media: Boolean) {
        pendingBackup = passphrase to media
    }

    /** The held choice, once: null if the process was restarted meanwhile. */
    fun takePendingBackup(): Pair<String, Boolean>? = pendingBackup.also { pendingBackup = null }

    /** The app's settings that a backup takes along. */
    private val appSettings: List<Carried> = listOf(
        carried("always_on", { settings.alwaysOn.value }, settings::setAlwaysOn),
        carried("hide_previews", { settings.hidePreviews.value }, settings::setHidePreviews),
        carried("tor_dialing", { settings.torDialing.value }, this::setTorDialing),
        carried("helper_tor", { settings.helperTor.value }, this::setHelperTor),
        carried("images", AutoDownload.entries, { mediaRules.rules.value.images }) { mediaRules.set(mediaRules.rules.value.copy(images = it)) },
        carried("videos", AutoDownload.entries, { mediaRules.rules.value.videos }) { mediaRules.set(mediaRules.rules.value.copy(videos = it)) },
        carried("files", AutoDownload.entries, { mediaRules.rules.value.files }) { mediaRules.set(mediaRules.rules.value.copy(files = it)) },
    )

    /**
     * Write an encrypted backup (screen 14) to a file the user picked. The
     * core writes into the app cache first; the copy is deleted afterwards.
     */
    suspend fun exportBackup(dest: Uri, passphrase: String, media: Boolean): Unit = withContext(Dispatchers.IO) {
        val tmp = File(app.cacheDir, "backup-${System.nanoTime()}.meshbackup")
        try {
            // A backup without them is still a backup.
            runCatching { appSettings.forEach { it.save(client::setAppSetting) } }
                .onFailure { Log.w(TAG, "the backup goes without the app's settings", it) }
            client.exportBackup(tmp.absolutePath, passphrase, media)
            val out = app.contentResolver.openOutputStream(dest, "wt") ?: error("could not write to the chosen file")
            out.use { o -> tmp.inputStream().use { it.copyTo(o) } }
            settings.backedUp()
        } finally {
            tmp.delete()
        }
    }

    /** Backups by themselves, if the user turned them on. */
    val autoBackup = AutoBackup(app, notifier, scope) { dest, passphrase, media -> exportBackup(dest, passphrase, media) }

    /** Restore a backup on a fresh install (screen 1). [MeshService] then goes online as that identity. */
    suspend fun restoreBackup(src: Uri, passphrase: String): MyIdentity = withContext(Dispatchers.IO) {
        val tmp = File(app.cacheDir, "restore-${System.nanoTime()}.meshbackup")
        try {
            val input = app.contentResolver.openInputStream(src) ?: error("could not read the chosen file")
            input.use { i -> tmp.outputStream().use { i.copyTo(it) } }
            val me = client.restoreBackup(tmp.absolutePath, passphrase)
            // Before anything starts: the core is offline until MeshService brings it up.
            runCatching { appSettings.forEach { it.load(client::appSetting) } }
                .onFailure { Log.w(TAG, "could not restore the app's settings", it) }
            settings.backedUp() // the file it came from still is one
            _me.value = me
            loadChatState(client)
            Wake.schedulePeriodic(app)
            Push.refresh(app) // this phone's own endpoint, if push is set up
            refresh()
            me
        } finally {
            tmp.delete()
        }
    }

    /**
     * Keep the core online for `reason` until [release]. Reasons: the
     * foreground service (app open or always-on) and each wake-up run.
     */
    fun hold(reason: String): Job = presence.hold(reason)

    fun release(reason: String): Job = presence.release(reason)

    // A function, as `client` opens after `presence` is there.
    private fun networking() = object : Networking {
        override suspend fun start() = client.start()
        override suspend fun stop() = client.stop()

        // Without an identity the core has nothing to go online as.
        override suspend fun isRunning(): Boolean? =
            if (_me.value == null) null else runCatching { client.connection().online }.getOrNull()
    }

    private fun wentOnline() {
        runCatching { multicast?.acquire() }
        if (poller?.isActive != true) {
            poller = scope.launch {
                poll(combine(_uiVisible, _noticeVisible) { ui, notice -> pollEvery(ui, notice) }) {
                    val now = runCatching { client.connection() }.getOrNull()
                    // Cut short, for the next one to ask: that says nothing about the connection.
                    currentCoroutineContext().ensureActive()
                    _connection.value = now
                }
            }
        }
        refresh()
    }

    private suspend fun wentOffline() {
        poller?.cancel()
        poller = null
        runCatching { multicast?.release() }
        _connection.value = runCatching { client.connection() }.getOrNull()
        refresh()
    }

    /**
     * One background wake-up (§7.5, §10.1 `on_wake`): connect, drain the
     * mailboxes and outbox, then let go. If nothing else holds the core,
     * it goes offline again right after.
     */
    suspend fun wake(): Int {
        if (_me.value == null) return 0
        val reason = "wake-${wakeSeq.getAndIncrement()}"
        hold(reason).join()
        try {
            return withContext(Dispatchers.IO) { client.onWake().toInt() }
        } finally {
            settings.setLastWake(System.currentTimeMillis())
            release(reason)
        }
    }

    // ───── the node on this phone (§7.6) ─────

    private val nodeLock = Mutex()

    /** Dedicated mode with the storage chosen at setup. */
    fun dedicatedMode(): NodeMode = NodeMode.Dedicated(settings.dedicatedStorageMib.toULong())

    fun helperMode(): NodeMode = NodeMode.Helper(tor = settings.helperTor.value)

    /** Start (or switch) the node on this phone. Calls are serialised. */
    /** Who started the running node (a worker or service); guarded by [nodeLock]. */
    private var nodeOwner: Any? = null

    /**
     * Start the phone's node for [owner]. Starting the mode that already
     * runs keeps that node, but [owner] now owns it, so an earlier owner's
     * [stopNode] no longer stops it.
     */
    suspend fun startNode(mode: NodeMode, owner: Any): LocalNode =
        nodeLock.withLock { io { this.startNode(mode) }.also { nodeOwner = owner } }.also { refresh() }

    /**
     * Stop the node. With an [owner], only if that owner started the running
     * node: a replaced helper worker finishing late must not stop the node
     * its replacement just took over. Without one (switched off in
     * Settings), always.
     */
    suspend fun stopNode(owner: Any? = null) {
        val stopped = nodeLock.withLock {
            if (owner != null && owner !== nodeOwner) return@withLock false
            io { this.stopNode() }
            nodeOwner = null
            true
        }
        if (stopped) refresh()
    }

    /** Switch helper mode on or off (Settings → Help the network). */
    fun setHelper(on: Boolean) {
        if (on) {
            settings.setNodeRole(NodeRole.HELPER)
            Helper.schedule(app)
        } else {
            if (settings.nodeRole.value == NodeRole.HELPER) settings.setNodeRole(NodeRole.OFF)
            // Ask again next time rather than keep spending data unasked.
            settings.setHelperMobileData(false)
            Helper.cancel(app)
            scope.launch { runCatching { stopNode() } }
        }
    }

    /** Let the helper run on mobile data too, or only on unmetered Wi-Fi. */
    fun setHelperMobileData(on: Boolean) {
        if (settings.helperMobileData.value == on) return
        settings.setHelperMobileData(on)
        if (settings.nodeRole.value == NodeRole.HELPER) Helper.networkRuleChanged(app)
    }

    /** Let others reach the helper through Tor too, or only directly. */
    fun setHelperTor(on: Boolean) {
        if (settings.helperTor.value == on) return
        settings.setHelperTor(on)
        if (settings.nodeRole.value == NodeRole.HELPER) Helper.torChanged(app)
    }

    /** Reach contacts, and let them reach this phone, through Tor; or never. */
    fun setTorDialing(on: Boolean) {
        settings.setTorDialing(on)
        client.setTorDialing(on)
    }

    /** First launch on a spare phone: be a dedicated node (§7.6.5). */
    fun becomeDedicatedNode(storageMib: Long) {
        settings.dedicatedStorageMib = storageMib
        settings.setNodeRole(NodeRole.DEDICATED)
        Helper.cancel(app)
        NodeService.start(app)
    }

    /** Stop being a dedicated node; the phone can then be set up as a client. */
    fun leaveDedicatedNode() {
        settings.setNodeRole(NodeRole.OFF)
        NodeService.stop(app)
        scope.launch { runCatching { stopNode() } }
    }

    /** The distributor gave us an endpoint (or took it away): tell the nodes. */
    fun setPushEndpoint(url: String?) {
        scope.launch(Dispatchers.IO) {
            runCatching { client.setPushEndpoint(url) }.onFailure { Log.w(TAG, "push endpoint", it) }
            refresh()
        }
    }

    fun chatOpened(contact: Long) {
        openChat = contact
        notifier.clear(contact)
    }

    fun chatClosed(contact: Long) {
        if (openChat == contact) openChat = null
    }

    /** From a notification tap ([org.mesh.android.MainActivity]). */
    fun openChatLater(contact: Long) {
        _pendingChat.value = contact
    }

    /** [contact] was opened, or can't be. A chat asked for since stays pending. */
    fun chatShown(contact: Long) {
        _pendingChat.compareAndSet(contact, null)
    }

    fun onNetworkChanged(kind: NetKind) {
        _net.value = kind
        if (kind == NetKind.NONE) {
            // Trying again now would fail, and make the next try wait longer.
            scope.launch(Dispatchers.IO) { _connection.value = runCatching { client.connection() }.getOrNull() }
        } else {
            retryNow()
        }
    }

    /** Try everything that waits again now. */
    fun retryNow() {
        scope.launch(Dispatchers.IO) {
            runCatching { client.onNetworkChanged() }
            _connection.value = runCatching { client.connection() }.getOrNull()
        }
        presence.retryNow()
    }

    // ───── EventListener: background thread, never block ─────

    /**
     * Every [EventListener] callback runs inside this. UniFFI turns an
     * exception escaping a callback into a panic in the core's event task,
     * and no event reaches the app after that for the rest of the session.
     * So log it, still reload what's on screen, and carry on.
     */
    private inline fun guard(callback: String, block: () -> Unit) {
        try {
            block()
        } catch (t: Throwable) {
            Log.e(TAG, "$callback failed", t)
            runCatching { refresh() }
        }
    }

    override fun onMessage(message: MessageItem) = guard("onMessage") {
        if (message.media != null) scope.launch(Dispatchers.IO) { autoDownload(listOf(message)) }
        if (message.group == null && !message.outgoing) onTyping(message.contact, false)
        // Groups share the per-chat notifications under a negative key.
        val group = message.group
        val chat = if (group != null) groupKey(group) else message.contact
        // Deleted: that it was got here before the message did.
        val news = !message.outgoing && !message.isSystem && !message.isDeleted
        if (news && (chat in _archived.value || !(uiVisible && openChat == chat))) {
            val g = group?.let { runCatching { client.group(it) }.getOrNull() }
            val muted = if (group != null) g == null || !tells(message, g.muted, g.tellMentions) else message.contact in _mutedContacts.value
            bringBack(chat, muted)
            if (!muted && !(uiVisible && openChat == chat)) {
                val name = g?.name ?: runCatching { client.contact(message.contact).displayName }.getOrDefault("Mesh")
                notifier.message(chat, name, notificationLine(message), canReply = !lock.enabled.value, id = message.id)
            }
        }
        refresh()
    }

    private fun notificationLine(m: MessageItem): String =
        if (m.group == null) messagePreview(m)
        else "${m.senderName ?: "Someone"}${if (m.meansUs) " mentioned you" else ""}: ${messagePreview(m)}"

    override fun onGroupInvite(group: Long, name: String, invitedBy: Long) = guard("onGroupInvite") {
        val who = runCatching { client.contact(invitedBy).displayName }.getOrDefault("A contact")
        notifier.message(groupKey(group), name, "$who invited you to this group")
        refresh()
    }

    override fun onGroupChanged(group: Long) = guard("onGroupChanged") { refresh() }

    /** A contact's new card or photo: their name, keys or looks changed. */
    override fun onContactChanged(contact: Long) = guard("onContactChanged") {
        scope.launch(Dispatchers.IO) { loadPhotos(client, changed = contact) }
        refresh()
    }

    override fun onTransferProgress(id: String, contact: Long, done: ULong, total: ULong) = guard("onTransferProgress") {
        val finished = done >= total
        _transfers.update { m -> if (finished) m - id else m + (id to TransferProgress(done.toLong(), total.toLong())) }
        // Reload the conversation when a transfer ends (state changed), and
        // at most once a second otherwise (a failed transfer ends with done < total).
        val now = System.currentTimeMillis()
        if (finished || now - lastTransferRefresh > 1_000) {
            lastTransferRefresh = now
            refresh()
        }
    }

    override fun onStatus(id: String, contact: Long, status: MessageStatus) = guard("onStatus") { refresh() }

    override fun onContactRequest(contact: Long, displayName: String) = guard("onContactRequest") {
        notifier.contactRequest(contact, displayName)
        refresh()
    }

    override fun onResync() = guard("onResync") {
        _me.value = runCatching { client.me() }.getOrNull()
        notifier.chatsShown().forEach { followShown(it) }
        // The core restarted itself, for a new node say. It may have failed.
        presence.check()
        refresh()
    }

    companion object {
        private fun mediaFile(context: Context, id: String, ext: String) = File(File(context.cacheDir, "media"), "$id.$ext")

        /**
         * Plaintext left behind by a process kill: decrypted media from the
         * viewer, and backup copies made on the way to or from the user's
         * file. Nothing should be there when the app starts.
         */
        private fun sweepPlaintext(context: Context) {
            File(context.cacheDir, "media").listFiles()?.forEach { it.delete() }
            // The core puts its own next to them, with a longer name.
            context.cacheDir.listFiles { f -> ".meshbackup" in f.name }?.forEach { it.delete() }
        }

        private const val TAG = "Mesh"
        private const val DRAFT_SAVE_MS = 500L
        private const val TYPING_REPEAT_MS = 4_000L
        /** Longer than the repeat, for a slow connection. */
        private const val TYPING_SHOWN_MS = 8_000L
        private const val STARTING_WAIT_MS = 15_000L
        /** Android gives a receiver 10 seconds. */
        private const val RECEIVER_MS = 8_000L
    }
}

/**
 * Chat keys for notifications, [MeshRepository.chatOpened] and
 * [MeshRepository.pendingChat]: contacts are positive ids, groups negative.
 */
fun groupKey(group: Long): Long = -group

/** A message in one line: its text, or what kind of media it is. */
fun messagePreview(m: MessageItem): String {
    if (m.isDeleted) return if (m.outgoing) "You deleted this message" else "This message was deleted"
    m.text?.let { return it }
    val mime = m.media?.mime.orEmpty()
    val kind = when {
        mime == "image/gif" -> "GIF"
        mime.startsWith("image/") -> "Photo"
        mime.startsWith("video/") -> "Video"
        m.media?.isVoice == true -> "Voice message"
        else -> m.media?.fileName ?: "File"
    }
    return m.media?.caption?.let { "$kind: $it" } ?: kind
}

/** Our last message in a chat still waits on this phone, or failed, so the chats list must not show it as sent. */
internal enum class Unsent { WAITING, FAILED }

/** A group message waits until every member's copy is on its way (§5.5.7), and failed only if all of them did. */
internal fun MessageItem.unsent(): Unsent? = when {
    !outgoing || isDeleted || isSystem -> null
    status == MessageStatus.QUEUED -> Unsent.WAITING
    status == MessageStatus.FAILED -> Unsent.FAILED
    else -> null
}

/** The input after [failed] couldn't be sent: keep what was [typed] meanwhile, too. */
internal fun restoredDraft(failed: String, typed: String): String = if (typed.isBlank()) failed else "$failed\n$typed"

/** The core is between sessions (see `STARTING` in mesh-ffi): retry shortly. */
fun MeshException.Internal.isStarting(): Boolean = msg.startsWith("Mesh is starting")

/**
 * A sentence to show the user for any failure from the core. The core's
 * messages follow Rust style (lowercase, no full stop), so this capitalises
 * them and ends them with one.
 */
fun Throwable.userMessage(): String = when (this) {
    is MeshException.NoIdentity -> msg
    is MeshException.NoNode -> "This phone can't be reached yet. Wait for Tor to connect, then try again."
    is MeshException.InvalidInput -> msg
    is MeshException.NotFound -> msg
    is MeshException.Network -> "Network problem: $msg"
    is MeshException.Storage -> "Storage problem: $msg"
    is MeshException.Internal -> msg
    is MediaTooLargeException -> message ?: "That file is too large."
    else -> message ?: toString()
}.asSentence()

internal fun String.asSentence(): String {
    val s = trim()
    if (s.isEmpty()) return s
    val capped = s.replaceFirstChar { it.uppercaseChar() }
    return if (capped.last() in ".!?") capped else "$capped."
}
