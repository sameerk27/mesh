package org.mesh.android.ui

import androidx.camera.video.VideoRecordEvent.Finalize
import java.util.Calendar
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Test
import org.mesh.android.ui.components.Ago
import org.mesh.android.ui.components.agoOf
import org.mesh.android.ui.screens.recordingProblem

class LabelsTest {
    private fun at(year: Int, month: Int, day: Int, hour: Int, minute: Int) =
        Calendar.getInstance().apply { clear(); set(year, month, day, hour, minute) }.timeInMillis

    /** Days go by the calendar, not by 24 hours, also where a year begins. */
    @Test
    fun howLongAgoADayWas() {
        val now = at(2027, Calendar.JANUARY, 1, 0, 30)
        assertEquals(Ago.TODAY, agoOf(at(2027, Calendar.JANUARY, 1, 0, 0), now))
        assertEquals(Ago.YESTERDAY, agoOf(at(2026, Calendar.DECEMBER, 31, 23, 59), now))
        assertEquals(Ago.YESTERDAY, agoOf(at(2026, Calendar.DECEMBER, 31, 0, 0), now))
        assertEquals(Ago.THIS_WEEK, agoOf(at(2026, Calendar.DECEMBER, 30, 23, 59), now))
        assertEquals(Ago.EARLIER, agoOf(at(2026, Calendar.DECEMBER, 20, 12, 0), now))
        assertEquals("a year ago is not today", Ago.EARLIER, agoOf(at(2026, Calendar.JANUARY, 1, 0, 30), now))
    }

    /** A recording that was cut short is kept; a broken one isn't. */
    @Test
    fun whichRecordingsAreKept() {
        val short = listOf(
            Finalize.ERROR_NONE, Finalize.ERROR_DURATION_LIMIT_REACHED, Finalize.ERROR_FILE_SIZE_LIMIT_REACHED,
            Finalize.ERROR_SOURCE_INACTIVE, Finalize.ERROR_INSUFFICIENT_STORAGE,
        )
        for (e in short) {
            assertNull("$e", recordingProblem(e, hasFile = true))
            assertNotNull("$e without a file", recordingProblem(e, hasFile = false))
        }
        for (e in listOf(Finalize.ERROR_NO_VALID_DATA, Finalize.ERROR_ENCODING_FAILED, Finalize.ERROR_RECORDER_ERROR, Finalize.ERROR_UNKNOWN)) {
            assertNotNull("$e", recordingProblem(e, hasFile = true))
        }
    }
}
