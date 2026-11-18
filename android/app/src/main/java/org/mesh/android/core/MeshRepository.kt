package org.mesh.android.core

import android.content.Context
import android.net.Uri
import android.util.Log
import java.io.File
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.mesh.ffi.ConnectionInfo
import org.mesh.ffi.EventListener
import org.mesh.ffi.MeshClient
import org.mesh.ffi.MeshException
import org.mesh.ffi.MessageItem
import org.mesh.ffi.MessageStatus
import org.mesh.ffi.MyIdentity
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

    val client: MeshClient = MeshClient.open(
        File(context.noBackupFilesDir, "mesh").absolutePath,
        DbKey.load(context),
        this,
    ).also { c -> _me.value = runCatching { c.me() }.getOrNull() }

    val me: StateFlow<MyIdentity?> = _me.asStateFlow()

    private val _connection = MutableStateFlow<ConnectionInfo?>(null)
    val connection: StateFlow<ConnectionInfo?> = _connection.asStateFlow()

    private val _net = MutableStateFlow(NetKind.NONE)
    val net: StateFlow<NetKind> = _net.asStateFlow()

    private var poller: Job? = null

    /** Auto-download rules (screen 6). */
    val mediaRules = MediaRulesStore(context)

    private val _transfers = MutableStateFlow<Map<String, TransferProgress>>(emptyMap())
    /** Live progress of media transfers, by message ID. */
    val transfers: StateFlow<Map<String, TransferProgress>> = _transfers.asStateFlow()

    @Volatile private var lastTransferRefresh = 0L

    init {
        MediaPrep.cleanUp(context)
    }

    fun refresh() = _version.update { it + 1 }

    /**
     * Prepare (§8.1) and send a picked photo, video or file. The prepared
     * copy is deleted once the core has encrypted it into its store.
     */
    suspend fun sendMedia(contact: Long, uri: Uri, kind: MediaKind, original: Boolean): MessageItem {
        val p = MediaPrep.prepare(app, uri, kind, original)
        try {
            return client.sendMedia(
                contact, p.file.absolutePath, p.mime,
                p.width.toUInt(), p.height.toUInt(), p.durationMs.toUInt(), p.thumbnail,
            ).also { refresh() }
        } finally {
            p.file.delete()
        }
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
        val dir = File(app.cacheDir, "media").apply { mkdirs() }
        val file = File(dir, "$id.$ext")
        if (!file.exists()) client.exportMedia(id, file.absolutePath)
        file
    }

    /** Forget decrypted copies once the viewer closes. */
    fun closeMedia(file: File) {
        file.delete()
    }

    suspend fun <T> io(block: suspend MeshClient.() -> T): T = withContext(Dispatchers.IO) { client.block() }

    suspend fun createIdentity(name: String): MyIdentity {
        val me = client.createIdentity(name)
        _me.value = me
        refresh()
        return me
    }

    /** Called by [MeshService] while the app is open. */
    fun goOnline() {
        scope.launch {
            runCatching { client.start() }.onFailure { Log.w(TAG, "start failed", it) }
            refresh()
        }
        if (poller?.isActive != true) {
            poller = scope.launch {
                while (isActive) {
                    _connection.value = runCatching { client.connection() }.getOrNull()
                    delay(4_000)
                }
            }
        }
    }

    fun goOffline() {
        poller?.cancel()
        poller = null
        scope.launch {
            runCatching { client.stop() }
            _connection.value = runCatching { client.connection() }.getOrNull()
        }
    }

    fun onNetworkChanged(kind: NetKind) {
        _net.value = kind
        scope.launch(Dispatchers.IO) {
            runCatching { client.onNetworkChanged() }
            _connection.value = runCatching { client.connection() }.getOrNull()
        }
    }

    // ───── EventListener: background thread, never block ─────

    override fun onMessage(message: MessageItem) {
        if (message.media != null) scope.launch(Dispatchers.IO) { autoDownload(listOf(message)) }
        refresh()
    }

    override fun onTransferProgress(id: String, contact: Long, done: ULong, total: ULong) {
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

    override fun onStatus(id: String, contact: Long, status: MessageStatus) = refresh()

    override fun onContactRequest(contact: Long, displayName: String) = refresh()

    override fun onResync() {
        _me.value = runCatching { client.me() }.getOrNull()
        refresh()
    }

    companion object {
        private const val TAG = "Mesh"
    }
}

/** A sentence to show the user for any failure from the core. */
fun Throwable.userMessage(): String = when (this) {
    is MeshException.NoIdentity -> msg
    is MeshException.NoNode -> "Add a community node first. Your contact card needs a mailbox."
    is MeshException.InvalidInput -> msg
    is MeshException.NotFound -> msg
    is MeshException.Network -> "Network problem: $msg"
    is MeshException.Storage -> "Storage problem: $msg"
    is MeshException.Internal -> msg
    is MediaTooLargeException -> message ?: "That file is too large."
    else -> message ?: toString()
}
