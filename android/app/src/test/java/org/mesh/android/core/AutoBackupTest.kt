package org.mesh.android.core

import org.junit.Assert.assertEquals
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
}
