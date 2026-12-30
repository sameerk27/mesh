package org.mesh.android.ui

import android.view.Surface
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.mesh.android.core.MediaKind
import org.mesh.android.core.Unsent
import org.mesh.android.core.VOICE_MIME
import org.mesh.android.core.messagePreview
import org.mesh.android.core.restoredDraft
import org.mesh.android.core.unsent
import org.mesh.android.ui.screens.MISSING_QUOTE
import org.mesh.android.ui.screens.Quote
import org.mesh.android.ui.screens.SMALL_SIDE
import org.mesh.android.ui.screens.canPlay
import org.mesh.android.ui.screens.findLinks
import org.mesh.android.ui.screens.mediaCount
import org.mesh.android.ui.screens.noPicture
import org.mesh.android.ui.screens.quoteFor
import org.mesh.android.ui.screens.shownWhole
import org.mesh.android.ui.screens.surfaceRotation
import org.mesh.ffi.MediaItem
import org.mesh.ffi.MessageItem
import org.mesh.ffi.MessageStatus
import org.mesh.ffi.TransferStatus

/** Links, quotes and drafts in a chat: the parts that need no screen. */
class ChatBasicsTest {
    /** What is underlined in [text], and what it opens. */
    private fun links(text: String) = findLinks(text).map { text.substring(it.start, it.end) to it.url }

    @Test
    fun addressesAreFoundWithoutThePunctuationAroundThem() {
        assertEquals(
            listOf("https://example.org/a?b=c#d" to "https://example.org/a?b=c#d"),
            links("Look: https://example.org/a?b=c#d, it's good."),
        )
        assertEquals(listOf("http://a.org/x" to "http://a.org/x"), links("(see http://a.org/x)."))
        assertEquals(listOf("https://a.org/x_(y)" to "https://a.org/x_(y)"), links("https://a.org/x_(y)"))
        assertEquals(listOf("www.example.org" to "https://www.example.org"), links("www.example.org!"))
        assertEquals("Android only knows lowercase schemes", "https://A.org/B", links("HTTPS://A.org/B").single().second)
        assertEquals(2, links("https://a.org\nhttps://b.org").size)
    }

    @Test
    fun aPhotoIsUprightHoweverThePhoneIsHeld() {
        assertEquals(listOf(0, 44, 315, 359).map { Surface.ROTATION_0 }, listOf(0, 44, 315, 359).map(::surfaceRotation))
        assertEquals("turned right", Surface.ROTATION_270, surfaceRotation(90))
        assertEquals("upside down", Surface.ROTATION_180, surfaceRotation(180))
        assertEquals("turned left", Surface.ROTATION_90, surfaceRotation(270))
        assertNull("lying flat: as it was", surfaceRotation(-1))
    }

    @Test
    fun otherTextIsNoLink() {
        for (text in listOf("ok.so what", "https://", "http://...", "www.what", "www.", "javascript:alert(1)", "xhttps://a.org", "")) {
            assertTrue(text, links(text).isEmpty())
        }
        // An invisible character ends the address: it could disguise the rest.
        assertEquals("https://a.org", links("https://a.org\u202Egro.b").single().second)
        // Someone's idea of a joke must not hang the chat.
        assertEquals("https://a.org", links("https://a.org" + ")".repeat(60_000)).single().second)
    }

    @Test
    fun aQuoteNamesWhoSaidIt() {
        val reply = message("r", contact = 1)
        assertEquals(Quote("o", "Bob", "text of o"), quoteFor(reply, message("o", contact = 1), "Bob"))
        assertEquals(Quote("o", "You", "text of o"), quoteFor(reply, message("o", contact = 1, outgoing = true), "Bob"))
        val inGroup = message("r", contact = 1, group = 5)
        assertEquals("Carol", quoteFor(inGroup, message("o", contact = 2, group = 5, sender = "Carol"), "").author)
    }

    @Test
    fun aReplyCannotQuoteAnotherChat() {
        val reply = message("r", contact = 1)
        assertEquals(MISSING_QUOTE, quoteFor(reply, null, "Bob"))
        assertEquals(MISSING_QUOTE, quoteFor(reply, message("o", contact = 2), "Bob"))
        assertEquals(MISSING_QUOTE, quoteFor(reply, message("o", contact = 1, group = 5), "Bob"))
        assertEquals(MISSING_QUOTE, quoteFor(message("r", contact = 1, group = 6), message("o", contact = 1, group = 5), ""))
    }

    @Test
    fun aFileIsPreviewedByItsName() {
        fun media(mime: String, name: String?) = message("m", contact = 1).copy(
            text = null,
            media = MediaItem(
                mime = mime, size = 1u, width = 0u, height = 0u, durationMs = 0u, fileName = name, hasThumbnail = false,
                download = TransferStatus.DONE, upload = TransferStatus.IDLE, haveBytes = 1u, uploadedBytes = 0u,
            ),
        )
        assertEquals("Notes.pdf", messagePreview(media("application/pdf", "Notes.pdf")))
        assertEquals("from an older app", "File", messagePreview(media("application/pdf", null)))
        assertEquals("Photo", messagePreview(media("image/webp", null)))
        assertEquals("GIF", messagePreview(media("image/gif", null)))
        assertEquals("Voice message", messagePreview(media(VOICE_MIME, null)))
        assertEquals("song.aac", messagePreview(media(VOICE_MIME, "song.aac")))
    }

    @Test
    fun gifsAndStickersAreShownWholeInTheChat() {
        fun shown(mime: String, side: UInt, size: ULong = 100_000u) = MediaItem(
            mime = mime, size = size, width = side, height = side / 2u, durationMs = 0u, fileName = null, hasThumbnail = true,
            download = TransferStatus.DONE, upload = TransferStatus.IDLE, haveBytes = size, uploadedBytes = 0u,
        ).shownWhole
        assertTrue(shown("image/gif", 480u))
        assertTrue("from an older app, which doesn't say how large", shown("image/gif", 0u))
        assertTrue("a sticker", shown("image/webp", 512u))
        assertFalse("a photo", shown("image/webp", 2048u))
        assertFalse(shown("image/webp", 0u))
        assertFalse("too much to hold for each one in sight", shown("image/gif", 480u, 9_000_000u))
        assertFalse(shown("video/mp4", 480u))

        assertTrue(canPlay(498, 498, SMALL_SIDE))
        assertTrue("wide", canPlay(1600, 900, SMALL_SIDE))
        assertFalse("full screen only", canPlay(1920, 1080, SMALL_SIDE))
        assertTrue(canPlay(2048, 2048, 4096))
        assertFalse("tiny as a file, 400 MB once decoded", canPlay(10_000, 10_000, 4096))
        assertFalse("nor does it wrap around", canPlay(65_535, 65_535, SMALL_SIDE))
    }

    @Test
    fun picturesFromTheKeyboardWaitTheirTurn() {
        assertNull(noPicture(editing = false, preparing = false))
        assertEquals("Finish editing the message first.", noPicture(editing = true, preparing = true))
        assertEquals("Wait until the last one is on its way.", noPicture(editing = false, preparing = true))
        assertEquals("GIF", mediaCount(listOf(MediaKind.GIF)))
        assertEquals("2 GIFs", mediaCount(listOf(MediaKind.GIF, MediaKind.GIF)))
    }

    @Test
    fun textThatCouldNotBeSentComesBack() {
        assertEquals("hello", restoredDraft("hello", ""))
        assertEquals("hello\nnext", restoredDraft("hello", "next"))
    }

    /** The chats list must not show a message as sent while it is still on this phone. */
    @Test
    fun theChatsListKnowsWhatWasNotSent() {
        fun ours(status: MessageStatus) = message("a", contact = 1, outgoing = true).copy(status = status)
        assertEquals(Unsent.WAITING, ours(MessageStatus.QUEUED).unsent())
        assertEquals(Unsent.FAILED, ours(MessageStatus.FAILED).unsent())
        for (s in listOf(MessageStatus.MAILBOX, MessageStatus.SENT, MessageStatus.DELIVERED, MessageStatus.READ)) {
            assertNull("$s left this phone", ours(s).unsent())
        }
        assertNull("theirs", message("a", contact = 1).copy(status = MessageStatus.QUEUED).unsent())
        assertNull("nothing left to send", ours(MessageStatus.FAILED).copy(isDeleted = true).unsent())
        assertNull("not a message", ours(MessageStatus.QUEUED).copy(isSystem = true).unsent())
    }

    private fun message(id: String, contact: Long, outgoing: Boolean = false, group: Long? = null, sender: String? = null) = MessageItem(
        id = id,
        contact = contact,
        outgoing = outgoing,
        text = "text of $id",
        group = group,
        senderName = sender,
        isSystem = false,
        isMedia = false,
        media = null,
        replyTo = null,
        sentAtMs = 1u,
        receivedAtMs = null,
        status = MessageStatus.DELIVERED,
    )
}
