package org.mesh.android.ui.screens

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextField
import androidx.compose.material3.TextFieldDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.navigation.NavHostController
import kotlinx.coroutines.delay
import org.mesh.android.core.MeshRepository
import org.mesh.android.core.groupKey
import org.mesh.android.core.messagePreview
import org.mesh.android.core.snippet
import org.mesh.android.core.userMessage
import org.mesh.android.core.words
import org.mesh.android.ui.Routes
import org.mesh.android.ui.attempt
import org.mesh.android.ui.components.Avatar
import org.mesh.android.ui.components.BackButton
import org.mesh.android.ui.components.timeLabel
import org.mesh.android.ui.rememberLoad
import org.mesh.android.ui.theme.Mesh
import org.mesh.ffi.ContactStatus
import org.mesh.ffi.GroupStatus
import org.mesh.ffi.MessageItem

private const val RESULTS = 200
private const val SHORTEST = 2

/** The messages with [words] in them. */
private class Found(val words: String, val messages: Result<List<MessageItem>>)

/** The part of [m] that has [words] in it: what it says, or what its file is called. */
internal fun foundIn(m: MessageItem, words: String): String {
    val text = listOfNotNull(m.words, m.media?.fileName).firstOrNull { it.contains(words, ignoreCase = true) } ?: messagePreview(m)
    return snippet(text, words)
}

private fun emphasised(text: String, words: String): AnnotatedString = buildAnnotatedString {
    append(text)
    val at = text.indexOf(words, ignoreCase = true)
    if (at >= 0) addStyle(SpanStyle(fontWeight = FontWeight.Bold, color = Mesh.Ink), at, minOf(at + words.length, text.length))
}

/** Find messages by their words, in every chat or in [chat], and chats by name. Nothing leaves the phone. */
@Composable
fun SearchScreen(repo: MeshRepository, nav: NavHostController, chat: Long?) {
    var typed by rememberSaveable { mutableStateOf("") }
    val words = typed.trim()
    val focus = remember { FocusRequester() }
    LaunchedEffect(Unit) { if (typed.isEmpty()) runCatching { focus.requestFocus() } }
    val names by rememberLoad(repo) {
        contacts().filter { it.status == ContactStatus.ACCEPTED }.associate { it.id to it.displayName } +
            groups().filter { it.status != GroupStatus.INVITED && it.status != GroupStatus.DECLINED }.associate { groupKey(it.id) to it.name }
    }
    val chats = names?.getOrNull().orEmpty()
    val found by produceState<Found?>(null, words, chat) {
        if (words.length < SHORTEST) {
            value = null
            return@produceState
        }
        delay(250) // until typing pauses; the last results stay meanwhile
        value = Found(words, attempt { repo.io { search(words, chat, RESULTS.toUInt()) } })
    }
    fun open(id: Long, at: String? = null) = nav.navigate(if (id < 0) Routes.group(-id, at) else Routes.chat(id, at)) { launchSingleTop = true }

    Column(Modifier.fillMaxSize().statusBarsPadding().navigationBarsPadding().imePadding()) {
        Row(Modifier.padding(start = 4.dp, end = 8.dp, top = 8.dp), verticalAlignment = Alignment.CenterVertically) {
            BackButton("Back") { nav.popBackStack() }
            TextField(
                typed, { typed = it },
                placeholder = { Text(if (chat == null) "Search messages and chats" else "Search in ${chats[chat] ?: "this chat"}", maxLines = 1, overflow = TextOverflow.Ellipsis) },
                singleLine = true,
                trailingIcon = {
                    if (typed.isNotEmpty()) IconButton(onClick = { typed = "" }) { Icon(Icons.Filled.Close, contentDescription = "Clear", tint = Mesh.Muted) }
                },
                modifier = Modifier.weight(1f).focusRequester(focus),
                colors = TextFieldDefaults.colors(
                    focusedContainerColor = Color.Transparent, unfocusedContainerColor = Color.Transparent,
                    focusedIndicatorColor = Mesh.Teal, unfocusedIndicatorColor = Mesh.Line,
                ),
            )
        }
        val people = if (chat != null || words.isEmpty()) emptyList()
        else chats.entries.filter { it.value.contains(words, ignoreCase = true) }.sortedBy { it.value.lowercase() }
        val messages = found?.messages?.getOrNull().orEmpty()
        found?.messages?.exceptionOrNull()?.let {
            Text(it.userMessage(), color = Mesh.Red, fontSize = 13.sp, modifier = Modifier.padding(horizontal = 20.dp, vertical = 8.dp))
        }
        LazyColumn(Modifier.weight(1f)) {
            if (people.isNotEmpty()) item { SectionLabel("CHATS") }
            items(people, key = { "c${it.key}" }) { (id, name) ->
                Row(
                    Modifier.fillMaxWidth().clickable { open(id) }.padding(horizontal = 20.dp, vertical = 10.dp),
                    verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(14.dp),
                ) {
                    Avatar(id, name, 40.dp)
                    Text(emphasised(name, words), fontSize = 16.sp, color = Mesh.Ink, maxLines = 1, overflow = TextOverflow.Ellipsis)
                }
            }
            if (messages.isNotEmpty() && people.isNotEmpty()) item { SectionLabel("MESSAGES") }
            items(messages, key = { it.id }) { m ->
                val key = m.group?.let(::groupKey) ?: m.contact
                FoundRow(m, key, chats[key].orEmpty(), found?.words.orEmpty(), inChat = chat != null) { open(key, m.id) }
            }
            val none = found?.let { it.words == words && it.messages.isSuccess } == true && messages.isEmpty() && people.isEmpty()
            if (none) item { Hint("Nothing found for “$words”.") }
            else if (words.isEmpty()) item { Hint("Mesh looks through the messages on this phone. What you search for stays here.") }
            if (messages.size >= RESULTS) item { Hint("Only the newest $RESULTS are shown. Add a word to find older ones.") }
        }
    }
}

@Composable
private fun FoundRow(m: MessageItem, chat: Long, name: String, words: String, inChat: Boolean, onClick: () -> Unit) {
    // In one chat, who wrote it says more than where it is.
    val sender = when {
        m.outgoing -> "You"
        m.group != null -> m.senderName ?: "Someone"
        else -> name
    }
    Row(
        Modifier.fillMaxWidth().clickable(onClick = onClick).padding(horizontal = 20.dp, vertical = 10.dp),
        verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(14.dp),
    ) {
        if (!inChat) Avatar(chat, name, 40.dp)
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(
                    if (inChat) sender else name, fontWeight = FontWeight.SemiBold, fontSize = 15.sp, color = Mesh.Ink,
                    maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f),
                )
                Text(timeLabel(m.sentAtMs.toLong()), fontSize = 12.sp, color = Mesh.Muted2)
            }
            val by = if (inChat || (m.group == null && !m.outgoing)) "" else "$sender: "
            Text(
                buildAnnotatedString {
                    append(by)
                    append(emphasised(foundIn(m, words), words))
                },
                fontSize = 14.sp, color = Mesh.Muted, maxLines = 2, overflow = TextOverflow.Ellipsis,
            )
        }
    }
}

@Composable
private fun SectionLabel(text: String) {
    Text(
        text, fontSize = 13.sp, fontWeight = FontWeight.SemiBold, color = Mesh.Muted, letterSpacing = 0.6.sp,
        modifier = Modifier.padding(start = 20.dp, top = 16.dp, bottom = 4.dp),
    )
}

@Composable
private fun Hint(text: String) {
    Text(text, fontSize = 14.sp, color = Mesh.Muted, textAlign = TextAlign.Center, lineHeight = 20.sp, modifier = Modifier.fillMaxWidth().padding(24.dp))
}
