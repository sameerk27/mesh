package org.mesh.android.ui.screens

import android.view.inputmethod.InputContentInfo
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.items
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.RadioButton
import androidx.compose.material3.RadioButtonDefaults
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TextField
import androidx.compose.material3.TextFieldDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.MutableState
import androidx.compose.runtime.Stable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import org.mesh.android.core.Mentionable
import org.mesh.android.core.MeshRepository
import org.mesh.android.core.TIMERS
import org.mesh.android.core.canEdit
import org.mesh.android.core.meant
import org.mesh.android.core.ownReaction
import org.mesh.android.core.timerLabel
import org.mesh.android.core.words
import org.mesh.android.ui.attempt
import org.mesh.android.ui.rememberLoad
import org.mesh.android.ui.theme.Mesh
import org.mesh.ffi.MessageItem
import org.mesh.ffi.ReactionItem

/**
 * What the user does to messages that are already in a chat (PROTOCOL.md
 * §5.6); the same in 1:1 chats and groups. It is done even if they leave
 * the chat. [onError] gets null once something worked. Get it from
 * [rememberChatActions].
 */
@Stable
internal class ChatActions(
    private val repo: MeshRepository,
    private val chat: Long,
    private val onError: (String?) -> Unit,
) {
    /** Our message that is being changed in the message box. The draft waits meanwhile. */
    var editing by mutableStateOf<MessageItem?>(null)
        private set
    var editText by mutableStateOf("")

    /** The message whose reactions are listed. */
    var reactionsOf by mutableStateOf<String?>(null)
    private var saving = false

    /** A photo may go without words; a text can't. */
    val canSave: Boolean get() = editing != null && (editText.isNotBlank() || editing?.media != null)

    /** The same emoji again takes it back. */
    fun react(m: MessageItem, emoji: String) = repo.change(chat, onError) { react(m.id, if (m.ownReaction == emoji) "" else emoji) }

    fun deleteForEveryone(m: MessageItem) = repo.change(chat, onError) { deleteForEveryone(m.id) }

    fun edit(m: MessageItem, text: String = m.words.orEmpty()) {
        editText = text
        editing = m
    }

    fun stopEditing() {
        editing = null
        editText = ""
    }

    fun save() {
        val m = editing ?: return
        if (saving || !canSave) return
        saving = true
        val text = editText.trim()
        val done = { error: String? ->
            saving = false
            // If it failed, what they typed stays in the box. They may be changing another one by now.
            if (error == null && editing?.id == m.id) stopEditing()
            onError(error)
        }
        repo.change(chat, done) { editMessage(m.id, text, meant(chat, text, before = m)) }
    }
}

/**
 * The message the user is answering in [chat]. Opening a photo or turning
 * the phone starts the screen over, and mustn't lose it.
 */
@Composable
internal fun rememberAnswered(repo: MeshRepository, chat: Long): MutableState<MessageItem?> {
    val answered = remember(chat) { mutableStateOf<MessageItem?>(null) }
    var id by rememberSaveable(chat) { mutableStateOf<String?>(null) }
    LaunchedEffect(answered) {
        val before = id?.let { load(repo, it) }
        if (before != null && !before.isDeleted && answered.value == null) answered.value = before
        snapshotFlow { answered.value?.id }.collect { id = it }
    }
    return answered
}

/** The [ChatActions] of a chat's screen. Like the answered message, one that is being changed is kept, with its new words. */
@Composable
internal fun rememberChatActions(repo: MeshRepository, chat: Long, onError: (String?) -> Unit): ChatActions {
    val report by rememberUpdatedState(onError)
    val actions = remember(chat) { ChatActions(repo, chat) { report(it) } }
    var id by rememberSaveable(chat) { mutableStateOf<String?>(null) }
    var text by rememberSaveable(chat) { mutableStateOf("") }
    LaunchedEffect(actions) {
        val typed = text
        val before = id?.let { load(repo, it) }
        if (before != null && before.canEdit(System.currentTimeMillis()) && actions.editing == null) actions.edit(before, typed)
        snapshotFlow { actions.editing?.id to actions.editText }.collect { (editing, words) ->
            id = editing
            text = words
        }
    }
    return actions
}

private suspend fun load(repo: MeshRepository, id: String): MessageItem? = attempt { repo.io { message(id) } }.getOrNull()

// ───────────── reactions ─────────────

/** Offered right in the message's menu; the rest is behind the plus. */
private val QUICK_REACTIONS = listOf("👍", "❤️", "😂", "😮", "😢", "🙏")

private val MORE_REACTIONS = listOf(
    "😀", "😊", "😍", "🥰", "😘", "😎", "🤩", "🥳", "🤣", "😅", "😉", "😇",
    "🤔", "🤨", "😐", "🙄", "😬", "😴", "🤯", "😱", "😳", "🥺", "😭", "😡",
    "🤗", "🤝", "👏", "🙌", "👌", "✌️", "🤞", "💪", "👎", "👋", "✅", "❌",
    "💔", "💯", "🔥", "✨", "🎉", "🎂", "🌹", "☕", "🍀", "🚀", "👀", "💤",
)

/** The first row of a message's menu. */
@Composable
internal fun ReactionBar(mine: String?, onPick: (String) -> Unit, onMore: () -> Unit) {
    Row(Modifier.padding(horizontal = 6.dp), verticalAlignment = Alignment.CenterVertically) {
        QUICK_REACTIONS.forEach { ReactionButton(it, it == mine) { onPick(it) } }
        IconButton(onClick = onMore, modifier = Modifier.size(40.dp)) {
            Icon(Icons.Filled.Add, contentDescription = "More reactions", tint = Mesh.Muted)
        }
    }
}

@Composable
private fun ReactionButton(emoji: String, chosen: Boolean, onClick: () -> Unit) {
    Box(
        Modifier.size(40.dp).clip(CircleShape).background(if (chosen) Mesh.TealTint else Color.Transparent)
            .clickable(onClickLabel = if (chosen) "Take this reaction back" else "React with this", role = Role.Button, onClick = onClick),
        contentAlignment = Alignment.Center,
    ) { Text(emoji, fontSize = 22.sp) }
}

@Composable
internal fun MoreReactionsDialog(mine: String?, onPick: (String) -> Unit, onDismiss: () -> Unit) {
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("React") },
        text = {
            LazyVerticalGrid(GridCells.Adaptive(44.dp), Modifier.heightIn(max = 320.dp)) {
                items(QUICK_REACTIONS + MORE_REACTIONS) { e -> ReactionButton(e, e == mine) { onPick(e) } }
            }
        },
        confirmButton = { TextButton(onClick = onDismiss) { Text("Cancel") } },
    )
}

/** "👍❤️ 3": each emoji once, the most used first, and how many people reacted. */
internal fun reactionSummary(reactions: List<ReactionItem>): String {
    val emojis = reactions.groupingBy { it.emoji }.eachCount().entries.sortedByDescending { it.value }.take(4).joinToString("") { it.key }
    return if (reactions.size > 1) "$emojis ${reactions.size}" else emojis
}

/** Under a bubble. */
@Composable
internal fun ReactionPill(reactions: List<ReactionItem>, onClick: () -> Unit) {
    val shape = RoundedCornerShape(12.dp)
    val mine = reactions.any { it.contact == 0L }
    Text(
        reactionSummary(reactions), fontSize = 13.sp, color = Mesh.Ink,
        modifier = Modifier.padding(top = 2.dp).clip(shape).background(Mesh.Surface)
            .border(1.dp, if (mine) Mesh.Teal else Mesh.Line, shape)
            .clickable(onClickLabel = "See who reacted", role = Role.Button, onClick = onClick)
            .padding(horizontal = 8.dp, vertical = 3.dp),
    )
}

/** Who reacted to [m], and with what. */
@Composable
internal fun ReactionsDialog(m: MessageItem, onTakeBack: (String) -> Unit, onDismiss: () -> Unit) {
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("Reactions") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                m.reactions.forEach { r ->
                    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                        Text(r.emoji, fontSize = 22.sp)
                        Text(
                            if (r.contact == 0L) "You" else r.name.ifEmpty { "Someone" }, fontSize = 15.sp,
                            maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f),
                        )
                        if (r.contact == 0L) TextButton(onClick = { onTakeBack(r.emoji) }) { Text("Take back", color = Mesh.TealDark) }
                    }
                }
            }
        },
        confirmButton = { TextButton(onClick = onDismiss) { Text("Close") } },
    )
}

/** [ReactionsDialog] for the message in [actions], as long as it has any. */
@Composable
internal fun ReactionsShown(actions: ChatActions, messages: List<MessageItem>) {
    val id = actions.reactionsOf ?: return
    val m = messages.firstOrNull { it.id == id }?.takeIf { it.reactions.isNotEmpty() }
    if (m == null) LaunchedEffect(id) { actions.reactionsOf = null }
    else ReactionsDialog(m, onTakeBack = { actions.react(m, it) }, onDismiss = { actions.reactionsOf = null })
}

// ───────────── deleting ─────────────

/**
 * Ask before deleting a message (P11-d, D18): from this phone, or, if
 * [onEveryone] is there, for the others too. [othersKeep] says what happens
 * to their copy otherwise, [caveat] who may not follow.
 */
@Composable
internal fun DeleteMessageDialog(
    othersKeep: String,
    onDelete: () -> Unit,
    onDismiss: () -> Unit,
    onEveryone: (() -> Unit)? = null,
    caveat: String? = null,
) {
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("Delete this message?") },
        text = {
            Text(
                if (onEveryone == null) "It's deleted from this phone only. $othersKeep"
                else listOfNotNull(
                    "For everyone, it goes from their phones too, and they see that you deleted it. They may have read it already.",
                    caveat,
                ).joinToString(" "),
            )
        },
        confirmButton = {
            if (onEveryone == null) TextButton(onClick = onDelete) { Text("Delete", color = Mesh.Red) }
            else Column(horizontalAlignment = Alignment.End) {
                TextButton(onClick = onEveryone) { Text("Delete for everyone", color = Mesh.Red) }
                TextButton(onClick = onDelete) { Text("Delete from this phone", color = Mesh.Red) }
                TextButton(onClick = onDismiss) { Text("Cancel") }
            }
        },
        dismissButton = { if (onEveryone == null) TextButton(onClick = onDismiss) { Text("Cancel") } },
    )
}

// ───────────── disappearing messages ─────────────

/**
 * How long messages last in a chat (a contact, or
 * [org.mesh.android.core.groupKey]), and the choice. [note] says why it
 * can't be changed, if it can't.
 */
@Composable
internal fun TimerSetting(repo: MeshRepository, chat: Long, note: String?, modifier: Modifier = Modifier) {
    val timer by rememberLoad(repo, chat) { chatTimer(chat) }
    var choosing by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<String?>(null) }
    val now = timer?.getOrNull() ?: 0u
    Column(
        Modifier.fillMaxWidth().then(if (note == null) Modifier.clickable(onClickLabel = "Change") { choosing = true } else Modifier).then(modifier),
        verticalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Text("Disappearing messages", fontSize = 15.sp, fontWeight = FontWeight.Medium, modifier = Modifier.weight(1f))
            Text(timerLabel(now), fontSize = 15.sp, fontWeight = FontWeight.SemiBold, color = if (note == null) Mesh.TealDark else Mesh.Muted)
        }
        note?.let { Text(it, fontSize = 13.sp, color = Mesh.Muted, lineHeight = 18.sp) }
        error?.let { Text(it, fontSize = 13.sp, color = Mesh.Red) }
    }
    if (choosing) {
        AlertDialog(
            onDismissRequest = { choosing = false },
            title = { Text("Disappearing messages") },
            text = {
                Column {
                    Text(
                        "Messages sent from now on disappear from everyone's phone this long after they arrive. " +
                            "Until then, anyone can still copy or photograph them.",
                        fontSize = 14.sp, color = Mesh.Ink2, lineHeight = 20.sp, modifier = Modifier.padding(bottom = 8.dp),
                    )
                    TIMERS.forEach { t ->
                        Row(
                            Modifier.fillMaxWidth().selectable(selected = t == now, role = Role.RadioButton) {
                                choosing = false
                                repo.change(chat, { error = it }) { setChatTimer(chat, t) }
                            }.padding(vertical = 8.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(12.dp),
                        ) {
                            RadioButton(selected = t == now, onClick = null, colors = RadioButtonDefaults.colors(selectedColor = Mesh.Teal))
                            Text(timerLabel(t), fontSize = 15.sp)
                        }
                    }
                }
            },
            confirmButton = { TextButton(onClick = { choosing = false }) { Text("Cancel") } },
        )
    }
}

// ───────────── shared parts of both chat screens ─────────────

/** A line about the chat itself: who joined, or a new timer. */
@Composable
internal fun SystemLine(m: MessageItem) {
    Text(
        m.text ?: "", fontSize = 12.sp, color = Mesh.Muted, textAlign = TextAlign.Center,
        modifier = Modifier.fillMaxWidth().padding(horizontal = 32.dp, vertical = 2.dp),
    )
}

/** Send or save, beside the message box. */
@Composable
internal fun RoundButton(icon: ImageVector, label: String, enabled: Boolean, onClick: () -> Unit) {
    IconButton(
        onClick = onClick,
        enabled = enabled,
        modifier = Modifier.size(44.dp).clip(CircleShape).background(if (enabled) Mesh.Teal else Mesh.Outline),
    ) { Icon(icon, contentDescription = label, tint = Color.White, modifier = Modifier.size(20.dp)) }
}

/**
 * The message box. Text that didn't come from typing here (a draft, a
 * message to edit) gets the cursor at its end, where one goes on writing.
 * [onPicture] gets the GIFs, stickers and pictures of the keyboard. [box]
 * keeps what was typed here, with the cursor; names of [who] stand out.
 */
@Composable
internal fun MessageField(
    text: String,
    onChange: (String) -> Unit,
    enabled: Boolean,
    placeholder: String,
    focus: FocusRequester,
    onPicture: (InputContentInfo) -> Boolean,
    modifier: Modifier = Modifier,
    box: MutableState<TextFieldValue> = remember { mutableStateOf(TextFieldValue(text, TextRange(text.length))) },
    who: List<Mentionable> = emptyList(),
) = TakesPictures(onPicture) {
    var typed by box
    TextField(
        value = if (typed.text == text) typed else TextFieldValue(text, TextRange(text.length)),
        visualTransformation = rememberMentionMarks(who),
        onValueChange = {
            typed = it
            if (it.text != text) onChange(it.text)
        },
        enabled = enabled,
        placeholder = { Text(placeholder) },
        modifier = modifier.focusRequester(focus).border(1.dp, Mesh.Field, RoundedCornerShape(22.dp)),
        shape = RoundedCornerShape(22.dp),
        maxLines = 5,
        keyboardOptions = KeyboardOptions(capitalization = KeyboardCapitalization.Sentences),
        colors = TextFieldDefaults.colors(
            focusedContainerColor = Mesh.Ground, unfocusedContainerColor = Mesh.Ground, disabledContainerColor = Mesh.Ground,
            focusedIndicatorColor = Color.Transparent, unfocusedIndicatorColor = Color.Transparent, disabledIndicatorColor = Color.Transparent,
        ),
    )
}
