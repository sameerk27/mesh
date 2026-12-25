package org.mesh.android.ui.screens

import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.background
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.produceState
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.withTimeoutOrNull
import org.mesh.android.core.MeshRepository
import org.mesh.android.core.messagePreview
import org.mesh.android.ui.ChatWindow
import org.mesh.android.ui.attempt
import org.mesh.android.ui.theme.Mesh
import org.mesh.ffi.MessageItem

/** What a reply shows of the message it answers; [id] is null if there is nothing to go to. */
internal data class Quote(val id: String?, val author: String?, val text: String)

/** The answered message isn't on this phone: deleted, or from before we joined. */
internal val MISSING_QUOTE = Quote(null, null, "Original message not on this phone")

/**
 * The quote [reply] shows of [original]. The sender picks which message a
 * reply points at, so one that isn't in this chat counts as missing: quoting
 * it here would pass off what was said elsewhere as said to them.
 */
internal fun quoteFor(reply: MessageItem, original: MessageItem?, name: String): Quote {
    val sameChat = original != null && original.group == reply.group &&
        (reply.group != null || original.contact == reply.contact)
    return if (original == null || !sameChat || original.isSystem) MISSING_QUOTE else quoteOf(original, name)
}

/** [m] as a quote; [name] is the contact's, in a 1:1 chat. */
internal fun quoteOf(m: MessageItem, name: String) = Quote(
    m.id,
    when {
        m.outgoing -> "You"
        m.group != null -> m.senderName ?: "Someone"
        else -> name
    },
    messagePreview(m),
)

/** The quote above [m], if it is a reply. [held] are the loaded messages, by id. */
@Composable
internal fun rememberQuote(repo: MeshRepository, m: MessageItem, held: Map<String, MessageItem>, name: String): Quote? {
    val id = m.replyTo ?: return null
    val here = held[id]
    // Older than what's loaded, or gone.
    val stored by produceState<Result<MessageItem>?>(null, id, here == null) {
        value = if (here == null) attempt { repo.io { message(id) } } else null
    }
    return when {
        here != null -> quoteFor(m, here, name)
        stored == null -> Quote(null, null, "…")
        else -> quoteFor(m, stored?.getOrNull(), name)
    }
}

/** A tap does [onClick]; press and hold does [onHold], as on the rest of the bubble it is in. */
@OptIn(ExperimentalFoundationApi::class) // combinedClickable, on older foundation versions
internal fun Modifier.tapOrHold(onHold: (() -> Unit)?, label: String? = null, onClick: () -> Unit): Modifier =
    combinedClickable(
        onClickLabel = label,
        onLongClickLabel = if (onHold != null) "Message options" else null,
        onLongClick = onHold,
        onClick = onClick,
    )

/** A quoted message, with a bar on its left. */
@Composable
internal fun QuoteBox(
    quote: Quote,
    accent: Color,
    fg: Color,
    modifier: Modifier = Modifier,
    onHold: (() -> Unit)? = null,
    onClick: (() -> Unit)? = null,
) {
    Column(
        modifier.clip(RoundedCornerShape(8.dp)).background(accent.copy(alpha = 0.14f))
            .drawBehind { drawRect(accent, size = Size(3.dp.toPx(), size.height)) }
            .then(if (onClick != null) Modifier.tapOrHold(onHold, "Go to this message", onClick) else Modifier)
            .padding(start = 11.dp, end = 10.dp, top = 6.dp, bottom = 6.dp),
    ) {
        quote.author?.let {
            Text(it, color = accent, fontSize = 12.sp, fontWeight = FontWeight.SemiBold, maxLines = 1, overflow = TextOverflow.Ellipsis)
        }
        Text(quote.text, color = fg, fontSize = 13.sp, lineHeight = 18.sp, maxLines = 2, overflow = TextOverflow.Ellipsis)
    }
}

/** Above the input while answering a message, or changing one. */
@Composable
internal fun ReplyBar(quote: Quote, cancel: String = "Cancel reply", onCancel: () -> Unit) {
    Row(
        Modifier.fillMaxWidth().background(Mesh.Surface).padding(start = 12.dp, end = 4.dp, top = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        QuoteBox(quote, Mesh.TealDark, Mesh.Ink, Modifier.weight(1f))
        IconButton(onClick = onCancel) { Icon(Icons.Filled.Close, contentDescription = cancel, tint = Mesh.Muted) }
    }
}

/**
 * Scroll a reversed chat list to message [id], loading older pages until it
 * is there. [before] is how many items the list shows below the messages.
 * False if the message is gone.
 */
internal suspend fun scrollToMessage(window: ChatWindow, listState: LazyListState, id: String, before: Int): Boolean {
    if (!window.loadUntil(id)) return false
    val i = window.messages.asReversed().indexOfFirst { it.id == id }
    if (i < 0) return false
    // The list takes in pages just loaded at its next layout.
    withTimeoutOrNull(1_000) { snapshotFlow { listState.layoutInfo.totalItemsCount }.first { it > i + before } }
    listState.animateScrollToItem(i + before)
    return true
}
