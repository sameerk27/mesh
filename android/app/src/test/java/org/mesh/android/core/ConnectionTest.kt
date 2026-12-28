package org.mesh.android.core

import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** Asking the core for its connection costs battery, so only while somebody can see the answer. */
@OptIn(ExperimentalCoroutinesApi::class)
class ConnectionTest {
    @Test
    fun nobodyLookingMeansNoAsking() {
        assertNull(pollEvery(ui = false, notice = false))
        val screen = checkNotNull(pollEvery(ui = true, notice = false))
        assertEquals("an open screen comes first", screen, pollEvery(ui = true, notice = true))
        assertTrue("the notification can wait longer", checkNotNull(pollEvery(ui = false, notice = true)) > screen)
    }

    @Test
    fun asksAtOnceAndThenEverySoOften() = runTest {
        val every = MutableStateFlow<Long?>(null)
        var asked = 0
        backgroundScope.launch { poll(every) { asked++ } }
        fun pass(ms: Long) {
            advanceTimeBy(ms)
            runCurrent()
        }
        pass(60_000)
        assertEquals("the screen is off", 0, asked)

        every.value = 10_000L
        runCurrent()
        assertEquals("it went on: no waiting for the first answer", 1, asked)
        pass(20_000)
        assertEquals(3, asked)

        every.value = 4_000L
        runCurrent()
        assertEquals("Mesh was opened", 4, asked)
        pass(4_000)
        assertEquals(5, asked)

        every.value = null
        pass(600_000)
        assertEquals("off again", 5, asked)
    }
}
