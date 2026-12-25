package org.mesh.android.core

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.mesh.ffi.MediaItem
import org.mesh.ffi.MeshException
import org.mesh.ffi.TransferStatus

/** Error sentences shown to the user, and the auto-download rules (screen 6). */
class MessagesAndRulesTest {
    @Test
    fun coreErrorsReadAsSentences() {
        assertEquals("No such contact.", MeshException.NotFound("no such contact").userMessage())
        assertEquals("Network problem: timed out.", MeshException.Network("timed out").userMessage())
        assertEquals("Storage problem: disk full.", MeshException.Storage("disk full").userMessage())
        assertEquals(
            "This phone can't be reached yet. Wait for Tor to connect. Groups also need a node to hold their mail: see Network, Advanced.",
            MeshException.NoNode("add a community node first").userMessage(),
        )
        assertEquals("That file is too large.", MediaTooLargeException("That file is too large").userMessage())
        assertEquals("Boom.", RuntimeException("boom").userMessage())
    }

    @Test
    fun sentencesKeepTheirOwnEndingAndSkipBlanks() {
        assertEquals("Try again?", "try again?".asSentence())
        assertEquals("Done!", "  done! ".asSentence())
        assertEquals("", "   ".asSentence())
    }

    @Test
    fun theStartupWaitIsRecognised() {
        assertTrue(MeshException.Internal("Mesh is starting; try again in a moment").isStarting())
        assertFalse(MeshException.Internal("starting Mesh failed: x").isStarting())
    }

    @Test
    fun defaultRulesFollowTheNetwork() {
        val rules = MediaRules()
        assertTrue("photos on mobile data", rules.allows(media("image/webp"), NetKind.MOBILE))
        assertFalse("videos wait for Wi-Fi", rules.allows(media("video/mp4"), NetKind.MOBILE))
        assertTrue(rules.allows(media("video/mp4"), NetKind.WIFI))
        assertTrue("voice messages go with photos", rules.allows(media(VOICE_MIME), NetKind.MOBILE))
        assertFalse("a sound file is a file", rules.allows(media(VOICE_MIME).copy(fileName = "song.aac"), NetKind.WIFI))
        assertFalse("files always wait for a tap", rules.allows(media("application/pdf"), NetKind.WIFI))
        assertFalse("nothing without a network", rules.allows(media("image/webp"), NetKind.NONE))
    }

    @Test
    fun eachRuleMeansWhatItSays() {
        assertFalse(AutoDownload.NEVER.allows(NetKind.WIFI))
        assertTrue(AutoDownload.WIFI.allows(NetKind.WIFI))
        assertFalse(AutoDownload.WIFI.allows(NetKind.OTHER))
        assertTrue(AutoDownload.ALWAYS.allows(NetKind.OTHER))
        assertFalse(AutoDownload.ALWAYS.allows(NetKind.NONE))
    }

    private fun media(mime: String) = MediaItem(
        mime = mime,
        size = 1_000uL,
        width = 0u,
        height = 0u,
        durationMs = 0u,
        fileName = null,
        hasThumbnail = false,
        download = TransferStatus.IDLE,
        upload = TransferStatus.IDLE,
        haveBytes = 0uL,
        uploadedBytes = 0uL,
    )
}
