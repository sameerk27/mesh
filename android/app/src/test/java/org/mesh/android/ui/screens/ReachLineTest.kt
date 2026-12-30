package org.mesh.android.ui.screens

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.mesh.android.core.NetKind
import org.mesh.android.core.NodeRole
import org.mesh.android.core.connected
import org.mesh.android.core.stateLine
import org.mesh.android.core.stripLine
import org.mesh.ffi.ConnectionInfo
import org.mesh.ffi.InviteStatus
import org.mesh.ffi.HelperState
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
        helper: HelperState? = null,
    ) = ConnectionInfo(
        online = online, nodes = nodes, nodesConnected = connected, helper = helper, relays = relays, direct = direct, tor = tor,
        outbox = 0uL,
    )

    private fun line(c: ConnectionInfo, net: NetKind = NetKind.MOBILE, reach: Reachability? = null) = reachLine(c, net, reach)

    @Test
    fun problemsComeFirstAndAreNotGoodNews() {
        assertTrue(line(conn(online = false)).first.startsWith("Offline"))
        assertTrue(line(conn(), net = NetKind.NONE).first.startsWith("No internet"))
        assertTrue(line(conn(nodes = 0u, connected = 0u)).first.startsWith("Contacts can't reach you yet"))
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
        assertTrue(alone(TorState.STARTING).first.startsWith("Connecting to Tor"))
        listOf(TorState.STARTING, TorState.UNAVAILABLE, TorState.FAILED).forEach { assertFalse(alone(it).second) }
    }

    /** Every hour or two Tor publishes our address anew. Contacts get in meanwhile, so nothing changes on screen. */
    @Test
    fun publishingAnewLooksConnected() {
        val c = conn(nodes = 0u, connected = 0u, tor = TorState.RENEWING)
        assertEquals("Connected \u00b7 through Tor" to true, stripLine(c, NetKind.WIFI))
        assertEquals(line(c.copy(tor = TorState.REACHABLE)), line(c))
        assertEquals("No internet connection" to false, stripLine(c, NetKind.NONE))
    }

    /** The service's notification: the same state as the strip, without how, and never "connected" when it isn't. */
    @Test
    fun theNotificationSaysWhatTheConnectionIs() {
        val tor = conn(nodes = 0u, connected = 0u, tor = TorState.REACHABLE)
        assertEquals("Starting…", stateLine(null, NetKind.WIFI))
        assertEquals("Connected", stateLine(tor, NetKind.WIFI))
        assertEquals("Connected", stateLine(tor.copy(tor = TorState.RENEWING, relays = 2u), NetKind.MOBILE))
        assertEquals("Connecting to Tor…", stateLine(tor.copy(tor = TorState.STARTING), NetKind.WIFI))
        assertEquals("No internet connection", stateLine(tor, NetKind.NONE))
        assertEquals("Offline", stateLine(tor.copy(online = false), NetKind.WIFI))
        assertEquals("Same Wi-Fi only", stateLine(tor.copy(tor = TorState.UNAVAILABLE), NetKind.WIFI))
        assertEquals("Not connected", stateLine(tor.copy(tor = TorState.FAILED), NetKind.MOBILE))
    }

    /** Nodes that are away don't hide that contacts get in through Tor. */
    @Test
    fun torCountsWhileNodesAreAway() {
        val away = conn(connected = 0u, tor = TorState.REACHABLE)
        assertTrue(line(away).first.startsWith("Reachable through Tor"))
        assertEquals("Connected · through Tor" to true, stripLine(away, NetKind.WIFI))
        assertFalse(stripLine(conn(connected = 0u, tor = TorState.STARTING), NetKind.WIFI).second)
        assertEquals("No internet connection" to false, stripLine(away, NetKind.NONE))
    }

    /**
     * The helper runs on this very phone. With it alone, and Tor still
     * starting, the app said "Connected · via mailbox" while messages waited.
     */
    @Test
    fun ourOwnHelperIsNoConnection() {
        fun only(helper: HelperState, tor: TorState? = null) = conn(nodes = 0u, connected = 0u, helper = helper, tor = tor)
        val starting = only(HelperState.REACHABLE, TorState.STARTING)
        assertFalse(starting.connected)
        assertEquals("Connecting to Tor…" to false, stripLine(starting, NetKind.MOBILE))
        assertFalse(line(starting).second)

        listOf(HelperState.OFF, HelperState.RUNNING).forEach { h ->
            assertFalse(stripLine(only(h), NetKind.WIFI).second)
            assertFalse(line(only(h)).second)
        }
        assertTrue(line(only(HelperState.OFF)).first.startsWith("This phone's helper is off"))
        assertTrue("contacts get to it from anywhere", stripLine(only(HelperState.REACHABLE), NetKind.WIFI).second)
        assertTrue(line(only(HelperState.REACHABLE)).second)
        // Also while a node elsewhere is away: the strip, the status and the headline agree.
        val nodeAway = conn(connected = 0u, helper = HelperState.REACHABLE)
        assertTrue(stripLine(nodeAway, NetKind.WIFI).second && line(nodeAway, net = NetKind.WIFI).second)
        assertEquals("Connected · through Tor" to true, stripLine(only(HelperState.OFF, TorState.REACHABLE), NetKind.MOBILE))
    }

    /** "Same Wi-Fi" means nothing on mobile data. */
    @Test
    fun withoutTorOnlyWifiIsLeft() {
        listOf(
            conn(nodes = 0u, connected = 0u, tor = TorState.UNAVAILABLE),
            conn(nodes = 0u, connected = 0u, helper = HelperState.RUNNING),
        ).forEach { c ->
            assertTrue(stripLine(c, NetKind.WIFI).first.startsWith("Same Wi-Fi only"))
            assertTrue(stripLine(c, NetKind.MOBILE).first.startsWith("Not connected"))
            assertTrue(line(c, net = NetKind.WIFI).first.contains("same Wi-Fi"))
            assertFalse(line(c, net = NetKind.MOBILE).first.contains("same Wi-Fi"))
        }
    }

    @Test
    fun theHelperSaysWhatItWaitsFor() {
        assertTrue(helperOffLine(NodeRole.OFF, mobileData = true).contains("Settings"))
        assertTrue(helperOffLine(NodeRole.HELPER, mobileData = false).endsWith("the charger and Wi-Fi"))
        assertTrue(helperOffLine(NodeRole.HELPER, mobileData = true).endsWith("the charger and a connection"))
    }

    /** Nobody has to add a node (P13-b): with none, no line asks for one. */
    @Test
    fun nobodyIsAskedForANode() {
        (TorState.entries + null).forEach { tor ->
            val c = conn(nodes = 0u, connected = 0u, tor = tor)
            listOf(NetKind.WIFI, NetKind.MOBILE).forEach { net ->
                assertFalse(line(c, net = net).first.contains("node", ignoreCase = true))
                assertFalse(stripLine(c, net).first.contains("node", ignoreCase = true))
            }
        }
    }

    @Test
    fun waitingMessagesSayWhatTheyWaitFor() {
        assertEquals("Waiting for Bob to come online · 1 message", waitingLine(NetKind.WIFI, true, "Bob", 1, null))
        assertEquals("Not connected yet · 2 messages waiting to send", waitingLine(NetKind.MOBILE, false, "Bob", 2, InviteStatus.DELIVERED))
        assertEquals("You're offline · 1 message waiting to send", waitingLine(NetKind.NONE, false, "Bob", 1, InviteStatus.REFUSED))
        // Bob may well be online: it isn't that.
        assertEquals("Waiting for Bob to accept your request · 1 message", waitingLine(NetKind.WIFI, true, "Bob", 1, InviteStatus.DELIVERED))
        assertEquals("Your request hasn\u2019t reached Bob yet · 1 message", waitingLine(NetKind.WIFI, true, "Bob", 1, InviteStatus.ON_ITS_WAY))
        assertEquals("Bob\u2019s code no longer works · 3 messages", waitingLine(NetKind.WIFI, true, "Bob", 3, InviteStatus.REFUSED))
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
