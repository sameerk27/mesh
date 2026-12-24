package org.mesh.android.ui

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.mesh.android.core.CHANGE_WINDOW_MS
import org.mesh.android.core.TIMERS
import org.mesh.android.core.VOICE_MIME
import org.mesh.android.core.canChange
import org.mesh.android.core.canEdit
import org.mesh.android.core.inOrder
import org.mesh.android.core.messagePreview
import org.mesh.android.core.ownReaction
import org.mesh.android.core.snippet
import org.mesh.android.core.timerLabel
import org.mesh.android.core.words
import org.mesh.android.ui.screens.foundIn
import org.mesh.android.ui.screens.reactionSummary
import org.mesh.ffi.MediaItem
import org.mesh.ffi.MessageItem
import org.mesh.ffi.MessageStatus
import org.mesh.ffi.ReactionItem
import org.mesh.ffi.TransferStatus

/** What happens to messages after they were sent, and how chats are found and ordered. */
class ChangesTest {
    private val sent = 1_000_000_000L

    @Test
    fun onlyOurRecentMessagesCanBeChanged() {
        val m = message(text = "hi", outgoing = true)
        assertTrue(m.canChange(sent) && m.canEdit(sent))
        assertTrue(m.canChange(sent + CHANGE_WINDOW_MS - 1))
        assertFalse("two days are over", m.canChange(sent + CHANGE_WINDOW_MS))
        assertFalse("theirs", message(text = "hi").canChange(sent))
        assertFalse("never left", message(text = "hi", outgoing = true, status = MessageStatus.FAILED).canChange(sent))
        assertFalse("already gone", message(outgoing = true, deleted = true).canChange(sent))
        assertFalse(message(text = "Ann joined", outgoing = true, system = true).canChange(sent))
    }

    @Test
    fun aPhotosCaptionCanBeEditedButNotAVoiceMessage() {
        assertTrue(message(media = media("image/webp"), outgoing = true).canEdit(sent))
        val voice = message(media = media(VOICE_MIME), outgoing = true)
        assertTrue(voice.canChange(sent))
        assertFalse(voice.canEdit(sent))
    }

    @Test
    fun previewsSayWhatIsThere() {
        assertEquals("This message was deleted", messagePreview(message(deleted = true)))
        assertEquals("You deleted this message", messagePreview(message(outgoing = true, deleted = true)))
        assertEquals("Photo", messagePreview(message(media = media("image/webp"))))
        assertEquals("Photo: The beach", messagePreview(message(media = media("image/webp", caption = "The beach"))))
        assertEquals("a.pdf: Read this", messagePreview(message(media = media("application/pdf", "a.pdf", "Read this"))))
    }

    @Test
    fun wordsAreTheTextOrTheCaption() {
        assertEquals("hi", message(text = "hi").words)
        assertEquals("The beach", message(media = media("image/webp", caption = "The beach")).words)
        assertNull(message(media = media("image/webp")).words)
    }

    @Test
    fun reactionsAreSummedUp() {
        val r = listOf(ReactionItem(1, "Ann", "😂"), ReactionItem(2, "Bo", "👍"), ReactionItem(0, "", "👍"))
        assertEquals("👍😂 3", reactionSummary(r))
        assertEquals("👍", reactionSummary(r.takeLast(1)))
        assertEquals("👍", message(text = "hi", reactions = r).ownReaction)
        assertNull(message(text = "hi", reactions = r.take(2)).ownReaction)
        val many = listOf("1", "2", "3", "4", "5").mapIndexed { i, e -> ReactionItem(i + 1L, "", e) }
        assertEquals("only four kinds fit", "1234 5", reactionSummary(many))
    }

    @Test
    fun timersAreSaidInWords() {
        assertEquals(listOf("Off", "1 hour", "1 day", "1 week", "90 days"), TIMERS.map { timerLabel(it) })
        assertEquals("5 minutes", timerLabel(300u))
        assertEquals("2 weeks", timerLabel(1_209_600u))
    }

    @Test
    fun aSnippetStartsNearTheMatch() {
        assertEquals("short text", snippet("short text", "text"))
        val long = "one two three four five six seven eight nine ten"
        assertEquals("…five six seven eight nine ten", snippet(long, "nine"))
        assertEquals("on one line", snippet("on\n one\tline", "line"))
        assertEquals("not in it: from the start", long, snippet(long, "eleven"))
        // 🎉 is two characters: the cut must not leave half of it.
        val cut = snippet("x".repeat(9) + "🎉" + "y".repeat(23) + "word", "word")
        assertFalse(cut[1].isLowSurrogate())
        assertTrue(cut.endsWith("word"))
    }

    @Test
    fun aResultShowsThePartThatMatched() {
        val m = message(media = media("application/pdf", "Rent 2026.pdf", "Read this"))
        assertEquals("Read this", foundIn(m, "read"))
        assertEquals("Rent 2026.pdf", foundIn(m, "rent"))
    }

    @Test
    fun pinnedChatsComeFirst() {
        val at = mapOf(1L to 10L, 2L to 30L, 3L to 20L, -1L to 5L)
        assertEquals(listOf(2L, 3L, 1L, -1L), inOrder(at.keys.toList(), emptyList(), { it }, { at.getValue(it) }))
        assertEquals("the last one pinned is on top", listOf(-1L, 1L, 2L, 3L), inOrder(at.keys.toList(), listOf(-1L, 1L), { it }, { at.getValue(it) }))
    }

    private fun media(mime: String, name: String? = null, caption: String? = null) = MediaItem(
        mime = mime, size = 1u, width = 1u, height = 1u, durationMs = 0u, fileName = name, hasThumbnail = false,
        download = TransferStatus.DONE, upload = TransferStatus.IDLE, haveBytes = 0u, uploadedBytes = 0u, caption = caption,
    )

    private fun message(
        text: String? = null,
        media: MediaItem? = null,
        outgoing: Boolean = false,
        system: Boolean = false,
        deleted: Boolean = false,
        status: MessageStatus = MessageStatus.DELIVERED,
        reactions: List<ReactionItem> = emptyList(),
    ) = MessageItem(
        id = "m",
        contact = 1,
        outgoing = outgoing,
        text = text,
        group = null,
        senderName = null,
        isSystem = system,
        isMedia = media != null,
        media = media,
        replyTo = null,
        sentAtMs = sent.toULong(),
        receivedAtMs = null,
        status = status,
        isDeleted = deleted,
        reactions = reactions,
    )
}
