package org.mesh.android.core

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** Which automatic backups go when a new one is there, and when Chats suggests making one. */
class AutoBackupTest {
    private val ours = "mesh-auto-7f3a-"

    @Test
    fun theOldestOfOursGo() {
        val names = listOf(
            "${ours}2026-12-23-0300.meshbackup",
            "${ours}2026-12-25-0301.meshbackup",
            "${ours}2026-12-22-0259.meshbackup",
            "${ours}2026-12-24-0300.meshbackup",
        )
        assertEquals(
            listOf("${ours}2026-12-23-0300.meshbackup", "${ours}2026-12-22-0259.meshbackup"),
            oldBackups(names, ours, 2),
        )
        assertEquals(emptyList<String>(), oldBackups(names, ours, 4))
    }

    @Test
    fun nothingElseInTheFolderIsTouched() {
        val names = listOf(
            "mesh-auto-0b1c-2020-01-01-0000.meshbackup", // another phone's
            "mesh-backup-2020-01-01.meshbackup", // made by hand
            "holiday.jpg",
            "${ours}notes.txt",
        )
        assertEquals(emptyList<String>(), oldBackups(names, ours, 0))
    }

    @Test
    fun theReminderWaitsForAContactAndEndsWithABackup() {
        val now = 1_798_000_000_000L
        val day = 24L * 60 * 60 * 1000
        fun remind(hasContacts: Boolean = true, backedUp: Boolean = false, putOff: Long = 0L) =
            remindBackup(hasContacts, backedUp, putOff, now)
        assertTrue(remind())
        assertFalse("nobody to lose yet", remind(hasContacts = false))
        assertFalse(remind(backedUp = true))
        assertFalse("just put off", remind(putOff = now))
        assertFalse(remind(putOff = now - 29 * day))
        assertTrue("a month later", remind(putOff = now - 30 * day))
        assertTrue("the clock was set back", remind(putOff = now + day))
    }
}
