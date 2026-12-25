package org.mesh.android.ui

import android.util.Log
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import org.mesh.ffi.MeshException
import org.mesh.ffi.MessageItem

/**
 * The messages of one conversation that are on hand (P11-a). It starts
 * with the newest [PAGE] and grows as the user scrolls up ([loadOlder]).
 * After a core event it reloads only what it holds, from its oldest message
 * to the newest, so the cost follows what's loaded, not the chat's history.
 * Before, every event copied the whole conversation, thumbnails included,
 * across the FFI.
 */
class ChatWindow(
    /** Up to `limit` messages older than `before` (or the newest), display order. */
    private val loadPage: suspend (before: String?, limit: Int) -> List<MessageItem>,
    /** From `fromId` (inclusive) to the newest, at most `limit`; NotFound if it's gone. */
    private val loadFrom: suspend (fromId: String, limit: Int) -> List<MessageItem>,
    /** Begin as far back as this message, if it is still there, instead of with the newest page. */
    private val start: String? = null,
) {
    /** Display order, oldest first. */
    var messages by mutableStateOf<List<MessageItem>>(emptyList())
        private set

    /** Older messages exist that aren't loaded yet. */
    var hasOlder by mutableStateOf(false)
        private set

    /** The first load finished (an empty list then means an empty chat). */
    var loaded by mutableStateOf(false)
        private set

    private val lock = Mutex()

    /** Reload what's held; after a core event. */
    internal suspend fun reload() = lock.withLock {
        val held = messages
        val oldest = held.firstOrNull()?.id ?: start.takeIf { !loaded }
        val next = attempt {
            if (oldest == null) {
                loadPage(null, PAGE).also { hasOlder = it.size >= PAGE }
            } else {
                try {
                    // What is before [start] isn't known yet.
                    loadFrom(oldest, WINDOW).also { if (held.isEmpty() || it.size >= WINDOW) hasOlder = true }
                } catch (e: MeshException.NotFound) {
                    // The oldest message we held is gone (deleted): start again from the newest.
                    val size = maxOf(PAGE, held.size)
                    loadPage(null, size).also { hasOlder = it.size >= size }
                }
            }
        }
        next.onSuccess { messages = it }.onFailure { Log.w("ChatWindow", "reload failed", it) }
        loaded = true
    }

    /** The user scrolled near the top: load the page before the oldest held. */
    suspend fun loadOlder() = lock.withLock {
        val oldest = messages.firstOrNull() ?: return@withLock
        if (!hasOlder) return@withLock
        attempt { loadPage(oldest.id, PAGE) }
            .onSuccess { older ->
                hasOlder = older.size >= PAGE
                messages = older + messages
            }
            .onFailure { Log.w("ChatWindow", "older page failed", it) }
    }

    /** Load older pages until message [id] is held; false if it isn't in the chat. */
    suspend fun loadUntil(id: String): Boolean {
        while (messages.none { it.id == id }) {
            val oldest = messages.firstOrNull()?.id
            if (!hasOlder || messages.size >= WINDOW) return false
            loadOlder()
            if (messages.firstOrNull()?.id == oldest) return false // the load failed
        }
        return true
    }

    companion object {
        const val PAGE = 50
        /** The most a window holds; a reload past it keeps the newest. */
        const val WINDOW = 5_000
    }
}
