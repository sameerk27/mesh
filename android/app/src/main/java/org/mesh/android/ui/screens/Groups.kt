package org.mesh.android.ui.screens

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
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
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.Send
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material.icons.outlined.Group
import androidx.compose.material.icons.outlined.WarningAmber
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Checkbox
import androidx.compose.material3.CheckboxDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.navigation.NavHostController
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import org.mesh.android.core.MediaKind
import org.mesh.android.core.MeshRepository
import org.mesh.android.core.ToSend
import org.mesh.android.core.canChange
import org.mesh.android.core.canEdit
import org.mesh.android.core.canForward
import org.mesh.android.core.groupKey
import org.mesh.android.core.messagePreview
import org.mesh.android.core.picks
import org.mesh.android.core.reachNote
import org.mesh.android.core.trimmed
import org.mesh.android.core.userMessage
import org.mesh.android.core.words
import org.mesh.android.ui.Routes
import org.mesh.android.ui.components.Avatar
import org.mesh.android.ui.components.BackButton
import org.mesh.android.ui.components.Notice
import org.mesh.android.ui.components.PrimaryButton
import org.mesh.android.ui.components.SecondaryButton
import org.mesh.android.ui.components.dayLabel
import org.mesh.android.ui.rememberLoad
import org.mesh.android.ui.LoadOlderNearTop
import org.mesh.android.ui.rememberChatWindow
import org.mesh.android.ui.rememberUserCanSee
import org.mesh.android.ui.theme.Mesh
import org.mesh.ffi.ContactItem
import org.mesh.ffi.ContactStatus
import org.mesh.ffi.GroupItem
import org.mesh.ffi.GroupMemberItem
import org.mesh.ffi.GroupStatus
import org.mesh.ffi.MemberReceipt
import org.mesh.ffi.MemberRole
import org.mesh.ffi.Mention
import org.mesh.ffi.MentionItem
import org.mesh.ffi.MessageItem
import org.mesh.ffi.MessageStatus

/** Largest group, members included (PROTOCOL §5.5, D9). */
private const val MAX_MEMBERS = 50

// ───────────── new group ─────────────

/** Pick contacts whose app supports groups, then a name (§5.5.4 steps 1–2). */
@Composable
fun NewGroupScreen(repo: MeshRepository, nav: NavHostController) {
    val scope = rememberCoroutineScope()
    val contacts by rememberLoad(repo) { contacts().filter { it.status == ContactStatus.ACCEPTED } }
    var name by remember { mutableStateOf("") }
    var picked by remember { mutableStateOf(setOf<Long>()) }
    var busy by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<String?>(null) }
    Column(Modifier.fillMaxSize().statusBarsPadding().navigationBarsPadding().imePadding()) {
        Row(Modifier.padding(start = 4.dp, top = 8.dp), verticalAlignment = Alignment.CenterVertically) {
            BackButton("Back") { nav.popBackStack() }
            Text("New group", style = MaterialTheme.typography.headlineSmall)
        }
        OutlinedTextField(
            value = name,
            onValueChange = { if (it.toByteArray().size <= 64) name = it; error = null },
            label = { Text("Group name") },
            singleLine = true,
            keyboardOptions = KeyboardOptions(capitalization = KeyboardCapitalization.Sentences),
            modifier = Modifier.fillMaxWidth().padding(horizontal = 20.dp, vertical = 8.dp),
        )
        Text(
            "Everyone you add sees every member's name and ID, even people who aren't their contacts.",
            fontSize = 13.sp, color = Mesh.Muted, lineHeight = 18.sp,
            modifier = Modifier.padding(horizontal = 20.dp, vertical = 4.dp),
        )
        ContactPicker(
            contacts?.getOrNull().orEmpty(), picked, exclude = emptySet(), limit = MAX_MEMBERS - 1,
            modifier = Modifier.weight(1f),
        ) { picked = it }
        error?.let { Text(it, color = Mesh.Red, fontSize = 13.sp, modifier = Modifier.padding(horizontal = 20.dp, vertical = 4.dp)) }
        PrimaryButton(
            when {
                busy -> "Creating…"
                picked.isEmpty() -> "Pick people to invite"
                else -> "Create group and invite ${picked.size}"
            },
            enabled = !busy && name.isNotBlank() && picked.isNotEmpty(),
            modifier = Modifier.padding(20.dp),
            onClick = {
                busy = true
                scope.launch {
                    runCatching { repo.io { createGroup(name.trim(), picked.toList()) } }
                        .onSuccess { id ->
                            repo.refresh()
                            nav.navigate(Routes.group(id)) { popUpTo(Routes.NEW_GROUP) { inclusive = true } }
                        }
                        .onFailure { error = it.userMessage(); busy = false }
                }
            },
        )
    }
}

/** Invite more contacts to a group (admins only). */
@Composable
fun AddGroupMembersScreen(repo: MeshRepository, nav: NavHostController, groupId: Long) {
    val scope = rememberCoroutineScope()
    val contacts by rememberLoad(repo) { contacts().filter { it.status == ContactStatus.ACCEPTED } }
    val members by rememberLoad(repo, groupId) { groupMembers(groupId) }
    var picked by remember { mutableStateOf(setOf<Long>()) }
    var error by remember { mutableStateOf<String?>(null) }
    var busy by remember { mutableStateOf(false) }
    val inGroup = members?.getOrNull().orEmpty().mapNotNull { it.contact }.toSet()
    val room = MAX_MEMBERS - (members?.getOrNull()?.size ?: 0)

    Column(Modifier.fillMaxSize().statusBarsPadding().navigationBarsPadding()) {
        Row(Modifier.padding(start = 4.dp, top = 8.dp), verticalAlignment = Alignment.CenterVertically) {
            BackButton("Back") { nav.popBackStack() }
            Text("Add members", style = MaterialTheme.typography.headlineSmall)
        }
        ContactPicker(contacts?.getOrNull().orEmpty(), picked, inGroup, room, Modifier.weight(1f)) { picked = it }
        error?.let { Text(it, color = Mesh.Red, fontSize = 13.sp, modifier = Modifier.padding(horizontal = 20.dp, vertical = 4.dp)) }
        PrimaryButton(
            "Invite ${picked.size}",
            enabled = picked.isNotEmpty() && !busy,
            modifier = Modifier.padding(20.dp),
            onClick = {
                busy = true
                scope.launch {
                    runCatching { repo.io { inviteToGroup(groupId, picked.toList()) } }
                        .onSuccess { repo.refresh(); nav.popBackStack() }
                        .onFailure { error = it.userMessage() }
                    busy = false
                }
            },
        )
    }
}

@Composable
private fun ContactPicker(
    contacts: List<ContactItem>,
    picked: Set<Long>,
    exclude: Set<Long>,
    limit: Int,
    modifier: Modifier,
    onChange: (Set<Long>) -> Unit,
) {
    val list = contacts.filter { it.id !in exclude }.sortedBy { it.displayName.lowercase() }
    if (list.isEmpty()) {
        Text(
            "No contacts to add. Scan someone's QR code first.",
            color = Mesh.Muted, textAlign = TextAlign.Center,
            modifier = modifier.fillMaxWidth().padding(32.dp),
        )
        return
    }
    LazyColumn(modifier) {
        items(list, key = { it.id }) { c ->
            val on = c.id in picked
            val can = c.supportsGroups && (on || picked.size < limit)
            Row(
                Modifier.fillMaxWidth().clickable(enabled = can) { onChange(if (on) picked - c.id else picked + c.id) }
                    .padding(horizontal = 20.dp, vertical = 10.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(14.dp),
            ) {
                Avatar(c.id, c.displayName, 40.dp)
                Column(Modifier.weight(1f)) {
                    Text(c.displayName, fontWeight = FontWeight.SemiBold, fontSize = 16.sp, maxLines = 1, overflow = TextOverflow.Ellipsis)
                    if (!c.supportsGroups) Text("Their app needs an update for groups", fontSize = 12.sp, color = Mesh.Muted)
                }
                Checkbox(
                    checked = on, enabled = can, onCheckedChange = { onChange(if (on) picked - c.id else picked + c.id) },
                    colors = CheckboxDefaults.colors(checkedColor = Mesh.Teal),
                )
            }
        }
    }
}

// ───────────── invite ─────────────

/** An invite (§5.5.4 step 3): who invited us and every member, before we join. */
@Composable
fun GroupInviteScreen(repo: MeshRepository, nav: NavHostController, groupId: Long) {
    val scope = rememberCoroutineScope()
    val group by rememberLoad(repo, groupId) { group(groupId) }
    val members by rememberLoad(repo, groupId) { groupMembers(groupId) }
    val inviter by rememberLoad(repo, groupId) { group(groupId).invitedBy?.let { contact(it).displayName } }
    var error by remember { mutableStateOf<String?>(null) }
    var busy by remember { mutableStateOf(false) }
    var confirmDecline by remember { mutableStateOf(false) }
    val g = group?.getOrNull() ?: return

    fun answer(accept: Boolean) {
        if (busy) return // a double tap must not answer twice or pop twice
        busy = true
        error = null
        scope.launch {
            runCatching { repo.io { if (accept) acceptGroupInvite(groupId) else declineGroupInvite(groupId) } }
                .onSuccess {
                    repo.refresh()
                    nav.popBackStack()
                    if (accept) nav.navigate(Routes.group(groupId))
                }
                .onFailure { error = it.userMessage() }
            busy = false
        }
    }

    Column(Modifier.fillMaxSize().statusBarsPadding().navigationBarsPadding()) {
        Row(Modifier.padding(start = 4.dp, top = 8.dp), verticalAlignment = Alignment.CenterVertically) {
            BackButton("Back") { nav.popBackStack() }
            Text("Group invite", style = MaterialTheme.typography.headlineSmall)
        }
        Column(
            Modifier.weight(1f).verticalScroll(rememberScrollState()).padding(horizontal = 20.dp, vertical = 16.dp),
            verticalArrangement = Arrangement.spacedBy(16.dp),
        ) {
            Column(Modifier.fillMaxWidth(), horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Avatar(-g.id, g.name, 80.dp)
                Text(g.name, fontFamily = Mesh.Display, fontWeight = FontWeight.SemiBold, fontSize = 22.sp)
                Text(
                    "${inviter?.getOrNull() ?: "A contact"} invited you",
                    fontSize = 14.sp, color = Mesh.Muted,
                )
            }
            if (g.status != GroupStatus.INVITED) {
                Notice(Mesh.TealTint, Mesh.TealDark) {
                    Text(if (g.status == GroupStatus.JOINING) "You accepted. Waiting for an admin to add you." else "This invite was answered.")
                }
            }
            Notice(Mesh.AmberBg, Mesh.AmberInk) {
                Icon(Icons.Outlined.WarningAmber, contentDescription = null, modifier = Modifier.size(18.dp))
                Text(
                    "If you join, everyone below sees your name and ID and can message you through the group, even if they aren't your contacts.",
                    fontSize = 13.sp, lineHeight = 18.sp,
                )
            }
            Text("MEMBERS", fontSize = 12.sp, fontWeight = FontWeight.SemiBold, color = Mesh.Muted, letterSpacing = 0.6.sp)
            members?.getOrNull().orEmpty().forEach { MemberRow(it) }
        }
        error?.let { Text(it, color = Mesh.Red, fontSize = 13.sp, modifier = Modifier.padding(horizontal = 20.dp)) }
        if (g.status == GroupStatus.INVITED) {
            Column(Modifier.padding(20.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                PrimaryButton("Join group", onClick = { answer(true) }, enabled = !busy)
                SecondaryButton("Decline", onClick = { confirmDecline = true }, danger = true, enabled = !busy)
            }
        }
    }
    // A declined group leaves the chats list for good: ask first.
    if (confirmDecline) {
        AlertDialog(
            onDismissRequest = { confirmDecline = false },
            title = { Text("Decline the invite to ${g.name}?") },
            text = { Text("The group disappears from your chats. To join later, someone in it has to invite you again.") },
            confirmButton = {
                TextButton(onClick = { confirmDecline = false; answer(false) }) { Text("Decline", color = Mesh.Red) }
            },
            dismissButton = { TextButton(onClick = { confirmDecline = false }) { Text("Cancel") } },
        )
    }
}

// ───────────── conversation ─────────────

/** A group conversation: sender names, system lines, per-member status. */
@Composable
fun GroupConversationScreen(repo: MeshRepository, nav: NavHostController, groupId: Long, at: String? = null) {
    val scope = rememberCoroutineScope()
    val group by rememberLoad(repo, groupId) { group(groupId) }
    // Paged (P11-a), like a 1:1 chat.
    val window = rememberChatWindow(
        repo, groupId,
        page = { before, limit -> groupMessagesPage(groupId, before, limit) },
        from = { fromId, limit -> groupMessagesFrom(groupId, fromId, limit) },
    )
    val net by repo.net.collectAsState()
    val rules by repo.mediaRules.rules.collectAsState()
    val transfers by repo.transfers.collectAsState()
    var draft by remember(groupId) { mutableStateOf(repo.drafts.value[groupKey(groupId)].orEmpty()) }
    var answering by rememberAnswered(repo, groupKey(groupId))
    var flashed by remember { mutableStateOf<String?>(null) } // the message a tapped quote led to
    val focus = remember { FocusRequester() }
    var error by remember { mutableStateOf<String?>(null) }
    val actions = rememberChatActions(repo, groupKey(groupId)) { error = it }
    // A draft waits with its cursor and names while a message is changed.
    val drafted = remember(groupId) { Writing() }
    val changed = remember(actions.editing?.id) { actions.editing?.let { Writing(it.words.orEmpty(), it.picks()) } }
    val player = rememberVoicePlayer(repo, groupKey(groupId)) { error = it }
    val note = repo.voice.notes.collectAsState().value[groupKey(groupId)]
    var menu by remember { mutableStateOf(false) }
    var pending by rememberPendingMedia()
    var stranger by remember { mutableStateOf<ContactItem?>(null) }
    // Owned by the repository: a send carries on after leaving the chat.
    val preparing = repo.preparing.collectAsState().value[groupKey(groupId)]
    val sendError = repo.sendErrors.collectAsState().value[groupKey(groupId)]
    LaunchedEffect(sendError) {
        if (sendError != null) {
            error = sendError
            draft = repo.drafts.value[groupKey(groupId)].orEmpty() // what couldn't be sent is in there
            repo.sendErrorShown(groupKey(groupId))
        }
    }
    var info by remember { mutableStateOf<String?>(null) }
    var deleting by remember { mutableStateOf<MessageItem?>(null) }
    val list = window.messages
    val g = group?.getOrNull()
    val listState = rememberLazyListState()
    val canSend = g?.status == GroupStatus.JOINED

    // Not while locked or in the background: nobody has read them yet.
    val canSee = rememberUserCanSee(repo)
    LaunchedEffect(list.size, list.lastOrNull()?.id, canSee) {
        if (canSee && list.any { !it.outgoing && !it.isSystem && it.status != MessageStatus.READ }) {
            runCatching { repo.io { markGroupRead(groupId) } }.onSuccess { repo.refresh() }
        }
    }
    KeepPlace(window, listState, before = 0)
    LoadOlderNearTop(window, listState)
    StopWhenGone(player, window)
    LaunchedEffect(list.size, net, rules) { repo.io { repo.autoDownload(list) } }

    fun sendVoice() {
        repo.sendVoiceInBackground(groupKey(groupId), answering?.id)
        answering = null
    }

    fun edit(text: String) {
        draft = text
        repo.setDraft(groupKey(groupId), text)
    }

    fun send() {
        val text = draft.trim()
        if (text.isEmpty()) return
        val answered = answering
        val picked = drafted.pickedIn(draft).trimmed(draft)
        edit("")
        answering = null
        repo.sendTextInBackground(groupKey(groupId), text, answered?.id, picked) {
            draft = it
            if (answering == null) answering = answered
        }
    }

    fun jumpTo(id: String, missing: String? = null) {
        scope.launch {
            if (scrollToMessage(window, listState, id, before = 0)) {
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

    /** The user tapped somebody's name in a message. */
    fun see(m: MentionItem) {
        scope.launch {
            runCatching { repo.io { contact(m.contact) } }.onSuccess {
                when (it.status) {
                    ContactStatus.GROUP_PEER -> stranger = it
                    ContactStatus.REQUEST -> nav.navigate(Routes.request(it.id))
                    else -> nav.navigate(Routes.contact(it.id))
                }
            }.onFailure { error = it.userMessage() }
        }
    }

    fun sendMedia(p: List<PendingMedia>, original: Boolean, caption: String?, picked: List<Mention>) {
        pending = null
        repo.sendMediaInBackground(groupKey(groupId), p.map { it.uri to it.kind }, original, answering?.id, caption, picked)
        answering = null
    }

    Column(Modifier.fillMaxSize().imePadding()) {
        Row(
            Modifier.fillMaxWidth().background(Mesh.Surface).statusBarsPadding().padding(start = 4.dp, end = 8.dp, top = 8.dp, bottom = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            BackButton("Back to chats") { nav.popBackStack() }
            Avatar(-groupId, g?.name ?: "", 40.dp)
            Column(
                Modifier.weight(1f).clip(RoundedCornerShape(8.dp)).clickable { nav.navigate(Routes.groupInfo(groupId)) }
                    .padding(start = 6.dp, top = 2.dp, bottom = 2.dp),
                verticalArrangement = Arrangement.spacedBy(2.dp),
            ) {
                Text(g?.name ?: "", fontWeight = FontWeight.SemiBold, fontSize = 16.sp, maxLines = 1, overflow = TextOverflow.Ellipsis)
                Text(g?.let { "${it.memberCount} members" } ?: "", fontSize = 12.sp, color = Mesh.Muted)
            }
            Box {
                IconButton(onClick = { menu = true }) {
                    Icon(Icons.Filled.MoreVert, contentDescription = "Group options", tint = Mesh.Ink)
                }
                DropdownMenu(expanded = menu, onDismissRequest = { menu = false }) {
                    DropdownMenuItem(text = { Text("Search") }, onClick = { menu = false; nav.navigate(Routes.search(groupKey(groupId))) })
                    DropdownMenuItem(text = { Text("Group info") }, onClick = { menu = false; nav.navigate(Routes.groupInfo(groupId)) })
                }
            }
        }
        HorizontalDivider(color = Mesh.Line)
        if (g?.outOfSync == true) OutOfSyncBanner()

        val reversed = list.asReversed()
        val held = remember(list) { list.associateBy { it.id } }
        // An empty list would forget how far it was scrolled.
        if (!window.loaded) Box(Modifier.weight(1f)) else LazyColumn(
            Modifier.weight(1f).fillMaxWidth().padding(horizontal = 14.dp),
            state = listState,
            reverseLayout = true,
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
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
                    if (m.isSystem) {
                        SystemLine(m)
                    } else {
                        // The previous message by the same author needs no name above it.
                        val sameAuthor = older != null && !older.isSystem && !older.outgoing && older.contact == m.contact
                        val quote = rememberQuote(repo, m, held, "")
                        Bubble(
                            m, "a member", transfers[m.id], player,
                            onOpen = { nav.navigate(Routes.groupMedia(groupId, m.id)) },
                            onDownload = { scope.launch { runCatching { repo.io { downloadMedia(m.id) } }.onFailure { error = it.userMessage() } } },
                            sender = if (sameAuthor) null else (m.senderName ?: "Someone"),
                            onInfo = if (m.outgoing && !m.isDeleted) ({ info = m.id }) else null,
                            // "Send again" is in the info sheet: it can fail for some members only.
                            onDelete = { deleting = m },
                            onReply = if (canSend && !m.isDeleted) ({ actions.stopEditing(); answering = m }) else null,
                            onForward = if (m.canForward) ({ repo.pickChatsFor(ToSend.Forward(m)) }) else null,
                            quote = quote,
                            onQuote = quote?.id?.let { id -> { jumpTo(id) } },
                            flash = flashed == m.id,
                            onReact = if (canSend && !m.isDeleted) ({ actions.react(m, it) }) else null,
                            onReactions = { actions.reactionsOf = m.id },
                            onEdit = if (canSend && note == null && m.canEdit(System.currentTimeMillis())) ({ answering = null; actions.edit(m) }) else null,
                            onMention = ::see,
                        )
                    }
                }
            }
            if (window.loaded && list.isEmpty()) {
                item {
                    Text(
                        "Group messages are end-to-end encrypted. Only members can read them.",
                        color = Mesh.Muted, fontSize = 13.sp, textAlign = TextAlign.Center,
                        modifier = Modifier.fillMaxWidth().padding(24.dp),
                    )
                }
            }
        }

        error?.let { Text(it, color = Mesh.Red, fontSize = 13.sp, modifier = Modifier.padding(horizontal = 16.dp, vertical = 4.dp)) }
        preparing?.let {
            Row(
                Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 6.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                CircularProgressIndicator(color = Mesh.Teal, strokeWidth = 2.dp, modifier = Modifier.size(16.dp))
                Text("Preparing…", fontSize = 13.sp, color = Mesh.Muted)
            }
        }
        val editing = actions.editing
        val text = if (g != null && !canSend) "" else if (editing != null) actions.editText else draft
        val who = rememberMentionables(repo, groupId, wanted = '@' in text || pending != null, editing)
        pending?.let { p ->
            SendMediaDialog(p, g?.name ?: "", onSend = { original, caption, picked -> sendMedia(p, original, caption, picked) }, onDismiss = { pending = null }, who)
        }
        stranger?.let { c ->
            AlertDialog(
                onDismissRequest = { stranger = null },
                title = { Text(c.displayName) },
                text = { Text("They aren't one of your contacts. You only share a group.\n\nID ${c.shortId}") },
                confirmButton = { TextButton(onClick = { stranger = null }) { Text("Close") } },
            )
        }
        deleting?.let { m ->
            fun letGo() {
                deleting = null
                if (answering?.id == m.id) answering = null
                if (actions.editing?.id == m.id) actions.stopEditing()
                if (player.current == m.id) player.stop()
            }
            DeleteMessageDialog(
                "The other members keep theirs.",
                onDismiss = { deleting = null },
                onDelete = {
                    letGo()
                    repo.change(groupKey(groupId), { error = it }) { deleteMessage(m.id) }
                },
                onEveryone = if (canSend && m.canChange(System.currentTimeMillis())) ({ letGo(); actions.deleteForEveryone(m) }) else null,
                caveat = if (g?.supportsChanges == false) "Members with an older Mesh still see it." else null,
            )
        }
        ReactionsShown(actions, list)
        info?.let { id -> ReceiptsDialog(repo, id) { info = null } }

        HorizontalDivider(color = Mesh.Line)
        fun type(text: String) {
            if (editing != null) actions.editText = text else edit(text)
            error = null
        }
        // Not for what stands in the box but wasn't typed there: it has no cursor yet.
        val box = changed ?: drafted
        val found = if (note == null && box.value.text == text) box.suggested(who) else null
        if (found != null) MentionPicker(found) {
            box.pick(found, it)
            type(box.value.text)
        }
        answering?.let { m -> ReplyBar(quoteOf(m, "")) { answering = null } }
        if (editing != null) ReplyBar(Quote(null, "Editing", messagePreview(editing)), cancel = "Stop editing") { actions.stopEditing() }
        if (note != null) VoiceBar(note, onDiscard = { repo.voice.discard(groupKey(groupId)) }, onSend = ::sendVoice)
        else Row(
            Modifier.fillMaxWidth().background(Mesh.Surface).navigationBarsPadding().padding(10.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            AttachButton(enabled = canSend && preparing == null && editing == null) { pending = it; error = null }
            val picture = rememberKeyboardPictures(
                refusal = noPicture(editing != null, preparing != null),
                asking = { pending != null },
                onError = { error = it },
            ) { pending = it; error = null }
            MessageField(
                text,
                onChange = ::type,
                enabled = canSend,
                placeholder = when (g?.status) {
                    GroupStatus.JOINED -> if (editing != null) "Edit message" else "Message"
                    GroupStatus.JOINING -> "Waiting for an admin to add you"
                    GroupStatus.REMOVED -> "You were removed from this group"
                    GroupStatus.LEFT -> "You left this group"
                    else -> ""
                },
                focus, picture, Modifier.weight(1f), box, who,
            )
            when {
                editing != null -> RoundButton(Icons.Filled.Check, "Save", enabled = actions.canSave && canSend) { actions.save(box.pickedIn(text)) }
                draft.isBlank() && canSend -> MicButton(repo, groupKey(groupId), player) { error = it }
                else -> RoundButton(Icons.AutoMirrored.Filled.Send, "Send", enabled = draft.isNotBlank() && canSend, onClick = ::send)
            }
        }
    }
}

@Composable
private fun OutOfSyncBanner() {
    Notice(Mesh.AmberBg, Mesh.AmberInk, Modifier.padding(12.dp)) {
        Icon(Icons.Outlined.WarningAmber, contentDescription = null, modifier = Modifier.size(18.dp))
        Text(
            "Members disagree about who is in this group. An admin may have sent different changes to different people.",
            fontSize = 13.sp, lineHeight = 18.sp,
        )
    }
}

/** Each member's status for one of our messages (§5.5.7). */
@Composable
private fun ReceiptsDialog(repo: MeshRepository, messageId: String, onDismiss: () -> Unit) {
    val scope = rememberCoroutineScope()
    val receipts by rememberLoad(repo, messageId) { messageReceipts(messageId) }
    val list = receipts?.getOrNull().orEmpty()
    // P11-d: a copy that failed for some members can go again, to them only.
    // The bubble can't show it: it leaves failed copies out while any other is left.
    val failed = list.count { it.status == MessageStatus.FAILED }
    var sending by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<String?>(null) }
    AlertDialog(
        onDismissRequest = onDismiss,
        confirmButton = {
            Row {
                if (failed > 0) {
                    TextButton(enabled = !sending, onClick = {
                        sending = true
                        error = null
                        scope.launch {
                            runCatching { repo.io { resend(messageId) } }
                                .onSuccess { repo.refresh() }
                                .onFailure { error = it.userMessage() }
                            sending = false
                        }
                    }) { Text(if (failed == 1) "Send again to 1 member" else "Send again to $failed members", color = Mesh.TealDark) }
                }
                TextButton(onClick = onDismiss) { Text("Close") }
            }
        },
        title = { Text("Message info") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                if (receipts != null && list.isEmpty()) Text("No members to show.", color = Mesh.Muted)
                list.sortedBy { it.displayName.lowercase() }.forEach { ReceiptRow(it) }
                error?.let { Text(it, color = Mesh.Red, fontSize = 13.sp) }
            }
        },
    )
}

@Composable
private fun ReceiptRow(r: MemberReceipt) {
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
        Text(r.displayName.ifEmpty { "Member" }, fontSize = 15.sp, modifier = Modifier.weight(1f), maxLines = 1, overflow = TextOverflow.Ellipsis)
        Text(
            when (r.status) {
                MessageStatus.QUEUED -> "Queued"
                // Or another member has it for them (§5.5.7).
                MessageStatus.MAILBOX -> "On its way"
                MessageStatus.SENT -> "Sent"
                MessageStatus.DELIVERED -> "Delivered"
                MessageStatus.READ -> "Read"
                MessageStatus.FAILED -> "Not sent"
            },
            fontSize = 13.sp, color = if (r.status == MessageStatus.FAILED) Mesh.Red else Mesh.Muted,
        )
    }
}

// ───────────── info ─────────────

/** Members and roles; add, remove, make admin, rename, mute, leave (§5.5.4). */
@Composable
fun GroupInfoScreen(repo: MeshRepository, nav: NavHostController, groupId: Long) {
    val scope = rememberCoroutineScope()
    val group by rememberLoad(repo, groupId) { group(groupId) }
    val members by rememberLoad(repo, groupId) { groupMembers(groupId) }
    var error by remember { mutableStateOf<String?>(null) }
    var renaming by remember { mutableStateOf(false) }
    var confirmLeave by remember { mutableStateOf(false) }
    var confirmDelete by remember { mutableStateOf(false) }
    var acting by remember { mutableStateOf<GroupMemberItem?>(null) }
    var removing by remember { mutableStateOf<GroupMemberItem?>(null) }
    val g = group?.getOrNull() ?: return
    val admin = g.myRole == MemberRole.ADMIN
    val joined = g.status == GroupStatus.JOINED
    val list = members?.getOrNull().orEmpty().sortedWith(compareBy({ !it.isMe }, { it.role != MemberRole.ADMIN }, { it.displayName.lowercase() }))

    fun act(block: suspend () -> Unit) = scope.launch {
        runCatching { block() }.onSuccess { repo.refresh() }.onFailure { error = it.userMessage() }
    }

    Column(Modifier.fillMaxSize().statusBarsPadding().navigationBarsPadding()) {
        Row(Modifier.padding(start = 4.dp, top = 8.dp), verticalAlignment = Alignment.CenterVertically) {
            BackButton("Back") { nav.popBackStack() }
            Text("Group info", style = MaterialTheme.typography.headlineSmall)
        }
        Column(
            Modifier.weight(1f).verticalScroll(rememberScrollState()).padding(horizontal = 20.dp, vertical = 12.dp),
            verticalArrangement = Arrangement.spacedBy(14.dp),
        ) {
            Column(Modifier.fillMaxWidth(), horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(6.dp)) {
                Avatar(-g.id, g.name, 80.dp)
                Text(g.name, fontFamily = Mesh.Display, fontWeight = FontWeight.SemiBold, fontSize = 22.sp)
                Text("${g.memberCount} members", fontSize = 14.sp, color = Mesh.Muted)
                if (admin && joined) TextButton(onClick = { renaming = true }) { Text("Rename", color = Mesh.TealDark) }
            }
            if (g.outOfSync) OutOfSyncBanner()
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text("Mute notifications", fontSize = 16.sp, modifier = Modifier.weight(1f))
                Switch(checked = g.muted, onCheckedChange = { on -> act { repo.io { setGroupMuted(groupId, on) } } })
            }
            if (g.muted) Row(verticalAlignment = Alignment.CenterVertically) {
                Column(Modifier.weight(1f)) {
                    Text("Except when I'm mentioned", fontSize = 16.sp)
                    Text("Messages with @ and your name still notify you.", fontSize = 13.sp, color = Mesh.Muted, lineHeight = 18.sp)
                }
                Switch(checked = g.tellMentions, onCheckedChange = { on -> act { repo.io { setGroupTellMentions(groupId, on) } } })
            }
            if (joined) TimerSetting(repo, groupKey(groupId), note = if (admin) null else "Only an admin can change this.")
            HorizontalDivider(color = Mesh.Line)
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text("MEMBERS", fontSize = 12.sp, fontWeight = FontWeight.SemiBold, color = Mesh.Muted, letterSpacing = 0.6.sp, modifier = Modifier.weight(1f))
                if (admin && joined) TextButton(onClick = { nav.navigate(Routes.groupAdd(groupId)) }) { Text("Add members", color = Mesh.TealDark) }
            }
            list.forEach { m ->
                MemberRow(m, onClick = if (admin && joined && !m.isMe) ({ acting = m }) else null)
            }
            error?.let { Text(it, color = Mesh.Red, fontSize = 13.sp) }
        }
        Column(Modifier.padding(20.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
            // P11-d, D18: this phone only; the group and its members stay.
            SecondaryButton("Delete chat", onClick = { confirmDelete = true }, danger = true)
            if (joined) SecondaryButton("Leave group", onClick = { confirmLeave = true }, danger = true)
        }
    }

    if (confirmDelete) {
        AlertDialog(
            onDismissRequest = { confirmDelete = false },
            title = { Text("Delete the messages in ${g.name}?") },
            text = { Text("They're deleted from this phone only. You stay in the group, and the other members keep theirs.") },
            confirmButton = {
                TextButton(onClick = {
                    confirmDelete = false
                    act {
                        repo.io { deleteGroupChat(groupId) }
                        repo.chatDeleted(groupKey(groupId))
                    }
                }) { Text("Delete", color = Mesh.Red) }
            },
            dismissButton = { TextButton(onClick = { confirmDelete = false }) { Text("Cancel") } },
        )
    }

    if (renaming) {
        var name by remember { mutableStateOf(g.name) }
        AlertDialog(
            onDismissRequest = { renaming = false },
            title = { Text("Rename group") },
            text = {
                OutlinedTextField(name, { if (it.toByteArray().size <= 64) name = it }, singleLine = true, label = { Text("Group name") })
            },
            confirmButton = {
                TextButton(enabled = name.isNotBlank(), onClick = {
                    renaming = false
                    act { repo.io { renameGroup(groupId, name.trim()) } }
                }) { Text("Save") }
            },
            dismissButton = { TextButton(onClick = { renaming = false }) { Text("Cancel") } },
        )
    }
    if (confirmLeave) {
        val lastAdmin = admin && list.count { it.role == MemberRole.ADMIN } == 1 && list.size > 1
        AlertDialog(
            onDismissRequest = { confirmLeave = false },
            title = { Text("Leave ${g.name}?") },
            text = {
                Text(
                    if (lastAdmin) "You're the only admin, so another member becomes admin when you leave. You'll keep the messages on this phone."
                    else "You'll stop getting messages from this group. You'll keep the messages on this phone.",
                )
            },
            confirmButton = {
                TextButton(onClick = {
                    confirmLeave = false
                    act { repo.io { leaveGroup(groupId) }; nav.popBackStack() }
                }) { Text("Leave", color = Mesh.Red) }
            },
            dismissButton = { TextButton(onClick = { confirmLeave = false }) { Text("Cancel") } },
        )
    }
    acting?.let { m ->
        AlertDialog(
            onDismissRequest = { acting = null },
            title = { Text(m.displayName) },
            text = { Text("ID ${m.shortId}") },
            confirmButton = {
                Column {
                    if (m.role == MemberRole.ADMIN) {
                        TextButton(onClick = { acting = null; act { repo.io { setGroupRole(groupId, m.identityKey, MemberRole.MEMBER) } } }) {
                            Text("Remove as admin")
                        }
                    } else {
                        TextButton(onClick = { acting = null; act { repo.io { setGroupRole(groupId, m.identityKey, MemberRole.ADMIN) } } }) {
                            Text("Make admin")
                        }
                    }
                    TextButton(onClick = { acting = null; removing = m }) {
                        Text("Remove from group", color = Mesh.Red)
                    }
                    TextButton(onClick = { acting = null }) { Text("Cancel") }
                }
            },
        )
    }
    removing?.let { m ->
        AlertDialog(
            onDismissRequest = { removing = null },
            title = { Text("Remove ${m.displayName}?") },
            text = { Text("${m.displayName} stops getting this group's messages. To bring them back, an admin has to invite them again.") },
            confirmButton = {
                TextButton(onClick = { removing = null; act { repo.io { removeGroupMember(groupId, m.identityKey) } } }) {
                    Text("Remove", color = Mesh.Red)
                }
            },
            dismissButton = { TextButton(onClick = { removing = null }) { Text("Cancel") } },
        )
    }
}

@Composable
private fun MemberRow(m: GroupMemberItem, onClick: (() -> Unit)? = null) {
    Row(
        Modifier.fillMaxWidth().clip(RoundedCornerShape(12.dp))
            .then(if (onClick != null) Modifier.clickable(onClick = onClick) else Modifier)
            .padding(vertical = 6.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        // 0 is us, and has our photo.
        Avatar(if (m.isMe) 0L else m.contact ?: Long.MIN_VALUE, m.displayName, 40.dp)
        Column(Modifier.weight(1f)) {
            Text(
                if (m.isMe) "You" else m.displayName,
                fontWeight = FontWeight.SemiBold, fontSize = 15.sp, maxLines = 1, overflow = TextOverflow.Ellipsis,
            )
            if (!m.isMe && !m.isContact) Text("Not a contact · ID ${m.shortId}", fontSize = 12.sp, color = Mesh.AmberInk)
            m.reachNote()?.let { Text(it, fontSize = 12.sp, lineHeight = 16.sp, color = if (m.cutOff) Mesh.Red else Mesh.Muted) }
        }
        if (m.role == MemberRole.ADMIN) {
            Row(
                Modifier.clip(RoundedCornerShape(8.dp)).background(Mesh.TealTint).padding(horizontal = 8.dp, vertical = 3.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                Icon(Icons.Outlined.Group, contentDescription = null, tint = Mesh.TealDark, modifier = Modifier.size(12.dp))
                Text("Admin", fontSize = 12.sp, color = Mesh.TealDark, fontWeight = FontWeight.SemiBold)
            }
        }
    }
}
