package org.mesh.android.ui.screens

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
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
import org.mesh.android.core.findMentions
import org.mesh.android.core.mentionables
import org.mesh.android.core.mentioned
import org.mesh.android.core.pickMention
import org.mesh.android.core.suggestMentions
import org.mesh.android.ui.components.Avatar
import org.mesh.android.ui.rememberLoad
import org.mesh.android.ui.theme.Mesh
import org.mesh.ffi.MessageItem

/**
 * Whom a message to [group] can mean, once that is [wanted]: until somebody
 * writes an "@" there is nothing to load. [editing] is the message that is
 * being changed.
 */
@Composable
internal fun rememberMentionables(repo: MeshRepository, group: Long, wanted: Boolean, editing: MessageItem?): List<Mentionable> {
    val members = if (wanted) rememberLoad(repo, group) { groupMembers(group) }.value?.getOrNull() else null
    return remember(members, editing) { if (members == null) emptyList() else editing?.mentioned().orEmpty() + mentionables(members) }
}

/** Shows in a text box which names will mean somebody. */
@Composable
internal fun rememberMentionMarks(who: List<Mentionable>): VisualTransformation {
    val color = Mesh.TealDark
    return remember(who, color) {
        if (who.isEmpty()) VisualTransformation.None
        else VisualTransformation { TransformedText(marked(it, who, SpanStyle(color = color, fontWeight = FontWeight.SemiBold)), OffsetMapping.Identity) }
    }
}

private fun marked(text: AnnotatedString, who: List<Mentionable>, style: SpanStyle) = buildAnnotatedString {
    append(text)
    findMentions(text.text, who).forEach { addStyle(style, it.start.toInt(), it.end.toInt()) }
}

/** The members who fit the name being written in [typed]. [onPick] gets the text with the one that was picked. */
@Composable
internal fun MentionPicker(typed: TextFieldValue, who: List<Mentionable>, modifier: Modifier = Modifier, onPick: (TextFieldValue) -> Unit) {
    if (!typed.selection.collapsed) return
    val cursor = typed.selection.end
    val found = remember(typed.text, cursor, who) { suggestMentions(typed.text, cursor, who) } ?: return
    LazyColumn(modifier.fillMaxWidth().heightIn(max = 216.dp).background(Mesh.Surface)) {
        items(found.members, key = { it.identityKey }) { m ->
            Row(
                Modifier.fillMaxWidth().heightIn(min = 48.dp).clickable(onClickLabel = "Mention", role = Role.Button) {
                    val (text, at) = pickMention(typed.text, found.at, cursor, m.name)
                    onPick(TextFieldValue(text, TextRange(at)))
                }.padding(horizontal = 16.dp, vertical = 6.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                Avatar(m.contact ?: Long.MIN_VALUE, m.name, 32.dp)
                Text(m.name, fontSize = 15.sp, maxLines = 1, overflow = TextOverflow.Ellipsis)
            }
        }
    }
}
