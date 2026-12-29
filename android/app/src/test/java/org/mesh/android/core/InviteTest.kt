package org.mesh.android.core

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.mesh.ffi.InviteStatus
import org.mesh.ffi.MessageItem
import org.mesh.ffi.MessageStatus

/** Our code sent to a friend in a message, and whether they still need it. */
class InviteTest {
    private val code = "MESH1-ABCDEFGHIJKLMNOPQRSTUVWXYZ234567"

    @Test
    fun theCodeStandsAloneAtTheEnd() {
        for (back in listOf(false, true)) {
            val text = inviteText(code, back)
            assertEquals(code, text.lines().last())
            // The first code in the message is taken: the words must not look like one.
            assertFalse(text.removeSuffix(code).contains("MESH1"))
            assertTrue("names the button to press", text.contains(PASTE_CODE))
        }
    }

    @Test
    fun oneCodeIsEnough() {
        for (back in listOf(false, true)) assertFalse(inviteText(code, back).contains("your code"))
        assertTrue(inviteText(code, back = false).contains("once I accept it we can chat"))
    }

    @Test
    fun whereOurRequestStands() {
        val notes = InviteStatus.entries.map { it.note("Alice") }
        assertEquals(notes.size, notes.distinct().size)
        assertTrue(notes.all { it.contains("Alice") })
        assertTrue(InviteStatus.REFUSED.note("Alice").contains("Ask for a new one, or send them yours"))
    }

    @Test
    fun whatShowsThatTheyAddedUs() {
        assertFalse(emptyList<MessageItem>().showTheyAddedUs())
        for (s in listOf(MessageStatus.QUEUED, MessageStatus.SENT, MessageStatus.MAILBOX, MessageStatus.FAILED)) {
            assertFalse("$s", listOf(message(s)).showTheyAddedUs())
        }
        assertTrue(listOf(message(MessageStatus.DELIVERED), message(MessageStatus.QUEUED)).showTheyAddedUs())
        assertTrue(listOf(message(MessageStatus.READ)).showTheyAddedUs())
        assertTrue(listOf(message(MessageStatus.DELIVERED, outgoing = false)).showTheyAddedUs())
        // A line the app wrote itself, such as a changed timer.
        assertFalse(listOf(message(MessageStatus.DELIVERED, outgoing = false, system = true)).showTheyAddedUs())
    }

    private fun message(status: MessageStatus, outgoing: Boolean = true, system: Boolean = false) = MessageItem(
        id = "m",
        contact = 1,
        outgoing = outgoing,
        text = "hi",
        group = null,
        senderName = null,
        isSystem = system,
        isMedia = false,
        media = null,
        replyTo = null,
        sentAtMs = 1u,
        receivedAtMs = null,
        status = status,
    )
}
