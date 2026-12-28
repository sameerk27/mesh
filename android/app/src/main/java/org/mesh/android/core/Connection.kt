package org.mesh.android.core

import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.distinctUntilChanged
import org.mesh.ffi.ConnectionInfo
import org.mesh.ffi.HelperState
import org.mesh.ffi.TorState

/**
 * Whether this phone is connected to anything beyond its own Wi-Fi: a node
 * elsewhere, a relay, or contacts themselves. Our own helper runs on this very
 * phone, so it counts only if contacts can get to it from other networks, and
 * not while Tor still starts: what we send waits for that.
 */
internal val ConnectionInfo.connected: Boolean
    get() = online && (
        nodesConnected > 0u || relays > 0u || direct || tor.letsIn ||
            (helper == HelperState.REACHABLE && tor != TorState.STARTING)
        )

/** Contacts get in through Tor; also while it publishes our address anew, as it does every hour or two. */
internal val TorState?.letsIn: Boolean get() = this == TorState.REACHABLE || this == TorState.RENEWING

/** The connection strip's text, and whether it is good news. */
internal fun stripLine(c: ConnectionInfo?, net: NetKind): Pair<String, Boolean> =
    when {
        c == null -> "Starting…" to false
        net == NetKind.NONE -> "No internet connection" to false
        !c.online -> "Offline" to false
        c.connected -> {
            val parts = buildList {
                if (c.direct) add("direct")
                if (c.relays > 0u) add("${c.relays} relay${if (c.relays == 1u) "" else "s"}")
                if (c.tor.letsIn) add("through Tor")
                if (isEmpty()) add(if (c.nodesConnected > 0u) "via mailbox" else "through this phone's helper")
            }
            "Connected · ${parts.joinToString(" + ")}" to true
        }
        c.nodes > 0u -> "Connecting to ${if (c.nodes == 1u) "your node" else "${c.nodes} nodes"}…" to false
        c.tor == TorState.STARTING -> "Connecting to Tor…" to false
        c.tor == null && c.helper == HelperState.OFF -> "This phone's helper is off · tap for details" to false
        c.tor != null || c.helper != null ->
            (if (net == NetKind.WIFI) "Same Wi-Fi only · tap for details" else "Not connected · tap for details") to false
        else -> "Contacts can't reach you yet · tap for details" to false
    }

/**
 * The same in a few words, for the service's notification: that we are
 * connected, not how. The strip says that once Mesh is open.
 */
internal fun stateLine(c: ConnectionInfo?, net: NetKind): String = stripLine(c, net).first.substringBefore(" · ")

/**
 * How often to ask the core for its connection, in ms, or null for not at
 * all: asking on with nobody looking only costs battery (A8). [notice] is
 * whether the service's notification can be seen.
 */
internal fun pollEvery(ui: Boolean, notice: Boolean): Long? = when {
    ui -> 4_000L
    notice -> 10_000L
    else -> null
}

/** Run [check] at once and then [every] so many ms, for as long as that isn't null. */
internal suspend fun poll(every: Flow<Long?>, check: suspend () -> Unit) =
    every.distinctUntilChanged().collectLatest { ms ->
        while (ms != null) {
            check()
            delay(ms)
        }
    }
