package org.mesh.android.core

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.mesh.ffi.GroupMemberItem
import org.mesh.ffi.MemberRole
import org.mesh.ffi.Mention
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

    /** "@Asha" in the address of a page is not our Asha. */
    @Test
    fun addressesMeanNobody() {
        val asha = mentionables(listOf(member("asha", "Asha")))
        for (text in listOf("https://example.com/@Asha", "see www.example.com/@Asha/posts", "me@Asha")) {
            assertEquals(text, emptyList<Any>(), meant(text, asha))
            assertNull(text, suggestMentions(text, text.indexOf('@') + 1, asha))
        }
        assertEquals(listOf("asha" to "@Asha"), meant("https://example.com @Asha", asha))
    }

    /** Where words have no spaces between them, a name has none around it either. */
    @Test
    fun namesInOtherScripts() {
        val who = mentionables(listOf(member("t", "田中"), member("m", "マネージャー"), member("k", "민수"), member("s", "Sam")))
        assertEquals(listOf("t" to "@田中"), meant("明日は@田中さんと", who))
        assertEquals(listOf("m" to "@マネージャー", "s" to "@Sam"), meant("データー@マネージャーと@Samさん", who))
        assertEquals(listOf("k" to "@민수"), meant("@민수는", who))
        assertEquals("letters of a word", emptyList<Any>(), meant("привет@Sam @Samо", who))
        assertEquals(4, suggestMentions("你好@", 3, who)?.members?.size)
    }

    /** The words say which of two people it is, so a draft or a pasted text means the right one. */
    @Test
    fun tellsTwoOfTheSameNameApart() {
        val two = mentionables(listOf(member("a", "Sam", "AAAA · B · C"), member("b", "sam ", "DDDD · E · F"), member("c", "Cleo")))
        assertEquals(listOf("Cleo", "Sam (AAAA)", "sam (DDDD)"), two.map { it.name })
        assertEquals(listOf("b" to "@sam (DDDD)"), meant("@sam (DDDD) not @Sam", two))
        assertEquals("our own name is one of them", listOf("Me (ABCD)"), mentionables(listOf(member("me", "Me", isMe = true), member("x", "Me"))).map { it.name })
        // Nobody can look like somebody else with their ID.
        val fake = listOf(member("a", "Asha", "7KQ2 · B · C"), member("b", "Asha", "DDDD · E · F"), member("c", "Asha (7KQ2)", "WXYZ · G · H"))
        assertEquals(listOf("a" to "Asha (7KQ2)", "c" to "Asha (7KQ2) (WXYZ)", "b" to "Asha (DDDD)"), mentionables(fake).map { it.identityKey to it.name })
        val ground = listOf(member("a", "Asha", "7KQ2 · B · C"), member("b", "Asha", "7KQ2 · E · F"))
        assertEquals(listOf("Asha (7KQ2 · B · C)", "Asha (7KQ2 · E · F)"), mentionables(ground).map { it.name })
    }

    /** What we call somebody finds them in the list, and never gets into a message. */
    @Test
    fun ourNamesForPeopleStayHere() {
        val mum = member("mum", "Mum").copy(ownName = "Asha")
        val who = mentionables(listOf(mum, member("sam", "Sam")))
        assertEquals(listOf("Asha" to "Mum", "Sam" to null), who.map { it.name to it.known })
        for (typed in listOf("@Mu", "@Mum", "@as")) {
            val s = suggestMentions(typed, typed.length, who)!!
            assertEquals(typed, "@Asha ", pickMention(typed, s, s.members.single()).text)
        }
        assertEquals("nobody here is called that", emptyList<Any>(), meant("@Mum", who))
        // Whose names are alike goes by what everybody sees.
        val other = member("other", "Asha", "WXYZ · G · H")
        assertEquals(listOf("Asha (ABCD)", "Asha (WXYZ)"), mentionables(listOf(mum, other)).map { it.name })
    }

    private fun pick(key: String, start: Int, end: Int) = Mention(key, start.toUInt(), end.toUInt())

    /** Somebody can call themselves what others are likely to write behind a name. */
    @Test
    fun whoWasPickedStaysMeant() {
        val who = mentionables(listOf(member("asha", "Asha"), member("mallory", "Asha can you")))
        val text = "@Asha can you send it?"
        assertEquals("only by the words", listOf("mallory" to "@Asha can you"), meant(text, who))
        val (picked, _, names) = pickMention("@as", suggestMentions("@as", 3, who)!!, who.first())
        val written = names.moved(picked, text)
        assertEquals(listOf(pick("asha", 0, 5)), findMentions(text, who, written))
        assertNull("done with that", suggestMentions(text, 7, who, written))
        // The next one, too, by words or picked.
        val two = "$text @Asha can you"
        assertEquals(listOf("asha", "mallory"), findMentions(two, who, written).map { it.identityKey })
        assertEquals(listOf("asha", "asha"), findMentions(two, who, written + pick("asha", 23, 28)).map { it.identityKey })
        // Who left isn't meant, nor is a new one of that name.
        assertEquals(emptyList<Any>(), findMentions("@Asha", who.drop(1) + Mentionable("new", "Asha", 9L), listOf(pick("asha", 0, 5))))
    }

    @Test
    fun picksMoveWithTheText() {
        val text = "hi @Asha and @Sam"
        val names = listOf(pick("a", 3, 8), pick("s", 13, 17))
        fun after(now: String) = names.moved(text, now).map { it.identityKey to now.substring(it.start.toInt(), it.end.toInt()) }
        val both = listOf("a" to "@Asha", "s" to "@Sam")
        for (now in listOf(text, "$text!", "oh, $text", "hi @Asha, and @Sam", "hi @Asha@Sam", "hi 🎉@Asha and @Sam", "${text}s")) assertEquals(now, both, after(now))
        assertEquals("written into", listOf("s" to "@Sam"), after("hi @Ash and @Sam"))
        assertEquals("written into", listOf("a" to "@Asha"), after("hi @Asha and @S.am"))
        assertEquals(listOf("s" to "@Sam"), after("@Sam"))
        assertEquals(emptyList<Any>(), after(""))
        assertEquals(listOf(pick("a", 0, 5)), listOf(pick("a", 2, 7)).trimmed("  @Asha \n"))
        assertEquals(listOf(pick("a", 0, 5)), listOf(pick("a", 0, 5)).trimmed("@Asha"))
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
        fun picked(text: String, cursor: Int, key: String, before: List<Mention> = emptyList()) =
            suggestMentions(text, cursor, group, before)!!.let { s -> pickMention(text, s, s.members.first { it.identityKey == key }, before) }
        assertEquals(Picked("@Sam ", 5, listOf(pick("sam", 0, 4))), picked("@s", 2, "sam"))
        assertEquals(Picked("hi @Sam Lee you", 12, listOf(pick("lee", 3, 11))), picked("hi @sa you", 6, "lee"))
        assertEquals(Picked("hi @Sam , you", 8, listOf(pick("sam", 3, 7))), picked("hi @sa, you", 6, "sam"))
        assertEquals("instead of who was there", Picked("@Sam Lee hi", 9, listOf(pick("lee", 0, 8))), picked("@Sam Lee hi", 3, "lee"))
        assertEquals(Picked("@Sam hi", 5, listOf(pick("sam", 0, 4))), picked("@Sam Lee hi", 3, "sam", listOf(pick("lee", 0, 8))))
        val others = listOf(pick("zoe", 0, 7), pick("lee", 12, 20))
        assertEquals("the others stay", listOf(pick("zoe", 0, 7), pick("sam", 8, 12), pick("lee", 13, 21)), picked("@Zoë 🎉 @sa @Sam Lee", 11, "sam", others).picked)
    }

    /** Somebody who changed their name since stays meant when the message is edited. */
    @Test
    fun anEditKeepsWhomItMeant() {
        val before = message("@Samuel hi", MentionItem("sam", 7L, 0u, 7u))
        val who = mentionables(listOf(member("sam", "Sam"), member("lee", "Sam Lee")), before)
        assertEquals(listOf(pick("sam", 0, 7)), before.picks())
        assertEquals(listOf("sam" to "@Samuel", "sam" to "@Sam"), meant("@Samuel hello, @Sam", who))
        assertEquals("under the new name", listOf("Sam", "Sam Lee"), suggestMentions("@Sa", 3, who)?.members?.map { it.name })
        assertEquals("nonsense is left out", emptyList<Any>(), message("hi", MentionItem("sam", 7L, 0u, 9u), MentionItem("sam", 7L, 1u, 1u)).picks())
        assertEquals("who left isn't offered", listOf("Cleo"), mentionables(listOf(member("c", "Cleo")), before).map { it.name })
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
