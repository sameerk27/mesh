package org.mesh.android.core

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.mesh.ffi.GroupMemberItem
import org.mesh.ffi.MemberRole
import org.mesh.ffi.MentionItem
import org.mesh.ffi.MessageItem
import org.mesh.ffi.MessageStatus

/** Whom a group message means with "@", and what is offered while writing one. */
class MentionsTest {
    private fun member(key: String, name: String, id: String = "ABCD · EFGH · IJKL", isMe: Boolean = false) = GroupMemberItem(
        contact = if (isMe) null else 7L, identityKey = key, displayName = name, shortId = id, role = MemberRole.MEMBER,
        isContact = true, isMe = isMe, through = null, cutOff = false,
    )

    private fun message(text: String, vararg mentions: MentionItem) = MessageItem(
        id = "00", contact = 7L, outgoing = false, text = text, group = 1L, senderName = "Asha", isSystem = false, isMedia = false,
        media = null, replyTo = null, sentAtMs = 0uL, receivedAtMs = 0uL, status = MessageStatus.DELIVERED, mentions = mentions.toList(),
    )

    private val group = mentionables(
        listOf(member("me", "Me", isMe = true), member("sam", "Sam"), member("lee", "Sam Lee"), member("zoe", "Zoë 🎉"), member("none", " ")),
    )

    /** Who is meant, by key, and by which words. */
    private fun meant(text: String, who: List<Mentionable> = group) =
        findMentions(text, who).map { it.identityKey to text.substring(it.start.toInt(), it.end.toInt()) }

    @Test
    fun findsWholeNames() {
        assertEquals(listOf("Sam", "Sam Lee", "Zoë 🎉"), group.map { it.name })
        assertEquals(listOf("sam" to "@Sam", "zoe" to "@Zoë 🎉"), meant("@Sam, and (@Zoë 🎉)!"))
        assertEquals("the longest name", listOf("lee" to "@Sam Lee", "sam" to "@Sam"), meant("@Sam Lee @Sam Leeds"))
        assertEquals("twice is twice", 2, meant("@Sam\n@Sam").size)
        for (text in listOf("@Sammy", "me@Sam", "@sam", "Sam", "@", "@ Sam", "@Me", "")) assertEquals(text, emptyList<Any>(), meant(text))
        assertEquals(listOf("sam" to "@Sam"), meant("@@Sam"))
        assertEquals(50, meant("@Sam ".repeat(80)).size)
        assertEquals(emptyList<Any>(), meant("@Sam", emptyList()))
    }

    /** The words say which of two people it is, so a draft or a pasted text means the right one. */
    @Test
    fun tellsTwoOfTheSameNameApart() {
        val two = mentionables(listOf(member("a", "Sam", "AAAA · B · C"), member("b", "sam ", "DDDD · E · F"), member("c", "Cleo")))
        assertEquals(listOf("Cleo", "Sam (AAAA)", "sam (DDDD)"), two.map { it.name })
        assertEquals(listOf("b" to "@sam (DDDD)"), meant("@sam (DDDD) not @Sam", two))
    }

    @Test
    fun suggestsWhoFits() {
        fun suggested(text: String, cursor: Int = text.length) = suggestMentions(text, cursor, group)?.members?.map { it.identityKey }
        assertEquals(listOf("sam", "lee", "zoe"), suggested("hi @"))
        assertEquals(listOf("sam", "lee"), suggested("@sa"))
        assertEquals("by any of their names", listOf("lee"), suggested("@le"))
        assertEquals(listOf("lee"), suggested("@Sam L"))
        assertEquals("while the cursor is there", listOf("zoe"), suggested("@z and so on", 2))
        assertEquals("it could still be Sam Lee", listOf("sam", "lee"), suggested("@Sam"))
        for (text in listOf("", "hi", "@x", "a@s", "@Sam ", "@Sam Lee", "@Sam and", "@\n")) assertNull(text, suggested(text))
        assertNull(suggested("@s", 0))
        assertNull("further than the text", suggested("@s", 9))
    }

    @Test
    fun picksInTheMiddleOfAText() {
        assertEquals("@Sam " to 5, pickMention("@s", 0, 2, "Sam"))
        assertEquals("hi @Sam Lee you" to 12, pickMention("hi @sa you", 3, 6, "Sam Lee"))
        assertEquals("hi @Sam , you" to 8, pickMention("hi @sa, you", 3, 6, "Sam"))
        val (text, cursor) = pickMention("hi @sa", 3, 6, "Sam")
        assertNull("done with that", suggestMentions(text, cursor, group))
    }

    /** Somebody who changed their name since stays meant when the message is edited. */
    @Test
    fun anEditKeepsWhomItMeant() {
        val before = message("@Samuel hi", MentionItem("sam", 7L, 0u, 7u))
        val who = before.mentioned() + group
        assertEquals(listOf("sam" to "@Samuel", "sam" to "@Sam"), meant("@Samuel hello, @Sam", who))
        assertEquals("under the new name", listOf("Sam", "Sam Lee"), suggestMentions("@Sa", 3, who)?.members?.map { it.name })
        assertEquals("nonsense is left out", emptyList<Any>(), message("hi", MentionItem("sam", 7L, 0u, 9u), MentionItem("sam", 7L, 1u, 1u)).mentioned())
    }

    @Test
    fun mutedGroupsTellOnlyWhatTheyShould() {
        val forUs = message("@Me hi", MentionItem("me", 0L, 0u, 3u))
        val forSam = message("@Sam hi", MentionItem("sam", 7L, 0u, 4u))
        assertTrue(forUs.meansUs && !forSam.meansUs)
        assertTrue(tells(forSam, muted = false, tellMentions = false))
        assertFalse("muted is muted", tells(forUs, muted = true, tellMentions = false))
        assertTrue(tells(forUs, muted = true, tellMentions = true))
        assertFalse(tells(forSam, muted = true, tellMentions = true))
    }
}
