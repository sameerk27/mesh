package org.mesh.android.ui.screens

import android.Manifest
import android.os.Build
import android.widget.Toast
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.defaultMinSize
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.outlined.Archive
import androidx.compose.material.icons.outlined.ErrorOutline
import androidx.compose.material.icons.outlined.Group
import androidx.compose.material.icons.outlined.GroupAdd
import androidx.compose.material.icons.outlined.NotificationsOff
import androidx.compose.material.icons.outlined.PushPin
import androidx.compose.material.icons.outlined.QrCode2
import androidx.compose.material.icons.outlined.Schedule
import androidx.compose.material.icons.outlined.Search
import androidx.compose.material.icons.outlined.Settings
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.FloatingActionButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.compose.LifecycleResumeEffect
import androidx.navigation.NavHostController
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.launch
import org.mesh.android.core.BatteryExemption
import org.mesh.android.core.DATA_COST
import org.mesh.android.core.MeshRepository
import org.mesh.android.core.NetKind
import org.mesh.android.core.NodeRole
import org.mesh.android.core.Suggestion
import org.mesh.android.core.canAskNotifications
import org.mesh.android.core.Unsent
import org.mesh.android.core.groupKey
import org.mesh.android.core.inOrder
import org.mesh.android.core.messagePreview
import org.mesh.android.core.nextSuggestion
import org.mesh.android.core.stripLine
import org.mesh.android.core.unsent
import org.mesh.android.core.userMessage
import org.mesh.android.ui.Routes
import org.mesh.android.ui.go
import org.mesh.android.ui.attempt
import org.mesh.android.ui.components.Avatar
import org.mesh.android.ui.components.BackButton
import org.mesh.android.ui.components.timeLabel
import org.mesh.android.ui.rememberLoad
import org.mesh.android.ui.theme.Mesh
import org.mesh.ffi.ChatSummary
import org.mesh.ffi.ConnectionInfo
import org.mesh.ffi.ContactStatus
import org.mesh.ffi.GroupItem
import org.mesh.ffi.GroupStatus

/** Screen 2: chats list with the connection strip. */
@Composable
fun ChatsScreen(repo: MeshRepository, nav: NavHostController) {
    val chats = rememberChats(repo)
    val archived by repo.archived.collectAsState()
    val contacts by rememberLoad(repo) { contacts() }
    val connection by repo.connection.collectAsState()
    val net by repo.net.collectAsState()

    Box(Modifier.fillMaxSize()) {
        Column(Modifier.fillMaxSize().statusBarsPadding()) {
            Row(
                Modifier.fillMaxWidth().padding(start = 20.dp, end = 16.dp, top = 20.dp, bottom = 12.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text("Chats", style = MaterialTheme.typography.headlineMedium, modifier = Modifier.weight(1f))
                IconButton(onClick = { nav.navigate(Routes.search()) }) {
                    Icon(Icons.Outlined.Search, contentDescription = "Search", tint = Mesh.Ink)
                }
                IconButton(onClick = { nav.navigate(Routes.NEW_GROUP) }) {
                    Icon(Icons.Outlined.GroupAdd, contentDescription = "New group", tint = Mesh.Ink)
                }
                IconButton(onClick = { nav.navigate(Routes.ADD) }) {
                    Icon(Icons.Outlined.QrCode2, contentDescription = "My QR code", tint = Mesh.Ink)
                }
                IconButton(onClick = { nav.navigate(Routes.SETTINGS) }) {
                    Icon(Icons.Outlined.Settings, contentDescription = "Settings", tint = Mesh.Ink)
                }
            }
            ConnectionStrip(connection, net) { go(nav, Routes.NETWORK) }
            val people = contacts?.getOrNull().orEmpty()
            val pending = people.count { it.status == ContactStatus.REQUEST }
            if (pending > 0) {
                Row(
                    Modifier.padding(horizontal = 16.dp, vertical = 4.dp).fillMaxWidth().clip(RoundedCornerShape(14.dp))
                        .background(Mesh.AmberBg).clickable { go(nav, Routes.CONTACTS) }.padding(12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(
                        if (pending == 1) "1 contact request" else "$pending contact requests",
                        color = Mesh.AmberInk, fontWeight = FontWeight.SemiBold, fontSize = 15.sp,
                    )
                }
            }
            Suggestions(repo, nav, hasContacts = people.any { it.status == ContactStatus.ACCEPTED })
            val (away, list) = chats.orEmpty().partition { it.chat in archived }
            when {
                // An empty list would forget how far it was scrolled.
                chats == null -> Spacer(Modifier.weight(1f))
                chats.isEmpty() -> Empty(Modifier.weight(1f)) { nav.navigate(Routes.ADD) }
                else -> ChatList(
                    repo, nav, list, Modifier.weight(1f),
                    top = if (away.isEmpty()) null else ({ ArchivedRow(away) { nav.navigate(Routes.ARCHIVED) } }),
                )
            }
        }
        FloatingActionButton(
            onClick = { nav.navigate(Routes.ADD) },
            containerColor = Mesh.Teal,
            contentColor = Color.White,
            shape = RoundedCornerShape(18.dp),
            modifier = Modifier.align(Alignment.BottomEnd).padding(20.dp).size(60.dp),
        ) { Icon(Icons.Filled.Add, contentDescription = "Add contact", modifier = Modifier.size(26.dp)) }
    }
}

/**
 * What Mesh asks for after the first contact, one at a time ([nextSuggestion]).
 * Always in the composition: the answers from the system come back here once
 * the card is gone.
 */
@Composable
private fun Suggestions(repo: MeshRepository, nav: NavHostController, hasContacts: Boolean) {
    val context = LocalContext.current
    val alwaysOn by repo.settings.alwaysOn.collectAsState()
    val role by repo.settings.nodeRole.collectAsState()
    val backgroundPutOff by repo.settings.backgroundPutOff.collectAsState()
    val lastBackup by repo.settings.lastBackup.collectAsState()
    val autoBackup by repo.autoBackup.state.collectAsState()
    val backupPutOff by repo.settings.backupPutOff.collectAsState()
    val answered by repo.settings.suggestionAnswered.collectAsState()

    // Both can change in the system's settings while we're away.
    var exempt by remember { mutableStateOf(BatteryExemption.granted(context)) }
    var silent by remember { mutableStateOf(repo.canAskNotifications()) }
    LifecycleResumeEffect(Unit) {
        exempt = BatteryExemption.granted(context)
        silent = repo.canAskNotifications()
        onPauseOrDispose { }
    }
    val stoppable = alwaysOn && !exempt
    fun keepRunning() {
        if (!stoppable) return
        repo.lock.leavingOnPurpose()
        BatteryExemption.request(context)
    }
    // Two system questions at once would bury one: the second follows the answer to the first.
    val ask = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { keepRunning() }
    val (holdMessages, networkDialog) = rememberHelperStarter(repo)
    networkDialog()

    val next = nextSuggestion(
        hasContacts,
        needsPermission = stoppable || silent,
        backgroundPutOffMs = backgroundPutOff,
        backedUp = lastBackup > 0 || autoBackup != null, // automatic ones that fail say so themselves
        backupPutOffMs = backupPutOff,
        canHold = role == NodeRole.OFF && !repo.settings.helperOffered,
        answeredMs = answered,
        nowMs = System.currentTimeMillis(),
    ) ?: return
    val later = { repo.settings.answered(next) }
    when (next) {
        Suggestion.BACKGROUND -> SuggestionCard(
            if (stoppable) "Get messages while Mesh is closed" else "Turn on notifications",
            if (stoppable) {
                "Android may stop Mesh to save battery. Allow it to run in the background" +
                    (if (silent) " and to notify you" else "") + ", so messages reach you. " +
                    "Staying connected takes battery and data, also mobile data: $DATA_COST."
            } else "Then you know when a message arrives.",
            "Allow",
            onAccept = {
                later()
                if (silent && Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                    repo.settings.askedNotifications = true
                    ask.launch(Manifest.permission.POST_NOTIFICATIONS)
                } else keepRunning()
            },
            onLater = later,
        )
        // There may be one that an older version made: those kept no record.
        Suggestion.BACKUP -> SuggestionCard(
            "Make a backup",
            "If you lose this phone, nobody can restore your identity and contacts without one.",
            "Back up",
            onAccept = {
                repo.settings.restSuggestions()
                nav.navigate(Routes.BACKUP)
            },
            onLater = later,
        )
        Suggestion.HOLD_MESSAGES -> SuggestionCard(
            "Hold messages for friends?",
            "While it charges on Wi-Fi, this phone can keep encrypted messages for friends whose phones are off, up to 512 MB. " +
                "Your friends, people who write to them and anyone with your code can see your home internet address, and when this runs. " +
                "You can turn it off in Settings.",
            "Turn on",
            onAccept = {
                later()
                holdMessages()
            },
            onLater = later,
        )
    }
}

@Composable
private fun SuggestionCard(title: String, text: String, accept: String, onAccept: () -> Unit, onLater: () -> Unit) {
    Column(
        Modifier.padding(horizontal = 16.dp, vertical = 4.dp).fillMaxWidth().clip(RoundedCornerShape(14.dp))
            .background(Mesh.TealTint).padding(start = 12.dp, end = 12.dp, top = 12.dp, bottom = 4.dp),
        verticalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        Text(title, color = Mesh.TealDark, fontWeight = FontWeight.SemiBold, fontSize = 15.sp)
        Text(text, color = Mesh.TealDark, fontSize = 13.sp, lineHeight = 18.sp)
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            TextButton(onClick = onAccept) { Text(accept, color = Mesh.TealDark, fontWeight = FontWeight.SemiBold) }
            TextButton(onClick = onLater) { Text("Not now", color = Mesh.TealDark) }
        }
    }
}

/** The chats the user put away. */
@Composable
fun ArchivedScreen(repo: MeshRepository, nav: NavHostController) {
    val archived by repo.archived.collectAsState()
    val list = rememberChats(repo)?.filter { it.chat in archived }
    Column(Modifier.fillMaxSize().statusBarsPadding()) {
        Row(Modifier.padding(start = 4.dp, top = 8.dp, bottom = 4.dp), verticalAlignment = Alignment.CenterVertically) {
            BackButton("Back") { nav.popBackStack() }
            Text("Archived", style = MaterialTheme.typography.headlineSmall)
        }
        Text(
            if (list != null && list.isEmpty()) "Nothing here. Press and hold a chat to archive it."
            else "A new message brings a chat back to the list, unless you muted it.",
            fontSize = 13.sp, color = Mesh.Muted, lineHeight = 18.sp, modifier = Modifier.padding(horizontal = 20.dp, vertical = 4.dp),
        )
        if (list != null) ChatList(repo, nav, list, Modifier.weight(1f))
    }
}

/**
 * 1:1 chats and groups in one list: pinned ones, then newest activity first.
 * Groups we left or declined drop out; a left group's history stays reachable
 * only while it still has messages. Null until they are loaded.
 */
@Composable
private fun rememberChats(repo: MeshRepository): List<ChatEntry>? {
    val chats by rememberLoad(repo) { chats() }
    val groups by rememberLoad(repo) { groups() }
    val pinned by repo.pinned.collectAsState()
    val people = chats ?: return null
    return remember(people, groups, pinned) {
        val all = buildList<ChatEntry> {
            people.getOrNull().orEmpty().forEach { add(ChatEntry.Direct(it)) }
            groups?.getOrNull().orEmpty()
                .filter { it.status != GroupStatus.DECLINED && (it.status != GroupStatus.LEFT || it.last != null) }
                .forEach { add(ChatEntry.Group(it)) }
        }
        inOrder(all, pinned, { it.chat }, { it.sortKey })
    }
}

@Composable
private fun ChatList(
    repo: MeshRepository,
    nav: NavHostController,
    list: List<ChatEntry>,
    modifier: Modifier,
    top: (@Composable () -> Unit)? = null,
) {
    val scope = rememberCoroutineScope()
    // The list keeps the row that is first on screen in its place, and a chat
    // that was just pinned or got a message would go above it, out of sight.
    val state = rememberLazyListState()
    DisposableEffect(list.map { it.key }, top != null) {
        if (state.firstVisibleItemIndex == 0 && state.firstVisibleItemScrollOffset == 0) state.requestScrollToItem(0)
        onDispose {}
    }
    val pinned by repo.pinned.collectAsState()
    val archived by repo.archived.collectAsState()
    val drafts by repo.drafts.collectAsState()
    val muted by repo.mutedContacts.collectAsState()
    val typing by repo.typing.collectAsState()
    LazyColumn(modifier, state) {
        if (top != null) item(key = "archived") { top() }
        items(list, key = { it.key }) { e ->
            val isPinned = e.chat in pinned
            when (e) {
                is ChatEntry.Direct -> {
                    val id = e.chat
                    WithChatMenu(repo, scope, id, isPinned, id in archived, id in muted, onOpen = { nav.navigate(Routes.chat(id)) }) {
                        ChatRow(it, e.s, drafts[id], id in muted, id in typing, isPinned)
                    }
                }
                is ChatEntry.Group -> {
                    val invited = e.g.status == GroupStatus.INVITED
                    WithChatMenu(
                        repo, scope, e.chat, isPinned, e.chat in archived, e.g.muted, hasMenu = !invited,
                        onOpen = { nav.navigate(if (invited) Routes.groupInvite(e.g.id) else Routes.group(e.g.id)) },
                    ) { GroupChatRow(it, e.g, drafts[e.chat].takeIf { _ -> e.g.status == GroupStatus.JOINED }, isPinned) }
                }
            }
        }
        item { Spacer(Modifier.height(96.dp)) }
    }
}

/** What a long press on a chat offers: pin, archive, mute. [row] gets the modifier that takes the presses. */
@OptIn(ExperimentalFoundationApi::class) // combinedClickable, on older foundation versions
@Composable
private fun WithChatMenu(
    repo: MeshRepository,
    scope: CoroutineScope,
    chat: Long,
    pinned: Boolean,
    archived: Boolean,
    muted: Boolean,
    hasMenu: Boolean = true,
    onOpen: () -> Unit,
    row: @Composable (Modifier) -> Unit,
) {
    val context = LocalContext.current
    var menu by remember { mutableStateOf(false) }
    // The list's scope: the row itself goes away when its chat is archived.
    fun act(block: suspend () -> Unit) {
        menu = false
        scope.launch { attempt { block() }.onFailure { Toast.makeText(context, it.userMessage(), Toast.LENGTH_LONG).show() } }
    }
    Box {
        row(
            Modifier.fillMaxWidth().combinedClickable(
                onClick = onOpen,
                onLongClick = if (hasMenu) ({ menu = true }) else null,
                onLongClickLabel = if (hasMenu) "Chat options" else null,
            ),
        )
        DropdownMenu(expanded = menu, onDismissRequest = { menu = false }) {
            // Archiving unpins; an archived chat has no top to go to.
            if (!archived) DropdownMenuItem(text = { Text(if (pinned) "Unpin" else "Pin to the top") }, onClick = { act { repo.pinChat(chat, !pinned) } })
            DropdownMenuItem(text = { Text(if (archived) "Take out of the archive" else "Archive") }, onClick = { act { repo.archiveChat(chat, !archived) } })
            DropdownMenuItem(text = { Text(if (muted) "Unmute notifications" else "Mute notifications") }, onClick = {
                act {
                    if (chat < 0) {
                        repo.io { setGroupMuted(-chat, !muted) }
                        repo.refresh()
                    } else {
                        repo.muteContact(chat, !muted)
                    }
                }
            })
        }
    }
}

/** The way to the chats that were put away, with what is new in them. */
@Composable
private fun ArchivedRow(chats: List<ChatEntry>, onClick: () -> Unit) {
    Row(
        Modifier.fillMaxWidth().clickable(onClick = onClick).padding(horizontal = 20.dp, vertical = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(14.dp),
    ) {
        Box(Modifier.size(48.dp), contentAlignment = Alignment.Center) {
            Icon(Icons.Outlined.Archive, contentDescription = null, tint = Mesh.Muted, modifier = Modifier.size(22.dp))
        }
        Text("Archived", fontSize = 16.sp, fontWeight = FontWeight.Medium, color = Mesh.Muted, modifier = Modifier.weight(1f))
        ChatBadges(chats.count { it.unread > 0u }.toUInt(), muted = false, quiet = true)
    }
}

@Composable
fun ConnectionStrip(c: ConnectionInfo?, net: NetKind, onClick: () -> Unit) {
    val (text, good) = stripLine(c, net)
    val netLabel = when (net) {
        NetKind.WIFI -> "Wi-Fi"
        NetKind.MOBILE -> "Mobile data"
        NetKind.OTHER -> "Online"
        NetKind.NONE -> ""
    }
    Row(
        Modifier.padding(start = 16.dp, end = 16.dp, bottom = 12.dp).fillMaxWidth().clip(RoundedCornerShape(12.dp))
            .background(if (good) Mesh.TealTint else Mesh.AmberBg).clickable(onClick = onClick)
            .padding(horizontal = 14.dp, vertical = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        val fg = if (good) Mesh.TealDark else Mesh.AmberInk
        Box(Modifier.size(8.dp).background(if (good) Mesh.Teal else Mesh.AmberInk, CircleShape))
        Text(text, color = fg, fontSize = 13.sp, modifier = Modifier.weight(1f))
        if (netLabel.isNotEmpty()) Text(netLabel, color = fg, fontSize = 13.sp, fontWeight = FontWeight.SemiBold)
    }
}

@Composable
private fun ChatRow(modifier: Modifier, s: ChatSummary, draft: String?, muted: Boolean, typing: Boolean, pinned: Boolean) {
    Row(
        modifier.padding(horizontal = 20.dp, vertical = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(14.dp),
    ) {
        Avatar(s.contact.id, s.contact.displayName)
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(s.contact.displayName, fontWeight = FontWeight.SemiBold, fontSize = 16.sp, modifier = Modifier.weight(1f), maxLines = 1, overflow = TextOverflow.Ellipsis)
                s.last?.let { Text(timeLabel(it.sentAtMs.toLong()), fontSize = 12.sp, color = Mesh.Muted2) }
            }
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                val preview = s.last?.let { m ->
                    val body = messagePreview(m)
                    when {
                        !m.outgoing || m.isDeleted || m.isSystem -> body
                        m.unsent() == Unsent.FAILED -> "Not sent · $body"
                        m.status == org.mesh.ffi.MessageStatus.MAILBOX -> "You: waiting in their mailbox"
                        else -> "You: $body"
                    }
                } ?: if (s.contact.verified) "Verified · say hello" else "Say hello"
                if (typing) Text("typing…", fontSize = 14.sp, color = Mesh.TealDark, modifier = Modifier.weight(1f))
                else ChatPreview(draft, preview, s.last?.unsent(), Modifier.weight(1f))
                ChatBadges(s.unread, muted, pinned)
            }
        }
    }
}

/** Under a chat's name: the unsent draft, or else the last message, marked while it is still on this phone. */
@Composable
private fun ChatPreview(draft: String?, last: String, unsent: Unsent?, modifier: Modifier, waiting: String = "Waiting to send") {
    val mark = unsent.takeIf { draft == null }
    val color = when {
        draft != null -> Mesh.TealDark
        mark == Unsent.FAILED -> Mesh.Red
        else -> Mesh.Muted
    }
    Row(modifier, verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(5.dp)) {
        when (mark) {
            Unsent.WAITING -> Icon(Icons.Outlined.Schedule, contentDescription = waiting, tint = color, modifier = Modifier.size(14.dp))
            // The text says it.
            Unsent.FAILED -> Icon(Icons.Outlined.ErrorOutline, contentDescription = null, tint = color, modifier = Modifier.size(14.dp))
            null -> {}
        }
        Text(if (draft != null) "Draft: $draft" else last, fontSize = 14.sp, color = color, maxLines = 1, overflow = TextOverflow.Ellipsis)
    }
}

/** A muted chat still counts its unread messages, but quietly. */
@Composable
private fun ChatBadges(unread: UInt, muted: Boolean, pinned: Boolean = false, quiet: Boolean = muted) {
    if (pinned) Icon(Icons.Outlined.PushPin, contentDescription = "Pinned", tint = Mesh.Muted, modifier = Modifier.size(16.dp))
    if (muted) Icon(Icons.Outlined.NotificationsOff, contentDescription = "Muted", tint = Mesh.Muted, modifier = Modifier.size(16.dp))
    if (unread > 0u) {
        Box(
            Modifier.defaultMinSize(minWidth = 22.dp, minHeight = 22.dp).background(if (quiet) Mesh.Muted2 else Mesh.Teal, CircleShape).padding(horizontal = 6.dp),
            contentAlignment = Alignment.Center,
        ) { Text("$unread", color = if (quiet) Mesh.Surface else Color.White, fontSize = 12.sp, fontWeight = FontWeight.SemiBold) }
    }
}

/** One row of the chats list: a contact or a group. */
private sealed class ChatEntry {
    abstract val key: String
    /** The number the chat has for pins, drafts and the archive. */
    abstract val chat: Long
    abstract val sortKey: Long
    abstract val unread: UInt

    data class Direct(val s: ChatSummary) : ChatEntry() {
        override val key get() = "c${s.contact.id}"
        override val chat get() = s.contact.id
        override val unread get() = s.unread
        override val sortKey get() = s.last?.sentAtMs?.toLong() ?: (s.contact.addedAt.toLong() * 1000)
    }

    data class Group(val g: GroupItem) : ChatEntry() {
        override val key get() = "g${g.id}"
        override val chat get() = groupKey(g.id)
        override val unread get() = g.unread
        override val sortKey get() = g.last?.sentAtMs?.toLong() ?: Long.MAX_VALUE // new invites on top
    }
}

@Composable
private fun GroupChatRow(modifier: Modifier, g: GroupItem, draft: String?, pinned: Boolean) {
    Row(
        modifier.padding(horizontal = 20.dp, vertical = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(14.dp),
    ) {
        Avatar(-g.id, g.name)
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                Icon(Icons.Outlined.Group, contentDescription = "Group", tint = Mesh.Muted, modifier = Modifier.size(16.dp))
                Text(g.name, fontWeight = FontWeight.SemiBold, fontSize = 16.sp, modifier = Modifier.weight(1f), maxLines = 1, overflow = TextOverflow.Ellipsis)
                g.last?.let { Text(timeLabel(it.sentAtMs.toLong()), fontSize = 12.sp, color = Mesh.Muted2) }
            }
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                val preview = when (g.status) {
                    GroupStatus.INVITED -> "You're invited · tap to see who's in it"
                    GroupStatus.JOINING -> "Joining · waiting for an admin to add you"
                    GroupStatus.REMOVED -> "You were removed from this group"
                    GroupStatus.LEFT -> "You left this group"
                    else -> g.last?.let { m ->
                        val body = messagePreview(m)
                        when {
                            m.isSystem || (m.isDeleted && m.outgoing) -> body
                            m.unsent() == Unsent.FAILED -> "Not sent · $body"
                            m.outgoing -> "You: $body"
                            else -> "${m.senderName ?: "Someone"}: $body"
                        }
                    } ?: "${g.memberCount} members · say hello"
                }
                // Out of the group, or not in it yet, the line isn't about a message.
                ChatPreview(
                    draft, preview, g.last?.unsent().takeIf { g.status == GroupStatus.JOINED }, Modifier.weight(1f),
                    waiting = "Not sent to everyone yet",
                )
                ChatBadges(g.unread, g.muted, pinned)
            }
        }
    }
}

@Composable
private fun Empty(modifier: Modifier, onAdd: () -> Unit) {
    Column(
        modifier.fillMaxWidth().padding(32.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(10.dp, Alignment.CenterVertically),
    ) {
        Text("No chats yet", style = MaterialTheme.typography.titleLarge)
        Text(
            "Scan a friend's QR code, or swap codes in a message, to start chatting.",
            textAlign = TextAlign.Center, color = Mesh.Muted, style = MaterialTheme.typography.bodyMedium,
        )
        Text(
            "Add a contact", color = Mesh.TealDark, fontWeight = FontWeight.SemiBold,
            modifier = Modifier.clip(RoundedCornerShape(8.dp)).clickable(onClick = onAdd).padding(12.dp),
        )
    }
}
