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
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.unit.sp
import org.mesh.android.core.Link
import org.mesh.ffi.MentionItem

/**
 * Message text with [links] underlined and [mentions] in [nameColor], the
 * ones that mean us on [ourMark]. A tap on a link or on somebody else's name
 * opens it; a tap anywhere else and a long press do what they do on the rest
 * of the bubble. (Compose's own link annotations would swallow the long press.)
 */
@Composable
internal fun LinkedText(
    text: String,
    links: List<Link>,
    mentions: List<MentionItem>,
    color: Color,
    nameColor: Color,
    ourMark: Color,
    onOpen: (Link) -> Unit,
    onMention: ((MentionItem) -> Unit)?,
    onTap: (() -> Unit)?,
    onLongPress: (() -> Unit)?,
) {
    var layout by remember { mutableStateOf<TextLayoutResult?>(null) }
    val openLink by rememberUpdatedState(onOpen)
    val openName by rememberUpdatedState(onMention)
    val tap by rememberUpdatedState(onTap)
    val longPress by rememberUpdatedState(onLongPress)
    val styled = remember(text, links, mentions, nameColor, ourMark) {
        buildAnnotatedString {
            append(text)
            links.forEach { addStyle(SpanStyle(textDecoration = TextDecoration.Underline), it.start, it.end) }
            mentions.forEach {
                val mark = if (it.contact == 0L) ourMark else Color.Unspecified
                addStyle(SpanStyle(color = nameColor, fontWeight = FontWeight.SemiBold, background = mark), it.start.toInt(), it.end.toInt())
            }
        }
    }
    Text(
        styled, color = color, fontSize = 15.sp, lineHeight = 21.sp,
        onTextLayout = { layout = it },
        modifier = Modifier.pointerInput(links, mentions) {
            detectTapGestures(
                onLongPress = { longPress?.invoke() },
                onTap = { at ->
                    val c = layout?.characterAt(at)
                    val name = mentions.firstOrNull { c != null && it.contact != 0L && c >= it.start.toInt() && c < it.end.toInt() }
                    val link = links.firstOrNull { c != null && c >= it.start && c < it.end }
                    val seeName = openName
                    when {
                        // A name inside an address is part of that address.
                        link != null && (name == null || link.start < name.start.toInt()) -> openLink(link)
                        name != null && seeName != null -> seeName(name)
                        else -> tap?.invoke()
                    }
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
