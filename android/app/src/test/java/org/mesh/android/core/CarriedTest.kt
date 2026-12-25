package org.mesh.android.core

import org.junit.Assert.assertEquals
import org.junit.Test

/** The app's settings go into a backup and come out of it. */
class CarriedTest {
    private class Phone(var alwaysOn: Boolean, var images: AutoDownload) {
        val settings = listOf(
            carried("always_on", { alwaysOn }) { alwaysOn = it },
            carried("images", AutoDownload.entries, { images }) { images = it },
        )
    }

    @Test
    fun aRestoredPhoneIsSetUpLikeTheOldOne() {
        val backup = HashMap<String, String>()
        Phone(alwaysOn = false, images = AutoDownload.NEVER).settings.forEach { it.save(backup::put) }
        val restored = Phone(alwaysOn = true, images = AutoDownload.ALWAYS)
        restored.settings.forEach { it.load(backup::get) }
        assertEquals(false, restored.alwaysOn)
        assertEquals(AutoDownload.NEVER, restored.images)
    }

    @Test
    fun whatTheBackupDoesNotSayStays() {
        val phone = Phone(alwaysOn = true, images = AutoDownload.WIFI)
        phone.settings.forEach { it.load { null } } // made by an older Mesh
        phone.settings.forEach { it.load { "something newer" } }
        assertEquals(true, phone.alwaysOn)
        assertEquals(AutoDownload.WIFI, phone.images)
    }
}
