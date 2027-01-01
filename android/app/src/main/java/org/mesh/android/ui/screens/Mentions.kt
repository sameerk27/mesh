package org.mesh.android.ui.screens

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.Stable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.listSaver
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.OffsetMapping
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.text.input.TransformedText
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import org.mesh.android.core.Mentionable
import org.mesh.android.core.MeshRepository
import org.mesh.android.core.Suggested
import org.mesh.android.core.findMentions
import org.mesh.android.core.mentionables
import org.mesh.android.core.moved
import org.mesh.android.core.pickMention
import org.mesh.android.core.suggestMentions
import org.mesh.android.ui.components.Avatar
import org.mesh.android.ui.rememberLoad
import org.mesh.android.ui.theme.Mesh
import org.mesh.ffi.Mention
import org.mesh.ffi.MessageItem

/**
 * Whom a message to [group] can mean, once that is [wanted]: until somebody
 * writes an "@" there is nothing to load. [editing] is the message that is
 * being changed.
 */
@Composable
internal fun rememberMentionables(repo: MeshRepository, group: Long, wanted: Boolean, editing: MessageItem?): List<Mentionable> {
    val members = if (wanted) rememberLoad(repo, group) { groupMembers(group) }.value?.getOrNull() else null
    return remember(members, editing) { if (members == null) emptyList() else mentionables(members, editing) }
}

/**
 * What is being written in a text box, with its cursor and the names that were
 * picked in it. They mean who was picked, whatever is written behind them.
 */
@Stable
internal class Writing(text: String = "", picked: List<Mention> = emptyList()) {
    var value by mutableStateOf(TextFieldValue(text, TextRange(text.length)))
        private set
    private var picked by mutableStateOf(picked)

    /**
     * The box with [text] in it. One that didn't come from typing here (a
     * draft) gets the cursor at its end, where one goes on writing.
     */
    fun showing(text: String) = if (value.text == text) value else TextFieldValue(text, TextRange(text.length))

    /** The names picked in [text], if that is what was written here. */
    fun pickedIn(text: String) = if (value.text == text) picked else emptyList()

    /** The box said [before], and now this. */
    fun type(new: TextFieldValue, before: String = value.text) {
        picked = pickedIn(before).moved(before, new.text)
        value = new
    }

    /** Whom the name at the cursor could mean, if one is being written. */
    fun suggested(who: List<Mentionable>): Suggested? =
        if (value.selection.collapsed) suggestMentions(value.text, value.selection.end, who, picked) else null

    fun pick(from: Suggested, who: Mentionable) {
        val p = pickMention(value.text, from, who, picked)
        value = TextFieldValue(p.text, TextRange(p.cursor))
        picked = p.picked
    }

    companion object {
        /** For a turned phone. */
        val Saver = listSaver<Writing, Any>(
            save = { w -> listOf<Any>(w.value.text) + w.picked.flatMap { listOf(it.identityKey, it.start.toInt(), it.end.toInt()) } },
            restore = { saved ->
                Writing(saved[0] as String, saved.drop(1).chunked(3) { (key, start, end) -> Mention(key as String, (start as Int).toUInt(), (end as Int).toUInt()) })
            },
        )
    }
}

/** Shows in a text box which names will mean somebody. */
@Composable
internal fun rememberMentionMarks(who: List<Mentionable>, picked: List<Mention>): VisualTransformation {
    val color = Mesh.TealDark
    return remember(who, picked, color) {
        if (who.isEmpty()) VisualTransformation.None
        else VisualTransformation { TransformedText(marked(it, who, picked, SpanStyle(color = color, fontWeight = FontWeight.SemiBold)), OffsetMapping.Identity) }
    }
}

private fun marked(text: AnnotatedString, who: List<Mentionable>, picked: List<Mention>, style: SpanStyle) = buildAnnotatedString {
    append(text)
    findMentions(text.text, who, picked).forEach { addStyle(style, it.start.toInt(), it.end.toInt()) }
}

/** Lists whom the name being written could mean. */
@Composable
internal fun MentionPicker(found: Suggested, modifier: Modifier = Modifier, onPick: (Mentionable) -> Unit) {
    LazyColumn(modifier.fillMaxWidth().heightIn(max = 216.dp).background(Mesh.Surface)) {
        items(found.members, key = { it.identityKey }) { m ->
            Row(
                Modifier.fillMaxWidth().heightIn(min = 48.dp).clickable(onClickLabel = "Mention", role = Role.Button) { onPick(m) }.padding(horizontal = 16.dp, vertical = 6.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                Avatar(m.contact ?: Long.MIN_VALUE, m.known ?: m.name, 32.dp)
                Column {
                    Text(m.known ?: m.name, fontSize = 15.sp, maxLines = 1, overflow = TextOverflow.Ellipsis)
                    // The group gets to read this one.
                    if (m.known != null) Text("Writes @${m.name}", fontSize = 12.sp, color = Mesh.Muted, maxLines = 1, overflow = TextOverflow.Ellipsis)
                }
            }
        }
    }
}
