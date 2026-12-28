package org.mesh.android.core

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.mesh.ffi.NodeItem
import org.mesh.ffi.NodeKind

/** Which nodes could wake this phone by push. */
class NodesTest {
    private fun node(kind: NodeKind, alwaysOn: Boolean = true, enabled: Boolean = true) =
        NodeItem(id = 1L, addr = "/ip4/203.0.113.7/tcp/4001/p2p/x", enabled = enabled, kind = kind, alwaysOn = alwaysOn)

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
}
