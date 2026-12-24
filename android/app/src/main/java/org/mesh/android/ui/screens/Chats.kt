package org.mesh.android.ui.screens

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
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
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.outlined.Group
import androidx.compose.material.icons.outlined.GroupAdd
import androidx.compose.material.icons.outlined.NotificationsOff
import androidx.compose.material.icons.outlined.QrCode2
import androidx.compose.material3.FloatingActionButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.navigation.NavHostController
import org.mesh.android.core.MeshRepository
import org.mesh.android.core.NetKind
import org.mesh.android.core.groupKey
import org.mesh.android.ui.Routes
import org.mesh.android.ui.go
import org.mesh.android.ui.components.Avatar
import org.mesh.android.ui.components.timeLabel
import org.mesh.android.ui.rememberLoad
import org.mesh.android.ui.theme.Mesh
import org.mesh.ffi.ChatSummary
import org.mesh.ffi.ConnectionInfo
import org.mesh.ffi.GroupItem
import org.mesh.ffi.GroupStatus
import org.mesh.ffi.HelperState
import org.mesh.ffi.TorState

/** Screen 2: chats list with the connection strip. */
@Composable
fun ChatsScreen(repo: MeshRepository, nav: NavHostController) {
    val chats by rememberLoad(repo) { chats() }
    val groups by rememberLoad(repo) { groups() }
    val requests by rememberLoad(repo) { contacts().count { it.status == org.mesh.ffi.ContactStatus.REQUEST } }
    val connection by repo.connection.collectAsState()
    val net by repo.net.collectAsState()
    val drafts by repo.drafts.collectAsState()
    val muted by repo.mutedContacts.collectAsState()

    Box(Modifier.fillMaxSize()) {
        Column(Modifier.fillMaxSize().statusBarsPadding()) {
            Row(
                Modifier.fillMaxWidth().padding(start = 20.dp, end = 16.dp, top = 20.dp, bottom = 12.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text("Chats", style = MaterialTheme.typography.headlineMedium, modifier = Modifier.weight(1f))
                IconButton(onClick = { nav.navigate(Routes.NEW_GROUP) }) {
                    Icon(Icons.Outlined.GroupAdd, contentDescription = "New group", tint = Mesh.Ink)
                }
                IconButton(onClick = { nav.navigate(Routes.ADD) }) {
                    Icon(Icons.Outlined.QrCode2, contentDescription = "My QR code", tint = Mesh.Ink)
                }
            }
            ConnectionStrip(connection, net) { go(nav, Routes.NETWORK) }
            val pending = requests?.getOrNull() ?: 0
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
            // 1:1 chats and groups in one list, newest activity first. Groups we
            // left or declined drop out; a left group's history stays reachable
            // only while it still has messages.
            val list: List<ChatEntry> = buildList {
                chats?.getOrNull().orEmpty().forEach { add(ChatEntry.Direct(it)) }
                groups?.getOrNull().orEmpty()
                    .filter { it.status != GroupStatus.DECLINED && (it.status != GroupStatus.LEFT || it.last != null) }
                    .forEach { add(ChatEntry.Group(it)) }
            }.sortedByDescending { it.sortKey }
            if (chats != null && list.isEmpty()) {
                Empty(Modifier.weight(1f)) { nav.navigate(Routes.ADD) }
            } else {
                LazyColumn(Modifier.weight(1f)) {
                    items(list, key = { it.key }) { e ->
                        when (e) {
                            is ChatEntry.Direct -> ChatRow(e.s, drafts[e.s.contact.id], e.s.contact.id in muted) { nav.navigate(Routes.chat(e.s.contact.id)) }
                            is ChatEntry.Group -> GroupChatRow(e.g, drafts[groupKey(e.g.id)].takeIf { _ -> e.g.status == GroupStatus.JOINED }) {
                                nav.navigate(if (e.g.status == GroupStatus.INVITED) Routes.groupInvite(e.g.id) else Routes.group(e.g.id))
                            }
                        }
                    }
                    item { Spacer(Modifier.height(96.dp)) }
                }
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
 * Whether this phone is connected to anything beyond its own Wi-Fi: a node
 * elsewhere, a relay, or contacts themselves. Our own helper runs on this very
 * phone, so it counts only if contacts can get to it from other networks, and
 * not while Tor still starts: what we send waits for that.
 */
internal val ConnectionInfo.connected: Boolean
    get() = online && (
        nodesConnected > 0u || relays > 0u || direct || tor == TorState.REACHABLE ||
            (helper == HelperState.REACHABLE && tor != TorState.STARTING)
        )

/** The connection strip's text, and whether it is good news. */
internal fun stripLine(c: ConnectionInfo?, net: NetKind): Pair<String, Boolean> =
    when {
        c == null -> "Starting…" to false
        net == NetKind.NONE -> "No internet connection" to false
        !c.online -> "Offline" to false
        c.connected -> {
            val parts = buildList {
                if (c.direct) add("direct")
                if (c.relays > 0u) add("${c.relays} relay${if (c.relays == 1u) "" else "s"}")
                if (c.tor == TorState.REACHABLE) add("through Tor")
                if (isEmpty()) add(if (c.nodesConnected > 0u) "via mailbox" else "through this phone's helper")
            }
            "Connected · ${parts.joinToString(" + ")}" to true
        }
        c.nodes > 0u -> "Connecting to ${if (c.nodes == 1u) "your node" else "${c.nodes} nodes"}…" to false
        c.tor == TorState.STARTING -> "Connecting to Tor…" to false
        c.tor == null && c.helper == HelperState.OFF -> "This phone's helper is off · tap for details" to false
        c.tor != null || c.helper != null ->
            (if (net == NetKind.WIFI) "Same Wi-Fi only · tap for details" else "Not connected · tap for details") to false
        else -> "Contacts can't reach you yet · tap for details" to false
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
private fun ChatRow(s: ChatSummary, draft: String?, muted: Boolean, onClick: () -> Unit) {
    Row(
        Modifier.fillMaxWidth().clickable(onClick = onClick).padding(horizontal = 20.dp, vertical = 12.dp),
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
                    val body = m.text ?: m.media?.mime.let { mime ->
                        when {
                            mime == null -> "Media"
                            mime.startsWith("image/") -> "Photo"
                            mime.startsWith("video/") -> "Video"
                            else -> "File"
                        }
                    }
                    when {
                        !m.outgoing -> body
                        m.status == org.mesh.ffi.MessageStatus.MAILBOX -> "You: waiting in their mailbox"
                        else -> "You: $body"
                    }
                } ?: if (s.contact.verified) "Verified · say hello" else "Say hello"
                ChatPreview(draft, preview, Modifier.weight(1f))
                ChatBadges(s.unread, muted)
            }
        }
    }
}

/** Under a chat's name: the unsent draft, or else the last message. */
@Composable
private fun ChatPreview(draft: String?, last: String, modifier: Modifier) {
    Text(
        if (draft != null) "Draft: $draft" else last, fontSize = 14.sp, color = if (draft != null) Mesh.TealDark else Mesh.Muted,
        maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = modifier,
    )
}

/** A muted chat still counts its unread messages, but quietly. */
@Composable
private fun ChatBadges(unread: UInt, muted: Boolean) {
    if (muted) Icon(Icons.Outlined.NotificationsOff, contentDescription = "Muted", tint = Mesh.Muted, modifier = Modifier.size(16.dp))
    if (unread > 0u) {
        Box(
            Modifier.defaultMinSize(minWidth = 22.dp, minHeight = 22.dp).background(if (muted) Mesh.Muted2 else Mesh.Teal, CircleShape).padding(horizontal = 6.dp),
            contentAlignment = Alignment.Center,
        ) { Text("$unread", color = Color.White, fontSize = 12.sp, fontWeight = FontWeight.SemiBold) }
    }
}

/** One row of the chats list: a contact or a group. */
private sealed class ChatEntry {
    abstract val key: String
    abstract val sortKey: Long

    data class Direct(val s: ChatSummary) : ChatEntry() {
        override val key get() = "c${s.contact.id}"
        override val sortKey get() = s.last?.sentAtMs?.toLong() ?: (s.contact.addedAt.toLong() * 1000)
    }

    data class Group(val g: GroupItem) : ChatEntry() {
        override val key get() = "g${g.id}"
        override val sortKey get() = g.last?.sentAtMs?.toLong() ?: Long.MAX_VALUE // new invites on top
    }
}

@Composable
private fun GroupChatRow(g: GroupItem, draft: String?, onClick: () -> Unit) {
    Row(
        Modifier.fillMaxWidth().clickable(onClick = onClick).padding(horizontal = 20.dp, vertical = 12.dp),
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
                        val body = m.text ?: m.media?.mime.let { mime ->
                            when {
                                mime == null -> "Media"
                                mime.startsWith("image/") -> "Photo"
                                mime.startsWith("video/") -> "Video"
                                else -> "File"
                            }
                        }
                        when {
                            m.isSystem -> body
                            m.outgoing -> "You: $body"
                            else -> "${m.senderName ?: "Someone"}: $body"
                        }
                    } ?: "${g.memberCount} members · say hello"
                }
                ChatPreview(draft, preview, Modifier.weight(1f))
                ChatBadges(g.unread, g.muted)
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
            "Meet a friend and scan each other's QR code to start chatting.",
            textAlign = TextAlign.Center, color = Mesh.Muted, style = MaterialTheme.typography.bodyMedium,
        )
        Text(
            "Add a contact", color = Mesh.Teal, fontWeight = FontWeight.SemiBold,
            modifier = Modifier.clip(RoundedCornerShape(8.dp)).clickable(onClick = onAdd).padding(12.dp),
        )
    }
}
