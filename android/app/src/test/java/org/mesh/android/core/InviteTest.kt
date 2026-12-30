package org.mesh.android.core

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.mesh.ffi.ContactItem
import org.mesh.ffi.ContactStatus
import org.mesh.ffi.InviteStatus
import org.mesh.ffi.MessageItem
import org.mesh.ffi.MessageStatus

/** Our code sent to a friend in a message, and whether they still need it. */
class InviteTest {
    private val code = "MESH1-ABCDEFGHIJKLMNOPQRSTUVWXYZ234567"

    @Test
    fun theCodeStandsAloneAtTheEnd() {
        for (back in listOf(false, true)) {
            val text = inviteText(code, back, once = true)
            assertEquals(code, text.lines().last())
            // The first code in the message is taken: the words must not look like one.
            assertFalse(text.removeSuffix(code).contains("MESH1"))
            assertTrue("names the button to press", text.contains(PASTE_CODE))
        }
    }

    @Test
    fun oneCodeIsEnough() {
        for (back in listOf(false, true)) assertFalse(inviteText(code, back, once = true).contains("your code"))
        assertTrue(inviteText(code, back = false, once = true).contains("once I accept it we can chat"))
    }

    /** A code that leads to a node isn't over after one person, so the message mustn't say so. */
    @Test
    fun saysHowLongTheCodeWorks() {
        assertTrue(inviteText(code, back = false, once = true).contains("works once, within 7 days"))
        assertFalse(inviteText(code, back = false, once = false).contains("once, within"))
    }

    @Test
    fun whereOurRequestStands() {
        for (tor in TorUse.entries) {
            val notes = InviteStatus.entries.map { it.note("Alice", tor) }
            assertEquals(notes.size, notes.distinct().size)
            assertTrue(notes.all { it.contains("Alice") })
            assertTrue(InviteStatus.REFUSED.note("Alice", tor).contains("Ask for a new one, or send them yours"))
        }
    }

    /** Without Tor the request may never leave, though both are online. */
    @Test
    fun saysThatARequestNeedsTor() {
        val texts = listOf<(TorUse) -> String>(
            { InviteStatus.ON_ITS_WAY.note("Alice", it) },
            { NextStep.THEY_GET_IT.afterAdding("Alice", it) },
            { NextStep.THEY_GET_IT.afterVerifying("Alice", it) },
        )
        for (text in texts) {
            assertFalse(text(TorUse.ON).contains("Tor"))
            assertTrue(text(TorUse.OFF).contains("Turn on \u201cUse Tor when needed\u201d in Settings"))
            assertTrue(text(TorUse.NOT_IN_APP).contains("has no Tor"))
            assertFalse("that switch isn't there", text(TorUse.NOT_IN_APP).contains("Settings"))
        }
        // It got there already.
        assertFalse(InviteStatus.DELIVERED.note("Alice", TorUse.OFF).contains("Tor"))
        assertFalse(NextStep.THEY_HAVE_IT.afterAdding("Alice", TorUse.OFF).contains("Tor"))
        assertFalse(NextStep.THEY_HAVE_IT.afterVerifying("Alice", TorUse.OFF).contains("Tor"))
    }

    @Test
    fun whatIsLeftToDo() {
        assertEquals(NextStep.THEY_NEED_OUR_CODE, contact(null).nextStep())
        assertEquals(NextStep.THEY_GET_IT, contact(InviteStatus.ON_ITS_WAY).nextStep())
        assertEquals(NextStep.THEY_HAVE_IT, contact(InviteStatus.DELIVERED).nextStep())
        assertEquals(NextStep.CODE_IS_OVER, contact(InviteStatus.REFUSED).nextStep())
        // They asked us, so it doesn't matter what became of their code.
        for (invite in InviteStatus.entries + null) assertEquals(NextStep.NOTHING, contact(invite, hasUs = true).nextStep())
        for (words in listOf(NextStep::afterAdding, NextStep::afterVerifying)) {
            val all = NextStep.entries.map { words(it, "Alice", TorUse.ON) }
            assertEquals(all.size, all.distinct().size)
            assertTrue(all.all { it.contains("Alice") })
            // Only who has the request is told to wait for an answer.
            assertEquals(1, all.count { it.contains("gets a request from you") })
        }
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

    private fun contact(invite: InviteStatus?, hasUs: Boolean = false) = ContactItem(
        id = 1,
        displayName = "Alice",
        shortId = "7KQ2",
        status = ContactStatus.ACCEPTED,
        verified = false,
        addedAt = 1u,
        supportsGroups = true,
        invite = invite,
        hasUs = hasUs,
    )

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
