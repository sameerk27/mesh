package org.mesh.android.ui.screens

import android.widget.Toast
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.Send
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material.icons.outlined.Block
import androidx.compose.material.icons.outlined.ErrorOutline
import androidx.compose.material.icons.outlined.Schedule
import androidx.compose.material.icons.outlined.Timer
import androidx.compose.material.icons.outlined.VerifiedUser
import androidx.compose.material.icons.outlined.WifiOff
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.navigation.NavHostController
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import androidx.compose.material3.CircularProgressIndicator
import org.mesh.android.core.Link
import org.mesh.android.core.MediaKind
import org.mesh.android.core.MeshRepository
import org.mesh.android.core.NetKind
import org.mesh.android.core.ToSend
import org.mesh.android.core.TransferProgress
import org.mesh.android.core.canChange
import org.mesh.android.core.canEdit
import org.mesh.android.core.canForward
import org.mesh.android.core.connected
import org.mesh.android.core.findLinks
import org.mesh.android.core.TorUse
import org.mesh.android.core.isVoice
import org.mesh.android.core.messagePreview
import org.mesh.android.core.ownReaction
import org.mesh.android.core.note
import org.mesh.android.core.sendCode
import org.mesh.android.core.showTheyAddedUs
import org.mesh.android.core.userMessage
import org.mesh.android.core.words
import org.mesh.android.ui.Routes
import org.mesh.android.ui.attempt
import org.mesh.android.ui.components.Avatar
import org.mesh.android.ui.components.BackButton
import org.mesh.android.ui.components.StatusIcon
import org.mesh.android.ui.components.dayLabel
import org.mesh.android.ui.rememberLoad
import org.mesh.android.ui.LoadOlderNearTop
import org.mesh.android.ui.rememberChatWindow
import org.mesh.android.ui.rememberUserCanSee
import org.mesh.android.ui.theme.Mesh
import org.mesh.ffi.ContactItem
import org.mesh.ffi.ContactStatus
import org.mesh.ffi.DeliveryPath
import org.mesh.ffi.InviteStatus
import org.mesh.ffi.MentionItem
import org.mesh.ffi.MessageItem
import org.mesh.ffi.MessageStatus

/** Say that messages are still waiting once the oldest did for this long. */
private const val QUEUED_SLOW_MS = 30_000L

/** How long the message a tapped quote led to stands out. */
internal const val FLASH_MS = 1_500L

/** The banner over messages that haven't gone out: what they wait for (P13-b). [invite]: our request to them, if there is one. */
internal fun waitingLine(net: NetKind, connected: Boolean, name: String, queued: Int, invite: InviteStatus?): String {
    val messages = "$queued message${if (queued == 1) "" else "s"}"
    return when {
        net == NetKind.NONE -> "You're offline · $messages waiting to send"
        !connected -> "Not connected yet · $messages waiting to send"
        invite == InviteStatus.ON_ITS_WAY -> "Your request hasn\u2019t reached $name yet · $messages"
        invite == InviteStatus.DELIVERED -> "Waiting for $name to accept your request · $messages"
        invite == InviteStatus.REFUSED -> "$name\u2019s code no longer works · $messages"
        else -> "Waiting for $name to come online · $messages"
    }
}

/** A search result that is past what a chat keeps loaded. */
internal const val TOO_FAR_BACK = "That message is further back than Mesh can show here."

/** Screens 3 and 11: a conversation, with the offline/queued banner; [at] is a message to show first. */
@Composable
fun ConversationScreen(repo: MeshRepository, nav: NavHostController, contactId: Long, at: String? = null) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    val contact by rememberLoad(repo, contactId) { contact(contactId) }
    // Paged (P11-a): the newest messages, and older ones as the user scrolls up.
    val window = rememberChatWindow(
        repo, contactId,
        page = { before, limit -> messagesPage(contactId, before, limit) },
        from = { fromId, limit -> messagesFrom(contactId, fromId, limit) },
    )
    val path by rememberLoad(repo, contactId) { lastPath(contactId) }
    // They may have turned on helper mode long after we added them (P13-d).
    val offered by rememberLoad(repo, contactId) { offeredNodes(contactId) }
    var offerAnswered by remember(contactId) { mutableStateOf(repo.settings.holdOfferAnswered(contactId)) }
    var takingOffer by remember { mutableStateOf(false) }
    var sendingCode by remember { mutableStateOf(false) }
    val connection by repo.connection.collectAsState()
    val net by repo.net.collectAsState()
    var draft by remember(contactId) { mutableStateOf(repo.drafts.value[contactId].orEmpty()) }
    var answering by rememberAnswered(repo, contactId)
    var flashed by remember { mutableStateOf<String?>(null) } // the message a tapped quote led to
    val focus = remember { FocusRequester() }
    var error by remember { mutableStateOf<String?>(null) }
    val actions = rememberChatActions(repo, contactId) { error = it }
    val player = rememberVoicePlayer(repo, contactId) { error = it }
    val note = repo.voice.notes.collectAsState().value[contactId]
    var menu by remember { mutableStateOf(false) }
    var pending by rememberPendingMedia()
    var deleting by remember { mutableStateOf<MessageItem?>(null) }
    // Owned by the repository: a send carries on after leaving the chat.
    val preparing = repo.preparing.collectAsState().value[contactId]
    val sendError = repo.sendErrors.collectAsState().value[contactId]
    LaunchedEffect(sendError) {
        if (sendError != null) {
            error = sendError
            draft = repo.drafts.value[contactId].orEmpty() // what couldn't be sent is in there
            repo.sendErrorShown(contactId)
        }
    }
    val transfers by repo.transfers.collectAsState()
    val rules by repo.mediaRules.rules.collectAsState()
    val list = window.messages
    val c = contact?.getOrNull()
    // Nothing comes of a request to somebody we blocked. And whoever has us needs none.
    val invite = c?.invite?.takeIf { c.status == ContactStatus.ACCEPTED && !c.hasUs }
    val torDialing by repo.settings.torDialing.collectAsState()
    val tor = remember(torDialing) { TorUse.of(torDialing) }
    val listState = rememberLazyListState()

    // Read receipts go out for whatever is on screen.
    // Not while locked or in the background: nobody has read them yet.
    val canSee = rememberUserCanSee(repo)
    LaunchedEffect(list.size, list.lastOrNull()?.id, canSee) {
        if (canSee && list.any { !it.outgoing && it.status != MessageStatus.READ }) {
            // markRead emits no core event: refresh so the chats list drops its unread badge.
            runCatching { repo.io { markRead(contactId) } }.onSuccess { repo.refresh() }
        }
    }
    /** A note about our request, or about queued messages, stands below the messages. */
    val noted = invite != null || list.any { it.outgoing && it.status == MessageStatus.QUEUED }
    fun belowMessages() = if (noted) 1 else 0
    KeepPlace(window, listState, belowMessages())
    LoadOlderNearTop(window, listState)
    StopWhenGone(player, window)
    // Media the rules allow on this network (e.g. videos once back on Wi-Fi).
    LaunchedEffect(list.size, net, rules) {
        repo.io { repo.autoDownload(list) }
    }

    fun sendMedia(p: List<PendingMedia>, original: Boolean, caption: String?) {
        pending = null
        repo.sendMediaInBackground(contactId, p.map { it.uri to it.kind }, original, answering?.id, caption)
        answering = null
    }

    fun sendVoice() {
        repo.sendVoiceInBackground(contactId, answering?.id)
        answering = null
    }

    fun edit(text: String) {
        draft = text
        repo.setDraft(contactId, text)
    }

    fun send() {
        val text = draft.trim()
        if (text.isEmpty()) return
        val answered = answering
        edit("")
        answering = null
        repo.sendTextInBackground(contactId, text, answered?.id) {
            draft = it
            if (answering == null) answering = answered
        }
    }

    fun jumpTo(id: String, missing: String? = null) {
        scope.launch {
            if (scrollToMessage(window, listState, id, belowMessages())) {
                flashed = id
                delay(FLASH_MS)
                if (flashed == id) flashed = null
            } else if (missing != null) {
                error = missing
            }
        }
    }
    // Opened from a search result. Once: coming back from a photo stays where one was.
    var arrived by rememberSaveable(at) { mutableStateOf(at == null) }
    LaunchedEffect(at, window.loaded) {
        if (at != null && !arrived && window.loaded) {
            arrived = true
            jumpTo(at, TOO_FAR_BACK)
        }
    }
    LaunchedEffect(answering, actions.editing) {
        if (answering != null || actions.editing != null) runCatching { focus.requestFocus() }
    }
    BackHandler(enabled = actions.editing != null) { actions.stopEditing() }

    Column(Modifier.fillMaxSize().imePadding()) {
        // Header
        Row(
            Modifier.fillMaxWidth().background(Mesh.Surface).statusBarsPadding().padding(start = 4.dp, end = 8.dp, top = 8.dp, bottom = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            BackButton("Back to chats") { nav.popBackStack() }
            Avatar(contactId, c?.displayName ?: "", 40.dp)
            Column(
                Modifier.weight(1f).clip(RoundedCornerShape(8.dp)).clickable { nav.navigate(Routes.contact(contactId)) }
                    .padding(start = 6.dp, top = 2.dp, bottom = 2.dp),
                verticalArrangement = Arrangement.spacedBy(2.dp),
            ) {
                Text(c?.displayName ?: "", fontWeight = FontWeight.SemiBold, fontSize = 16.sp)
                Subtitle(c, path?.getOrNull(), contactId in repo.typing.collectAsState().value)
            }
            Box {
                IconButton(onClick = { menu = true }) {
                    Icon(Icons.Filled.MoreVert, contentDescription = "Conversation options", tint = Mesh.Ink)
                }
                DropdownMenu(expanded = menu, onDismissRequest = { menu = false }) {
                    DropdownMenuItem(text = { Text("Search") }, onClick = { menu = false; nav.navigate(Routes.search(contactId)) })
                    DropdownMenuItem(text = { Text("Safety number") }, onClick = { menu = false; nav.navigate(Routes.safety(contactId)) })
                    if (c?.status == ContactStatus.ACCEPTED) {
                        val muted = contactId in repo.mutedContacts.collectAsState().value
                        DropdownMenuItem(text = { Text(if (muted) "Unmute notifications" else "Mute notifications") }, onClick = {
                            menu = false
                            scope.launch { runCatching { repo.muteContact(contactId, !muted) }.onFailure { error = it.userMessage() } }
                        })
                    }
                    DropdownMenuItem(text = { Text("Contact info") }, onClick = { menu = false; nav.navigate(Routes.contact(contactId)) })
                }
            }
        }
        HorizontalDivider(color = Mesh.Line)

        val offers = offered?.getOrNull().orEmpty()
        if (!offerAnswered && c?.status == ContactStatus.ACCEPTED && offers.isNotEmpty() && offers.all { it.nodeId == null }) {
            Column(Modifier.fillMaxWidth().background(Mesh.TealTint).padding(start = 14.dp, end = 14.dp, top = 10.dp)) {
                Text(holdOfferText(c.displayName), color = Mesh.TealDark, fontSize = 13.sp, lineHeight = 18.sp)
                Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.End) {
                    TextButton(enabled = !takingOffer, onClick = {
                        repo.settings.setHoldOfferAnswered(contactId)
                        offerAnswered = true
                    }) { Text("Not now", color = Mesh.Muted) }
                    TextButton(enabled = !takingOffer, onClick = {
                        takingOffer = true
                        scope.launch {
                            runCatching { offers.forEach { o -> repo.io { useOfferedNode(contactId, o.addr) } } }
                                .onSuccess {
                                    repo.settings.setHoldOfferAnswered(contactId)
                                    offerAnswered = true
                                    repo.refresh()
                                }
                                .onFailure { error = it.userMessage() }
                            takingOffer = false
                        }
                    }) { Text("Allow", color = Mesh.TealDark, fontWeight = FontWeight.SemiBold) }
                }
            }
        }

        val queued = list.count { it.outgoing && it.status == MessageStatus.QUEUED }
        val offline = net == NetKind.NONE || connection?.connected == false
        // Connected, but it takes unusually long: they may be unreachable.
        val queuedSince = list.filter { it.outgoing && it.status == MessageStatus.QUEUED }.minOfOrNull { it.sentAtMs.toLong() }
        val slow by produceState(false, queuedSince) {
            value = false
            if (queuedSince != null) {
                delay((queuedSince + QUEUED_SLOW_MS - System.currentTimeMillis()).coerceIn(0L, QUEUED_SLOW_MS))
                value = true
            }
        }
        if (queued > 0 && (offline || slow)) {
            Row(
                Modifier.fillMaxWidth().background(Mesh.OfflineBar).padding(horizontal = 14.dp, vertical = 8.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                Icon(if (offline) Icons.Outlined.WifiOff else Icons.Outlined.Schedule, contentDescription = null, tint = Color.White, modifier = Modifier.size(18.dp))
                Text(
                    waitingLine(net, connected = !offline, c?.displayName ?: "your contact", queued, invite),
                    color = Color.White, fontSize = 13.sp, modifier = Modifier.weight(1f),
                )
                // Trying again doesn't make them accept, nor their code good.
                if (offline || invite == null || invite == InviteStatus.ON_ITS_WAY) TextButton(onClick = { repo.retryNow() }) {
                    Text("Retry", color = Color.White, fontWeight = FontWeight.SemiBold)
                }
            }
        }

        // What is done to a message afterwards goes out like a message, and only to an app that knows it.
        val canChange = c?.status == ContactStatus.ACCEPTED && c.supportsChanges
        val reversed = list.asReversed()
        val held = remember(list) { list.associateBy { it.id } }
        // An empty list would forget how far it was scrolled.
        if (!window.loaded) Box(Modifier.weight(1f)) else LazyColumn(
            Modifier.weight(1f).fillMaxWidth().padding(horizontal = 14.dp),
            state = listState,
            reverseLayout = true,
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            if (noted) {
                // Nothing may say yet that they added us: then they may not have our code. Nor do they
                // need it, unless the one we have from them let nobody in.
                val theyHaveUs = c?.hasUs == true || window.hasOlder || list.showTheyAddedUs()
                val name = c?.displayName ?: "your contact"
                item(key = "queued-note") {
                    Column(Modifier.fillMaxWidth(), horizontalAlignment = Alignment.CenterHorizontally) {
                        Text(
                            invite?.note(name, tor)
                                ?: "Queued messages send by themselves once you and $name ${if (theyHaveUs) "are" else "have added each other and are"} both online, or sooner if they use a node.",
                            fontSize = 12.sp, color = Mesh.Muted, textAlign = TextAlign.Center, lineHeight = 18.sp,
                            modifier = Modifier.fillMaxWidth().padding(horizontal = 40.dp, vertical = 8.dp),
                        )
                        if (invite == InviteStatus.ON_ITS_WAY && tor == TorUse.OFF) {
                            TextButton(onClick = { nav.navigate(Routes.SETTINGS) }) {
                                Text("Open Settings", color = Mesh.TealDark, fontWeight = FontWeight.SemiBold)
                            }
                        }
                        val needed = if (invite == null) !theyHaveUs else invite == InviteStatus.REFUSED
                        if (c?.status == ContactStatus.ACCEPTED && needed) {
                            TextButton(enabled = !sendingCode, onClick = {
                                sendingCode = true
                                scope.launch {
                                    attempt { repo.sendCode(context, back = true) }.onFailure { error = it.userMessage() }
                                    sendingCode = false
                                }
                            }) { Text("Send ${c.displayName} my code", color = Mesh.TealDark, fontWeight = FontWeight.SemiBold) }
                        }
                    }
                }
            }
            items(reversed.size, key = { reversed[it].id }) { i ->
                val m = reversed[i]
                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    val older = reversed.getOrNull(i + 1)
                    if (older == null || dayLabel(older.sentAtMs.toLong()) != dayLabel(m.sentAtMs.toLong())) {
                        Text(
                            dayLabel(m.sentAtMs.toLong()), fontSize = 12.sp, color = Mesh.Muted2,
                            textAlign = TextAlign.Center, modifier = Modifier.fillMaxWidth().padding(top = 8.dp),
                        )
                    }
                    val quote = rememberQuote(repo, m, held, c?.displayName ?: "")
                    if (m.isSystem) SystemLine(m) else Bubble(
                        m, c?.displayName ?: "", transfers[m.id], player,
                        onOpen = { nav.navigate(Routes.media(contactId, m.id)) },
                        onDownload = { scope.launch { runCatching { repo.io { downloadMedia(m.id) } }.onFailure { error = it.userMessage() } } },
                        onRetry = if (m.outgoing && m.status == MessageStatus.FAILED && !m.isDeleted) ({
                            repo.change(contactId, { error = it }) { resend(m.id) }
                        }) else null,
                        onDelete = { deleting = m },
                        onReply = if (c?.status == ContactStatus.ACCEPTED && !m.isDeleted) ({ actions.stopEditing(); answering = m }) else null,
                        onForward = if (m.canForward) ({ repo.pickChatsFor(ToSend.Forward(m)) }) else null,
                        quote = quote,
                        onQuote = quote?.id?.let { id -> { jumpTo(id) } },
                        flash = flashed == m.id,
                        onReact = if (canChange && !m.isDeleted) ({ actions.react(m, it) }) else null,
                        onReactions = { actions.reactionsOf = m.id },
                        onEdit = if (canChange && note == null && m.canEdit(System.currentTimeMillis())) ({ answering = null; actions.edit(m) }) else null,
                    )
                }
            }
            if (window.loaded && list.isEmpty()) {
                item {
                    Text(
                        "Messages are end-to-end encrypted. Say hello.",
                        color = Mesh.Muted, fontSize = 13.sp, textAlign = TextAlign.Center,
                        modifier = Modifier.fillMaxWidth().padding(24.dp),
                    )
                }
            }
        }

        error?.let {
            Text(it, color = Mesh.Red, fontSize = 13.sp, modifier = Modifier.padding(horizontal = 16.dp, vertical = 4.dp))
        }
        preparing?.let { kind ->
            Row(
                Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 6.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                CircularProgressIndicator(color = Mesh.Teal, strokeWidth = 2.dp, modifier = Modifier.size(16.dp))
                Text(
                    when (kind) {
                        MediaKind.VIDEO -> "Converting video…"
                        MediaKind.IMAGE -> "Preparing photo…"
                        MediaKind.GIF -> "Preparing GIF…"
                        MediaKind.FILE -> "Encrypting file…"
                    },
                    fontSize = 13.sp, color = Mesh.Muted,
                )
            }
        }
        pending?.let { p ->
            SendMediaDialog(p, c?.displayName ?: "", onSend = { original, caption, _ -> sendMedia(p, original, caption) }, onDismiss = { pending = null })
        }
        deleting?.let { m ->
            fun letGo() {
                deleting = null
                if (answering?.id == m.id) answering = null
                if (actions.editing?.id == m.id) actions.stopEditing()
                if (player.current == m.id) player.stop()
            }
            DeleteMessageDialog(
                "${c?.displayName ?: "They"} keeps their copy.",
                onDismiss = { deleting = null },
                onDelete = {
                    letGo()
                    repo.change(contactId, { error = it }) { deleteMessage(m.id) }
                },
                onEveryone = if (canChange && m.canChange(System.currentTimeMillis())) ({ letGo(); actions.deleteForEveryone(m) }) else null,
            )
        }
        ReactionsShown(actions, list)
        HorizontalDivider(color = Mesh.Line)
        answering?.let { m -> ReplyBar(quoteOf(m, c?.displayName ?: "")) { answering = null } }
        val editing = actions.editing
        if (editing != null) ReplyBar(Quote(null, "Editing", messagePreview(editing)), cancel = "Stop editing") { actions.stopEditing() }
        if (note != null) VoiceBar(note, onDiscard = { repo.voice.discard(contactId) }, onSend = ::sendVoice)
        else Row(
            Modifier.fillMaxWidth().background(Mesh.Surface).navigationBarsPadding().padding(10.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            val blocked = c?.status == org.mesh.ffi.ContactStatus.BLOCKED
            AttachButton(enabled = !blocked && preparing == null && editing == null) { pending = it; error = null }
            val picture = rememberKeyboardPictures(
                refusal = noPicture(editing != null, preparing != null),
                asking = { pending != null },
                onError = { error = it },
            ) { pending = it; error = null }
            MessageField(
                if (blocked) "" else if (editing != null) actions.editText else draft,
                onChange = {
                    if (editing != null) {
                        actions.editText = it
                    } else {
                        edit(it)
                        repo.typed(contactId, it)
                    }
                    error = null
                },
                enabled = !blocked,
                placeholder = when {
                    blocked -> "You blocked this contact"
                    editing != null -> "Edit message"
                    offline -> "Message (sends when online)"
                    else -> "Message"
                },
                focus, picture, Modifier.weight(1f),
            )
            when {
                editing != null -> RoundButton(Icons.Filled.Check, "Save", enabled = actions.canSave && !blocked, onClick = actions::save)
                draft.isBlank() && !blocked -> MicButton(repo, contactId, player) { error = it }
                else -> RoundButton(Icons.AutoMirrored.Filled.Send, "Send", enabled = draft.isNotBlank() && !blocked, onClick = ::send)
            }
        }
    }
}

@Composable
private fun Subtitle(c: ContactItem?, path: DeliveryPath?, typing: Boolean) {
    if (c == null) return
    if (typing) {
        Text("typing…", fontSize = 12.sp, color = Mesh.TealDark)
        return
    }
    val route = when (path) {
        DeliveryPath.DIRECT -> "direct connection"
        DeliveryPath.TOR -> "through Tor"
        DeliveryPath.RELAY -> "via relay"
        DeliveryPath.MAILBOX -> "via mailbox"
        null -> null
    }
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(5.dp)) {
        if (c.verified) {
            Icon(Icons.Outlined.VerifiedUser, contentDescription = null, tint = Mesh.TealDark, modifier = Modifier.size(13.dp))
        }
        val text = listOfNotNull(if (c.verified) "Verified" else "Not verified", route).joinToString(" · ")
        Text(text, fontSize = 12.sp, color = if (c.verified) Mesh.TealDark else Mesh.AmberInk)
    }
}

/**
 * One message bubble. In a group, [sender] names the author of an incoming
 * message and [onInfo] opens the per-member status sheet of our own.
 * [quote] is the message it answers; [flash] sets it off after a jump to it.
 * [onReact] gets an emoji, [onReactions] shows who reacted.
 */
@OptIn(ExperimentalFoundationApi::class) // combinedClickable, on older foundation versions
@Composable
internal fun Bubble(
    m: MessageItem,
    name: String,
    progress: TransferProgress?,
    player: VoicePlayer,
    onOpen: () -> Unit,
    onDownload: () -> Unit,
    sender: String? = null,
    onInfo: (() -> Unit)? = null,
    onRetry: (() -> Unit)? = null,
    onDelete: (() -> Unit)? = null,
    onReply: (() -> Unit)? = null,
    onForward: (() -> Unit)? = null,
    quote: Quote? = null,
    onQuote: (() -> Unit)? = null,
    flash: Boolean = false,
    onReact: ((String) -> Unit)? = null,
    onReactions: () -> Unit = {},
    onEdit: (() -> Unit)? = null,
    onMention: ((MentionItem) -> Unit)? = null,
) {
    val time = java.text.SimpleDateFormat("HH:mm", java.util.Locale.getDefault()).format(java.util.Date(m.sentAtMs.toLong()))
    val queued = m.outgoing && m.status == MessageStatus.QUEUED
    // Long press (P11-d): react, copy the text, change it, send a failed
    // message again, or delete it. System lines have no menu.
    var menu by remember { mutableStateOf(false) }
    var moreReactions by remember { mutableStateOf(false) }
    @Suppress("DEPRECATION") // LocalClipboard is suspend-only; setText is all this needs
    val clipboard = androidx.compose.ui.platform.LocalClipboardManager.current
    val text = m.words
    val hasMenu = !m.isSystem && (text != null || onRetry != null || onDelete != null || onReply != null || onForward != null || onReact != null)
    val openMenu = if (hasMenu) ({ menu = true }) else null
    val links = remember(text) { text?.let(::findLinks).orEmpty() }
    val names = remember(text, m.mentions) { m.mentions.filter { text != null && it.start < it.end && it.end.toInt() <= text.length } }
    val uris = LocalUriHandler.current
    val haptics = LocalHapticFeedback.current
    val context = LocalContext.current
    fun openLink(link: Link) {
        runCatching { uris.openUri(link.url) }
            .onFailure { Toast.makeText(context, "No app here can open this link", Toast.LENGTH_SHORT).show() }
    }
    Box(Modifier.fillMaxWidth().then(if (flash) Modifier.clip(RoundedCornerShape(18.dp)).background(Mesh.TealTint) else Modifier)) {
    Column(
        Modifier.fillMaxWidth().combinedClickable(
            enabled = onInfo != null || hasMenu,
            onClick = { onInfo?.invoke() },
            onLongClick = openMenu,
            onLongClickLabel = if (hasMenu) "Message options" else null,
        ),
        horizontalAlignment = if (m.outgoing) Alignment.End else Alignment.Start,
    ) {
        if (sender != null && !m.outgoing) {
            Text(
                sender, fontSize = 12.sp, fontWeight = FontWeight.SemiBold, color = Mesh.TealDark,
                modifier = Modifier.padding(start = 10.dp, bottom = 2.dp),
            )
        }
        val shape = if (m.outgoing) RoundedCornerShape(18.dp, 18.dp, 6.dp, 18.dp) else RoundedCornerShape(18.dp, 18.dp, 18.dp, 6.dp)
        val (bg, fg, meta) = when {
            queued -> Triple(Mesh.QueuedBg, Mesh.Ink, Mesh.Muted)
            m.outgoing -> Triple(Mesh.Teal, Color.White, Mesh.OnTealSoft)
            else -> Triple(Mesh.Surface, Mesh.Ink, Mesh.Muted2)
        }
        val border = when {
            queued -> BorderStroke(1.5.dp, Mesh.QueuedBorder)
            !m.outgoing -> BorderStroke(1.dp, Mesh.Line)
            else -> null
        }
        Column(
            Modifier.widthIn(max = 300.dp).clip(shape).background(bg)
                .then(if (border != null) Modifier.border(border, shape) else Modifier)
                .padding(horizontal = 14.dp, vertical = 10.dp),
        ) {
            if (quote != null) {
                QuoteBox(quote, if (m.outgoing && !queued) Color.White else Mesh.TealDark, fg, Modifier.padding(bottom = 6.dp), openMenu, onQuote)
            }
            if (m.isDeleted) {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    Icon(Icons.Outlined.Block, contentDescription = null, tint = meta, modifier = Modifier.size(15.dp))
                    Text(messagePreview(m), color = meta, fontSize = 14.sp, fontStyle = FontStyle.Italic)
                }
            } else if (m.media?.isVoice == true) {
                VoiceContent(m, player, progress, fg, openMenu, onDownload)
            } else if (m.media != null) {
                MediaContent(m, progress, fg, openMenu, onOpen, onDownload)
            }
            // A photo's caption is as wide as the photo.
            if (text != null) Box(if (m.media != null) Modifier.width(240.dp).padding(top = 6.dp) else Modifier) {
                if (links.isNotEmpty() || names.isNotEmpty()) {
                    val onTeal = m.outgoing && !queued
                    LinkedText(
                        text, links, names, fg, if (onTeal) Color.White else Mesh.TealDark, Mesh.TealTint, ::openLink, onMention, onTap = onInfo,
                        onLongPress = if (hasMenu) ({ haptics.performHapticFeedback(HapticFeedbackType.LongPress); menu = true }) else null,
                    )
                } else {
                    Text(text, color = fg, fontSize = 15.sp, lineHeight = 21.sp)
                }
            }
            Row(
                Modifier.align(Alignment.End).padding(top = 4.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                val label = when {
                    !m.outgoing -> time
                    m.status == MessageStatus.QUEUED -> "Queued"
                    m.status == MessageStatus.MAILBOX -> "$time · In $name's mailbox"
                    m.status == MessageStatus.FAILED -> "$time · Not sent"
                    else -> time
                }
                if (m.expiresAtMs != null) Icon(Icons.Outlined.Timer, contentDescription = "Disappears", tint = meta, modifier = Modifier.size(12.dp))
                Text(if (m.edited && !m.isDeleted) "Edited · $label" else label, fontSize = 11.sp, color = meta)
                if (m.outgoing && !m.isDeleted) StatusIcon(m.status, meta, if (queued) meta else Color.White)
            }
        }
        if (m.reactions.isNotEmpty()) ReactionPill(m.reactions, onReactions)
        if (m.outgoing && m.status == MessageStatus.FAILED && !m.isDeleted) {
            Row(
                Modifier.padding(top = 2.dp, end = 4.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                Icon(Icons.Outlined.ErrorOutline, contentDescription = null, tint = Mesh.Red, modifier = Modifier.size(14.dp))
                Text(
                    if (onRetry != null) "Couldn't reach $name or their mailbox in time · press and hold to retry"
                    else "Couldn't reach $name or their mailbox in time",
                    color = Mesh.Red, fontSize = 12.sp,
                )
            }
        }
    }
    DropdownMenu(expanded = menu, onDismissRequest = { menu = false }) {
        if (onReact != null) {
            ReactionBar(m.ownReaction, onPick = { menu = false; onReact(it) }, onMore = { menu = false; moreReactions = true })
        }
        if (onReply != null) {
            DropdownMenuItem(text = { Text("Reply") }, onClick = { menu = false; onReply() })
        }
        if (onForward != null) {
            DropdownMenuItem(text = { Text("Forward") }, onClick = { menu = false; onForward() })
        }
        // Also the way to a link or a person with a screen reader, which sees the bubble as one.
        links.distinctBy { it.url }.take(3).forEach { link ->
            DropdownMenuItem(
                text = { Text("Open ${link.url.substringAfter("://")}", maxLines = 1, overflow = TextOverflow.Ellipsis) },
                onClick = { menu = false; openLink(link) },
            )
        }
        if (onMention != null && text != null) names.filter { it.contact != 0L }.distinctBy { it.identityKey }.take(3).forEach { who ->
            DropdownMenuItem(
                text = { Text("Who is ${text.substring(who.start.toInt(), who.end.toInt())}?", maxLines = 1, overflow = TextOverflow.Ellipsis) },
                onClick = { menu = false; onMention(who) },
            )
        }
        if (text != null) {
            DropdownMenuItem(text = { Text("Copy") }, onClick = {
                menu = false
                clipboard.setText(androidx.compose.ui.text.AnnotatedString(text))
            })
        }
        if (onEdit != null) {
            DropdownMenuItem(text = { Text("Edit") }, onClick = { menu = false; onEdit() })
        }
        if (onRetry != null) {
            DropdownMenuItem(text = { Text("Send again") }, onClick = { menu = false; onRetry() })
        }
        if (onDelete != null) {
            DropdownMenuItem(text = { Text("Delete", color = Mesh.Red) }, onClick = { menu = false; onDelete() })
        }
    }
    }
    if (moreReactions && onReact != null) {
        MoreReactionsDialog(m.ownReaction, onPick = { moreReactions = false; onReact(it) }, onDismiss = { moreReactions = false })
    }
}
