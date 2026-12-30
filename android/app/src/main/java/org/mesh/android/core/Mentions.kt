package org.mesh.android.core

import org.mesh.ffi.GroupMemberItem
import org.mesh.ffi.Mention
import org.mesh.ffi.MeshClient
import org.mesh.ffi.MessageItem

/** The core takes no more in one message. */
private const val MAX_MENTIONS = 50

/** Somebody a group message can mean, and what stands after the "@" for them. */
data class Mentionable(val identityKey: String, val name: String, val contact: Long?)

/**
 * Everyone in a group but us. Two of the same name have the start of their ID
 * behind it: then the words alone say who is meant, also in a draft, and to
 * whoever reads them.
 */
fun mentionables(members: List<GroupMemberItem>): List<Mentionable> {
    fun nameOf(m: GroupMemberItem) = m.displayName.trim()
    val others = members.filter { !it.isMe && nameOf(it).isNotEmpty() }
    val named = others.groupingBy { nameOf(it).lowercase() }.eachCount()
    return others.map { m ->
        val name = nameOf(m)
        Mentionable(m.identityKey, if (named.getValue(name.lowercase()) > 1) "$name (${m.shortId.take(4)})" else name, m.contact)
    }.sortedBy { it.name.lowercase() }
}

/** Whom this message means already, by the names it uses: they may have another one now. */
fun MessageItem.mentioned(): List<Mentionable> {
    val text = words ?: return emptyList()
    return mentions.filter { it.start < it.end && it.end.toInt() <= text.length }
        .map { Mentionable(it.identityKey, text.substring(it.start.toInt() + 1, it.end.toInt()), it.contact) }
}

/**
 * Where [text] means somebody of [who]: "@" and their name, as whole words.
 * The longest name counts, so "@Sam Lee" isn't Sam; of two equal ones, the
 * first in [who].
 */
fun findMentions(text: String, who: List<Mentionable>): List<Mention> {
    if (who.isEmpty() || '@' !in text) return emptyList()
    val longest = who.sortedByDescending { it.name.length }
    val found = mutableListOf<Mention>()
    var at = text.indexOf('@')
    while (at >= 0 && found.size < MAX_MENTIONS) {
        val m = if (inWord(text, at)) null else longest.firstOrNull {
            text.startsWith(it.name, at + 1) && text.getOrNull(at + 1 + it.name.length)?.isLetterOrDigit() != true
        }
        val end = at + 1 + (m?.name?.length ?: 0)
        if (m != null) found += Mention(m.identityKey, at.toUInt(), end.toUInt())
        at = text.indexOf('@', end)
    }
    return found
}

/** An address like sam@example.org means nobody. */
private fun inWord(text: String, at: Int) = at > 0 && text[at - 1].isLetterOrDigit()

/** Whom the "@" at [at] could mean, with what is written after it so far. */
data class Suggested(val at: Int, val members: List<Mentionable>)

/** Who of [who] fits the name being written right before [cursor]; null if none is, or it is complete. */
fun suggestMentions(text: String, cursor: Int, who: List<Mentionable>): Suggested? {
    if (cursor !in 1..text.length) return null
    val at = text.lastIndexOf('@', cursor - 1)
    if (at < 0 || inWord(text, at)) return null
    val typed = text.substring(at + 1, cursor)
    if ('\n' in typed || findMentions(text, who).any { it.start.toInt() == at && it.end.toInt() < cursor }) return null
    // Of somebody who has another name by now, the new one.
    val fits = who.associateBy { it.identityKey }.values.filter { it.name.startsWith(typed, true) || it.name.contains(" $typed", true) }
    return if (fits.isEmpty() || fits.singleOrNull()?.name == typed) null else Suggested(at, fits)
}

/** [text] once [name] was picked for what stands between the "@" at [at] and [cursor], and where one goes on writing. */
fun pickMention(text: String, at: Int, cursor: Int, name: String): Pair<String, Int> {
    val said = text.substring(0, at) + "@" + name + " "
    return said + text.substring(cursor).removePrefix(" ") to said.length
}

/**
 * Whom [text], written in [chat], means; nobody in a chat of two. [before] is
 * the message it replaces.
 */
fun MeshClient.meant(chat: Long, text: String, before: MessageItem? = null): List<Mention> =
    if (chat >= 0 || '@' !in text) emptyList()
    else findMentions(text, before?.mentioned().orEmpty() + mentionables(groupMembers(-chat)))

/** It is for us in particular. */
val MessageItem.meansUs: Boolean get() = mentions.any { it.contact == 0L }

/** Whether a new message in a group that may be [muted] is worth a notification. */
fun tells(m: MessageItem, muted: Boolean, tellMentions: Boolean): Boolean = !muted || (tellMentions && m.meansUs)
