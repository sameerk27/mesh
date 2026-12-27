package org.mesh.android.ui.screens

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Test
import org.mesh.ffi.Reachability
import org.mesh.ffi.TorState

/** What the helper's card says about how contacts reach it (docs/TOR_PLAN.md, T4). */
class HelperReachTest {
    @Test
    fun torIsNamedOnlyWhileItWorksOrStarts() {
        assertEquals("reachable directly and through Tor", helperReach(Reachability.PUBLIC, TorState.REACHABLE))
        assertEquals("reachable through Tor", helperReach(Reachability.UNREACHABLE, TorState.REACHABLE))
        assertEquals("reachable through Tor", helperReach(Reachability.UNKNOWN, TorState.REACHABLE))
        assertEquals("reachable through Tor", helperReach(Reachability.UNREACHABLE, TorState.RENEWING))
        assertEquals("reachable directly, starting Tor\u2026", helperReach(Reachability.PUBLIC, TorState.STARTING))
        assertEquals("starting Tor\u2026", helperReach(Reachability.UNREACHABLE, TorState.STARTING))
        assertEquals("reachable", helperReach(Reachability.PUBLIC, TorState.UNAVAILABLE))
        assertEquals("not reachable from outside", helperReach(Reachability.UNREACHABLE, TorState.FAILED))
        assertEquals("not reachable from outside", helperReach(Reachability.UNREACHABLE, null))
    }

    @Test
    fun onlyTorThatDoesNotWorkIsAProblem() {
        assertEquals("Tor unavailable on this network.", torProblem(TorState.UNAVAILABLE))
        assertNotNull(torProblem(TorState.FAILED))
        listOf(TorState.STARTING, TorState.REACHABLE, TorState.RENEWING, null).forEach { assertNull(torProblem(it)) }
    }
}
