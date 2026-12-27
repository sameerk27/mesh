package org.mesh.android.core

import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** The core stays online while something needs it, whatever happens to it. */
@OptIn(ExperimentalCoroutinesApi::class)
class PresenceTest {
    private class FakeCore : Networking {
        var hasNetwork = true
        var running: Boolean? = false
        var starts = 0
        var onResync: () -> Unit = {}

        override suspend fun start() {
            starts++
            running = hasNetwork
            onResync() // as the core does, however it went
            check(hasNetwork) { "no network" }
        }

        override suspend fun stop() {
            running = false
            onResync()
        }

        override suspend fun isRunning() = running
    }

    private val core = FakeCore()
    private var shownOnline = false

    private fun TestScope.presence() =
        Presence(backgroundScope, core, onUp = { shownOnline = true }, onDown = { shownOnline = false })
            .also { p -> core.onResync = { p.check() } }

    private fun TestScope.pass(ms: Long) {
        advanceTimeBy(ms)
        runCurrent()
    }

    @Test
    fun onlineWhileAnythingHoldsIt() = runTest {
        val p = presence()
        p.hold("service")
        p.hold("wake")
        runCurrent()
        assertEquals(1, core.starts)
        p.release("wake")
        runCurrent()
        assertTrue(core.running == true && shownOnline)
        p.release("service")
        runCurrent()
        assertFalse(core.running == true || shownOnline)
        pass(3_600_000)
        assertEquals(1, core.starts)
    }

    @Test
    fun aRestartOfItsOwnThatFailedIsMadeUpFor() = runTest {
        val p = presence()
        p.hold("service")
        runCurrent()

        // It restarts for a new node just when the network is gone.
        core.hasNetwork = false
        core.running = false
        p.check()
        runCurrent()
        assertEquals("one try at once, and no more until later", 2, core.starts)
        assertFalse(shownOnline)
        pass(Presence.RETRY_MIN_MS)
        assertEquals(3, core.starts)

        core.hasNetwork = true
        p.retryNow()
        runCurrent()
        assertTrue(core.running == true && shownOnline)
        pass(3_600_000)
        assertEquals("nothing to retry any more", 4, core.starts)
    }

    @Test
    fun aRestartThatWentWellChangesNothing() = runTest {
        val p = presence()
        p.hold("service")
        runCurrent()
        p.check()
        runCurrent()
        core.running = null // in the middle of one
        p.retryNow()
        runCurrent()
        assertEquals(1, core.starts)
        assertTrue(shownOnline)
    }

    @Test
    fun nobodyNeedsItAnyMore() = runTest {
        val p = presence()
        core.hasNetwork = false
        p.hold("service")
        runCurrent()
        assertEquals(1, core.starts)
        p.release("service")
        core.hasNetwork = true
        pass(3_600_000)
        assertEquals(1, core.starts)
        assertFalse(shownOnline)
    }
}
