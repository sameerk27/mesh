package org.mesh.android.core

import java.lang.Character.UnicodeScript
import org.mesh.ffi.GroupMemberItem
import org.mesh.ffi.Mention
import org.mesh.ffi.MeshClient
import org.mesh.ffi.MessageItem

/** The core takes no more in one message. */
private const val MAX_MENTIONS = 50

/**
 * Somebody a group message can mean, and what stands after the "@" for them:
 * the [name] they chose. What we call them, [known], is for our eyes only.
 */
data class Mentionable(val identityKey: String, val name: String, val contact: Long?, val known: String? = null)

/** A name that looks as if [mentionables] had put an ID behind it. */
private val LIKE_WITH_ID = Regex("""\([0-9A-Z]{4}( · [0-9A-Z]{4})*\)$""")

/**
 * Everyone in a group but us, no two alike. Members of the same name have the
 * start of their ID behind it: then the words alone say who is meant, also in
 * a draft, and to whoever reads them. The names used in [before], a message
 * that is being changed, come first: they may be old ones by now.
 */
fun mentionables(members: List<GroupMemberItem>, before: MessageItem? = null): List<Mentionable> {
    // Everyone in the group reads it, so never what we call them.
    fun nameOf(m: GroupMemberItem) = (m.ownName ?: m.displayName).trim()
    fun alike(names: List<String>) = names.groupingBy { it.lowercase() }.eachCount()
    val named = alike(members.map(::nameOf))
    val short = members.filter { !it.isMe && nameOf(it).isNotEmpty() }.associateWith { m ->
        val name = nameOf(m)
        if (named.getValue(name.lowercase()) > 1 || LIKE_WITH_ID.containsMatchIn(name)) "$name (${m.shortId.take(4)})" else name
    }
    // The start of an ID can be made to match; all of it can't.
    val shown = alike(short.values.toList())
    val now = short.map { (m, name) ->
        Mentionable(m.identityKey, if (shown.getValue(name.lowercase()) > 1) "${nameOf(m)} (${m.shortId})" else name, m.contact, m.displayName.takeIf { m.ownName != null })
    }.sortedBy { it.name.lowercase() }
    val used = before?.pieces().orEmpty().map { Mentionable(it.identityKey, before?.words.orEmpty().substring(it.start.toInt() + 1, it.end.toInt()), it.contact) }
    return used.filter { old -> now.any { it.identityKey == old.identityKey } } + now
}

/** The pieces of this message's text that mean somebody. */
private fun MessageItem.pieces() = words.orEmpty().let { text -> mentions.filter { it.start < it.end && it.end.toInt() <= text.length } }

/** Whom this message means, as if they had just been picked, for changing it. */
fun MessageItem.picks(): List<Mention> = pieces().map { Mention(it.identityKey, it.start, it.end) }

/**
 * Where [text] means somebody of [who]. First, whoever was [picked]: who that
 * is doesn't depend on the words, nor does somebody else take their place once
 * they left. Else whoever has the name behind an "@", as whole words. The
 * longest name counts, so "@Sam Lee" isn't Sam; of two equal ones, the first.
 */
fun findMentions(text: String, who: List<Mentionable>, picked: List<Mention> = emptyList()): List<Mention> {
    if (who.isEmpty() || '@' !in text) return emptyList()
    val longest = who.sortedByDescending { it.name.length }
    val links = findLinks(text)
    fun named(at: Int): Mention? {
        if (!opens(text, at, links)) return null
        val m = longest.firstOrNull {
            val end = at + 1 + it.name.length
            text.startsWith(it.name, at + 1) && !inWord(text, end) && picked.none { p -> p.start.toInt() in at until end }
        } ?: return null
        return Mention(m.identityKey, at.toUInt(), (at + 1 + m.name.length).toUInt())
    }
    val found = mutableListOf<Mention>()
    var at = text.indexOf('@')
    while (at >= 0 && found.size < MAX_MENTIONS) {
        val pick = picked.firstOrNull { it.start.toInt() == at }
        val m = pick ?: named(at)
        if (m != null && (pick == null || who.any { it.identityKey == pick.identityKey })) found += m
        at = text.indexOf('@', m?.end?.toInt() ?: (at + 1))
    }
    return found
}

/** Whether a name can follow the "@" at [at]: not in sam@example.org, nor in a web address. */
private fun opens(text: String, at: Int, links: List<Link>) =
    !(at > 0 && spaced(text[at - 1])) && links.none { at in it.start until it.end }

/** Whether a word goes on at [at]. */
private fun inWord(text: String, at: Int) = at in 1 until text.length && spaced(text[at - 1]) && spaced(text[at])

/** Scripts that write words without spaces between them, or endings right behind a name. */
private val UNSPACED = setOf(
    UnicodeScript.HAN, UnicodeScript.HIRAGANA, UnicodeScript.KATAKANA, UnicodeScript.BOPOMOFO, UnicodeScript.HANGUL,
    UnicodeScript.THAI, UnicodeScript.LAO, UnicodeScript.KHMER, UnicodeScript.MYANMAR, UnicodeScript.TIBETAN,
    UnicodeScript.COMMON, // the long vowel sign of Japanese
)

/** A digit, or a letter of a script that puts spaces between words. */
private fun spaced(c: Char) = c.isDigit() || (c.isLetter() && UnicodeScript.of(c.code) !in UNSPACED)

/**
 * These pieces of [before], where they are once it says [after]. One that was
 * changed itself is only text from then on.
 */
fun List<Mention>.moved(before: String, after: String): List<Mention> {
    if (isEmpty() || before == after) return this
    val same = before.commonPrefixWith(after).length
    val rest = minOf(before.commonSuffixWith(after).length, minOf(before.length, after.length) - same)
    return replaced(same, before.length - rest, after.length - before.length)
}

/** The same if what stood [from] until [until] was replaced, and the text is longer [by] so much. */
private fun List<Mention>.replaced(from: Int, until: Int, by: Int): List<Mention> = mapNotNull {
    when {
        it.end.toInt() <= from -> it
        it.start.toInt() >= until -> Mention(it.identityKey, (it.start.toInt() + by).toUInt(), (it.end.toInt() + by).toUInt())
        else -> null
    }
}

/** These pieces of [text], in the text without the space around it. */
fun List<Mention>.trimmed(text: String): List<Mention> = moved(text, text.trimStart()).moved(text.trimStart(), text.trim())

/** Whom the "@" at [at] could mean. Picking one replaces what is there [until] now. */
data class Suggested(val at: Int, val until: Int, val members: List<Mentionable>)

/** Who of [who] fits the name being written right before [cursor]; null if none is, or it is complete. */
fun suggestMentions(text: String, cursor: Int, who: List<Mentionable>, picked: List<Mention> = emptyList()): Suggested? {
    if (cursor !in 1..text.length) return null
    val at = text.lastIndexOf('@', cursor - 1)
    if (at < 0 || !opens(text, at, findLinks(text)) || picked.any { at in it.start.toInt() until it.end.toInt() && it.end.toInt() <= cursor }) return null
    val typed = text.substring(at + 1, cursor)
    if ('\n' in typed) return null
    // "@Sam " is done, but "@Sam L" may become Sam Lee.
    val done = findMentions(text, who, picked).firstOrNull { it.start.toInt() == at }?.end?.toInt() ?: 0
    if (done in 1 until cursor && text.substring(done, cursor).isBlank()) return null
    // Of somebody who has another name by now, the new one.
    fun begins(name: String) = name.startsWith(typed, true) || name.contains(" $typed", true)
    val fits = who.associateBy { it.identityKey }.values.filter { begins(it.name) || (it.known != null && begins(it.known)) }
    return if (fits.isEmpty() || fits.singleOrNull()?.name == typed) null else Suggested(at, maxOf(done, cursor), fits)
}

/** A text in which somebody was picked: where one goes on writing, and everyone who was. */
data class Picked(val text: String, val cursor: Int, val picked: List<Mention>)

/** [text] once [who] was picked from [s], after whoever was [picked] before. */
fun pickMention(text: String, s: Suggested, who: Mentionable, picked: List<Mention> = emptyList()): Picked {
    val end = s.at + 1 + who.name.length
    val said = text.substring(0, s.at) + "@" + who.name + " " + text.substring(s.until).removePrefix(" ")
    val others = picked.replaced(s.at, s.until, said.length - text.length)
    return Picked(said, end + 1, (others + Mention(who.identityKey, s.at.toUInt(), end.toUInt())).sortedBy { it.start })
}

/**
 * Whom [text], written in [chat], means; nobody in a chat of two. [picked]
 * are pieces of it. [before] is the message it replaces.
 */
fun MeshClient.meant(chat: Long, text: String, picked: List<Mention> = emptyList(), before: MessageItem? = null): List<Mention> =
    if (chat >= 0 || '@' !in text) emptyList()
    else findMentions(text, mentionables(groupMembers(-chat), before), picked)

/** It is for us in particular. */
val MessageItem.meansUs: Boolean get() = mentions.any { it.contact == 0L }

/** Whether a new message in a group that may be [muted] is worth a notification. */
fun tells(m: MessageItem, muted: Boolean, tellMentions: Boolean): Boolean = !muted || (tellMentions && m.meansUs)
