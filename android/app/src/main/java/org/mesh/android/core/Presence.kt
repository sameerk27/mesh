package org.mesh.android.core

import android.util.Log
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock

/** The part of the core that [Presence] looks after. */
internal interface Networking {
    suspend fun start()
    suspend fun stop()

    /** Null while the core can't say, such as during a restart. */
    suspend fun isRunning(): Boolean?
}

/**
 * Keeps the core online while anything holds it. A start that fails, for
 * want of a network say, is tried again after a while, and so is a restart
 * the core did on its own ([check]).
 */
internal class Presence(
    private val scope: CoroutineScope,
    private val net: Networking,
    private val onUp: suspend () -> Unit,
    private val onDown: suspend () -> Unit,
) {
    private val holds = mutableSetOf<String>()

    /** Transitions run one at a time. */
    private val transition = Mutex()

    @Volatile private var online = false

    /** A failed start is tried again after this long (doubling, capped). */
    @Volatile private var backoffMs = RETRY_MIN_MS
    private var retry: Job? = null

    fun hold(reason: String): Job {
        synchronized(holds) { holds.add(reason) }
        return reconcile()
    }

    fun release(reason: String): Job {
        synchronized(holds) { holds.remove(reason) }
        return reconcile()
    }

    /** There may be a network again: don't wait for the next try. */
    fun retryNow(): Job {
        backoffMs = RETRY_MIN_MS
        return reconcile()
    }

    /**
     * The core opened anew. If we didn't ask for that and it failed, the core
     * is offline while we believe it is online: start it again. While we are
     * starting it ourselves there is nothing to look into; [reconcile] sees
     * how that ends, and trying at once would go round in circles.
     */
    fun check() {
        if (online) reconcile()
    }

    /** Start or stop the core to match [holds]. */
    private fun reconcile(): Job = scope.launch {
        transition.withLock {
            val want = synchronized(holds) { holds.isNotEmpty() }
            if (want && online && net.isRunning() == false) {
                Log.w(TAG, "the core went offline by itself; starting it again")
                online = false
                onDown()
            }
            if (want == online) return@withLock
            if (want) {
                val started = runCatching { net.start() }
                if (started.isFailure) {
                    // The core keeps working offline. Stay "not online", so
                    // that the next reconcile tries again, and schedule one.
                    Log.w(TAG, "start failed; retrying in ${backoffMs / 1000} s", started.exceptionOrNull())
                    onDown()
                    val wait = backoffMs
                    backoffMs = (backoffMs * 2).coerceAtMost(RETRY_MAX_MS)
                    retry?.cancel()
                    retry = scope.launch {
                        delay(wait)
                        reconcile()
                    }
                    return@withLock
                }
                backoffMs = RETRY_MIN_MS
                online = true
                onUp()
            } else {
                retry?.cancel()
                runCatching { net.stop() }
                online = false
                onDown()
            }
        }
    }

    companion object {
        private const val TAG = "Mesh"
        const val RETRY_MIN_MS = 5_000L
        const val RETRY_MAX_MS = 5 * 60_000L
    }
}
