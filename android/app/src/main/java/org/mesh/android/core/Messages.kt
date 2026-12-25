package org.mesh.android.core

import org.mesh.ffi.MessageItem
import org.mesh.ffi.MessageStatus

/** How long after sending a message we may still change it. The other phones check the same (PROTOCOL.md §5.6). */
const val CHANGE_WINDOW_MS = 2L * 24 * 3600 * 1000

/** What a message says: its text, or what is written under its photo. */
val MessageItem.words: String? get() = text ?: media?.caption

/** Our reaction to this message, if any. */
val MessageItem.ownReaction: String? get() = reactions.firstOrNull { it.contact == 0L }?.emoji

/** Ours, sent, and recent enough to delete for everyone. */
fun MessageItem.canChange(now: Long): Boolean =
    outgoing && !isSystem && !isDeleted && status != MessageStatus.FAILED && now - sentAtMs.toLong() < CHANGE_WINDOW_MS

/** The same, and it has words to change: a voice message has none. */
fun MessageItem.canEdit(now: Long): Boolean = canChange(now) && media?.isVoice != true

/** The choices for how long messages last in a chat, in seconds; 0 keeps them. */
val TIMERS = listOf(0u, 3_600u, 86_400u, 604_800u, 7_776_000u)

/** "Off", "1 day", "90 days"; in the same units as the line the core puts in the chat. */
fun timerLabel(seconds: UInt): String {
    if (seconds == 0u) return "Off"
    val (n, unit) = when {
        seconds % 604_800u == 0u -> seconds / 604_800u to "week"
        seconds % 86_400u == 0u -> seconds / 86_400u to "day"
        seconds % 3_600u == 0u -> seconds / 3_600u to "hour"
        else -> (seconds + 59u) / 60u to "minute"
    }
    return "$n $unit${if (n == 1u) "" else "s"}"
}

/** [text] on one line, from shortly before the first [words] in it. */
fun snippet(text: String, words: String, before: Int = 24): String {
    val line = text.replace(Regex("\\s+"), " ").trim()
    val at = line.indexOf(words.trim(), ignoreCase = true)
    if (at <= before) return line
    var from = at - before
    val space = line.indexOf(' ', from - 1)
    if (space in 0 until at) from = space + 1 // a whole word first
    else if (line[from].isLowSurrogate()) from-- // not through the middle of an emoji
    return "…" + line.substring(from)
}

/** Pinned chats first, the last one pinned on top; then by when something last happened in them. */
fun <T> inOrder(chats: List<T>, pinned: List<Long>, chat: (T) -> Long, at: (T) -> Long): List<T> {
    val place = pinned.withIndex().associate { (i, id) -> id to i }
    return chats.sortedWith(compareBy<T> { place[chat(it)] ?: Int.MAX_VALUE }.thenByDescending(at))
}
