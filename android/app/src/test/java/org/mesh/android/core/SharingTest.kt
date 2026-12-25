package org.mesh.android.core

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.mesh.android.ui.screens.mediaCount
import org.mesh.android.ui.screens.sharedSummary
import org.mesh.ffi.MediaItem
import org.mesh.ffi.MessageItem
import org.mesh.ffi.MessageStatus
import org.mesh.ffi.TransferStatus

/** What may be forwarded, and what another app may hand to Mesh. */
class SharingTest {
    private val us = "org.mesh.android"

    @Test
    fun otherAppsCannotShareOurOwnFiles() {
        assertTrue(mayShare("content", "media", us))
        assertTrue(mayShare("CONTENT", "com.example.files", us))
        assertTrue("another user's gallery", mayShare("content", "10@media", us))
        assertTrue("only looks like ours", mayShare("content", "org.mesh.androidx.files", us))

        assertFalse("a path could lead into our storage", mayShare("file", "", us))
        assertFalse(mayShare("file", null, us))
        assertFalse(mayShare("content", us, us))
        assertFalse(mayShare("content", "org.mesh.android.androidx-startup", us))
        assertFalse(mayShare("content", "0@Org.Mesh.Android.files", us))
        assertFalse(mayShare("content", null, us))
        assertFalse(mayShare(null, "media", us))
        assertFalse(mayShare("https", "example.org", us))
    }

    @Test
    fun onlyWhatThisPhoneHasIsForwarded() {
        assertTrue(message(text = "hi").canForward)
        assertFalse(message(text = " ").canForward)
        assertFalse(message(text = "Ann joined", system = true).canForward)
        assertTrue(message(media = TransferStatus.DONE).canForward)
        assertFalse("not downloaded yet", message(media = TransferStatus.IDLE).canForward)
        assertFalse(message(media = TransferStatus.PENDING).canForward)
        assertTrue("we sent it, so we have it", message(media = TransferStatus.IDLE, outgoing = true).canForward)
    }

    @Test
    fun theSummaryNamesWhatIsSent() {
        assertEquals("hello", sharedSummary("hello", emptyList()))
        assertEquals("a.pdf", sharedSummary(null, listOf("a.pdf")))
        assertEquals("1 file\nlook", sharedSummary("look", listOf(null)))
        assertEquals("3 files: a.pdf, b.jpg", sharedSummary(null, listOf("a.pdf", null, "b.jpg")))
        assertEquals("2 files", sharedSummary(null, listOf(null, null)))
    }

    @Test
    fun aMixOfMediaIsCounted() {
        assertEquals("photo", mediaCount(listOf(MediaKind.IMAGE)))
        assertEquals("3 videos", mediaCount(List(3) { MediaKind.VIDEO }))
        assertEquals("2 items", mediaCount(listOf(MediaKind.IMAGE, MediaKind.FILE)))
    }

    private fun message(text: String? = null, media: TransferStatus? = null, outgoing: Boolean = false, system: Boolean = false) = MessageItem(
        id = "m",
        contact = 1,
        outgoing = outgoing,
        text = text,
        group = null,
        senderName = null,
        isSystem = system,
        isMedia = media != null,
        media = media?.let {
            MediaItem(
                mime = "image/webp", size = 1u, width = 1u, height = 1u, durationMs = 0u, fileName = null, hasThumbnail = false,
                download = it, upload = TransferStatus.IDLE, haveBytes = 0u, uploadedBytes = 0u,
            )
        },
        replyTo = null,
        sentAtMs = 1u,
        receivedAtMs = null,
        status = MessageStatus.DELIVERED,
    )
}
