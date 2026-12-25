package org.mesh.android.ui.screens

import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.unit.sp

/** A web address in a message: characters [start] until [end], opened as [url]. */
internal data class Link(val start: Int, val end: Int, val url: String)

// No invisible characters: they could make an address read as another one.
private val LINK = Regex("""\b(?:https?://|www\.)[^\s<>"\p{Cc}\p{Cf}]+""", RegexOption.IGNORE_CASE)
private const val AFTER_LINK = ".,;:!?'*…’”»"

/**
 * The web addresses in [text]: those written with http(s):// or www., so
 * nothing else in a sentence turns into a link by surprise. Punctuation after
 * an address isn't part of it, nor is a bracket it doesn't open.
 */
internal fun findLinks(text: String): List<Link> = LINK.findAll(text).mapNotNull { m ->
    val v = m.value
    var round = v.count { it == ')' } - v.count { it == '(' }
    var square = v.count { it == ']' } - v.count { it == '[' }
    var n = v.length
    while (n > 0) {
        when (v[n - 1]) {
            in AFTER_LINK -> {}
            ')' -> if (round-- <= 0) break
            ']' -> if (square-- <= 0) break
            else -> break
        }
        n--
    }
    val shown = v.substring(0, n)
    val scheme = shown.substringBefore("://", "").lowercase()
    val rest = if (scheme.isEmpty()) shown else shown.substring(scheme.length + 3)
    val host = rest.takeWhile { it !in "/?#" }
    when {
        host.none { it.isLetterOrDigit() } -> null
        scheme.isEmpty() && host.count { it == '.' } < 2 -> null // "www." and one word
        else -> Link(m.range.first, m.range.first + n, "${scheme.ifEmpty { "https" }}://$rest")
    }
}.toList()

/**
 * Message text with [links] underlined. A tap on one opens it; a tap anywhere
 * else and a long press do what they do on the rest of the bubble. (Compose's
 * own link annotations would swallow the long press.)
 */
@Composable
internal fun LinkedText(
    text: String,
    links: List<Link>,
    color: Color,
    onOpen: (Link) -> Unit,
    onTap: (() -> Unit)?,
    onLongPress: (() -> Unit)?,
) {
    var layout by remember { mutableStateOf<TextLayoutResult?>(null) }
    val openLink by rememberUpdatedState(onOpen)
    val tap by rememberUpdatedState(onTap)
    val longPress by rememberUpdatedState(onLongPress)
    val styled = remember(text, links) {
        buildAnnotatedString {
            append(text)
            links.forEach { addStyle(SpanStyle(textDecoration = TextDecoration.Underline), it.start, it.end) }
        }
    }
    Text(
        styled, color = color, fontSize = 15.sp, lineHeight = 21.sp,
        onTextLayout = { layout = it },
        modifier = Modifier.pointerInput(links) {
            detectTapGestures(
                onLongPress = { longPress?.invoke() },
                onTap = { at ->
                    val link = layout?.characterAt(at)?.let { c -> links.firstOrNull { c >= it.start && c < it.end } }
                    if (link != null) openLink(link) else tap?.invoke()
                },
            )
        },
    )
}

/** The character drawn at [at], or null beside or below the text. */
private fun TextLayoutResult.characterAt(at: Offset): Int? {
    val line = getLineForVerticalPosition(at.y)
    if (at.y > getLineBottom(line) || at.x < getLineLeft(line) || at.x > getLineRight(line)) return null
    // The nearest gap between characters: the one drawn here is on either side of it.
    val gap = getOffsetForPosition(at)
    return listOf(gap, gap - 1).firstOrNull { it in layoutInput.text.indices && getBoundingBox(it).contains(at) }
}
