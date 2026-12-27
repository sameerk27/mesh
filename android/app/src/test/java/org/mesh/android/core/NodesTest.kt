package org.mesh.android.core

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.mesh.ffi.MeshException
import org.mesh.ffi.NodeItem
import org.mesh.ffi.NodeKind

/** What the nodes this phone uses are good for: groups, and push wake-ups. */
class NodesTest {
    private fun node(kind: NodeKind, alwaysOn: Boolean = true, enabled: Boolean = true) =
        NodeItem(id = 1L, addr = "/ip4/203.0.113.7/tcp/4001/p2p/x", enabled = enabled, kind = kind, alwaysOn = alwaysOn)

    /** The same rule as the core's `make_group_card`: it refuses only when there is none at all. */
    @Test
    fun anyNodeInUseIsEnoughForGroups() {
        assertFalse(emptyList<NodeItem>().canHoldMail())
        assertFalse(listOf(node(NodeKind.ADDED, enabled = false)).canHoldMail())
        assertTrue("this phone's own helper", listOf(node(NodeKind.OWN, alwaysOn = false)).canHoldMail())
        assertTrue("a contact's phone", listOf(node(NodeKind.CONTACT, alwaysOn = false)).canHoldMail())
    }

    @Test
    fun onlyAServerCouldSendPush() {
        assertFalse(emptyList<NodeItem>().canSendPush())
        assertFalse("our own helper", listOf(node(NodeKind.OWN, alwaysOn = false)).canSendPush())
        assertFalse("our spare phone", listOf(node(NodeKind.PAIRED)).canSendPush())
        assertFalse("a contact's phone", listOf(node(NodeKind.CONTACT, alwaysOn = false)).canSendPush())
        assertFalse("switched off", listOf(node(NodeKind.ADDED, enabled = false)).canSendPush())
        assertTrue(listOf(node(NodeKind.ADDED)).canSendPush())
        assertTrue("a contact's server", listOf(node(NodeKind.OWN, alwaysOn = false), node(NodeKind.CONTACT)).canSendPush())
    }

    /** Waiting for Tor doesn't help a group, and a contact's code doesn't need a node. */
    @Test
    fun aMissingNodeIsNamedOnlyForGroups() {
        val e = MeshException.NoNode("add a community node first")
        assertTrue(e.groupMessage().startsWith("Groups need a node"))
        assertFalse(e.groupMessage().contains("Tor"))
        assertFalse(e.userMessage().contains("node"))
        assertEquals("Storage problem: disk full.", MeshException.Storage("disk full").groupMessage())
    }
}
