package org.mesh.android.ui.screens

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.mesh.android.core.NetKind
import org.mesh.ffi.ConnectionInfo
import org.mesh.ffi.Reachability
import org.mesh.ffi.TorState

/** The Network screen's one-line answer to "can contacts reach me?" (P12-e). */
class ReachLineTest {
    private fun conn(
        online: Boolean = true,
        nodes: UInt = 1u,
        connected: UInt = 1u,
        relays: UInt = 0u,
        direct: Boolean = false,
        tor: TorState? = null,
    ) = ConnectionInfo(
        online = online, nodes = nodes, nodesConnected = connected, relays = relays, direct = direct, tor = tor, outbox = 0uL,
    )

    private fun line(c: ConnectionInfo, net: NetKind = NetKind.MOBILE, reach: Reachability? = null) = reachLine(c, net, reach)

    @Test
    fun problemsComeFirstAndAreNotGoodNews() {
        assertTrue(line(conn(online = false)).first.startsWith("Offline"))
        assertTrue(line(conn(), net = NetKind.NONE).first.startsWith("No internet"))
        assertTrue(line(conn(nodes = 0u, connected = 0u)).first.startsWith("No node yet"))
        assertTrue(line(conn(connected = 0u)).first.startsWith("Connecting"))
        listOf(conn(online = false), conn(nodes = 0u, connected = 0u), conn(connected = 0u)).forEach {
            assertFalse(line(it).second)
        }
    }

    /** docs/TOR_PLAN.md T7: without a node, contacts come in through Tor. */
    @Test
    fun torReplacesANode() {
        fun alone(tor: TorState) = line(conn(nodes = 0u, connected = 0u, tor = tor))
        assertEquals(true, alone(TorState.REACHABLE).second)
        assertTrue(alone(TorState.REACHABLE).first.contains("Nobody else can"))
        assertTrue(alone(TorState.STARTING).first.startsWith("Starting Tor"))
        listOf(TorState.STARTING, TorState.UNAVAILABLE, TorState.FAILED).forEach { assertFalse(alone(it).second) }
    }

    @Test
    fun theBestPathIsNamed() {
        assertTrue(line(conn(direct = true)).first.startsWith("Reachable directly"))
        assertTrue(
            "the phone's own node confirmed a public address",
            line(conn(), reach = Reachability.PUBLIC).first.startsWith("Reachable directly"),
        )
        assertTrue(line(conn(relays = 1u)).first.startsWith("Reachable through a relay"))
        assertTrue(
            "a node, but only Tor lets contacts in",
            line(conn(tor = TorState.REACHABLE), reach = Reachability.UNREACHABLE).first.startsWith("Reachable through Tor"),
        )
        assertTrue(line(conn(direct = true, tor = TorState.REACHABLE)).first.startsWith("Reachable directly"))
        assertTrue(line(conn(tor = TorState.STARTING)).first.startsWith("Reachable by mailbox only"))
        assertEquals(true, line(conn()).second)
        assertTrue(line(conn()).first.startsWith("Reachable by mailbox only"))
    }
}
