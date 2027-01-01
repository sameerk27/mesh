package org.mesh.android.ui.screens

import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.KeyboardArrowRight
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.outlined.Info
import androidx.compose.material.icons.outlined.VerifiedUser
import androidx.compose.material.icons.outlined.WarningAmber
import androidx.compose.material3.FloatingActionButton
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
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
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Dialog
import androidx.navigation.NavHostController
import kotlinx.coroutines.launch
import org.mesh.android.core.MeshRepository
import org.mesh.android.core.messagePreview
import org.mesh.android.core.userMessage
import org.mesh.android.ui.Routes
import org.mesh.android.ui.components.Avatar
import org.mesh.android.ui.components.BackButton
import org.mesh.android.ui.components.Notice
import org.mesh.android.ui.components.PrimaryButton
import org.mesh.android.ui.components.SecondaryButton
import org.mesh.android.ui.components.rememberPhoto
import org.mesh.android.ui.rememberLoad
import org.mesh.android.ui.theme.Mesh
import org.mesh.ffi.ContactItem
import org.mesh.ffi.ContactStatus

/** Screen 9: contacts, with pending requests on top. */
@Composable
fun ContactsScreen(repo: MeshRepository, nav: NavHostController) {
    val contacts by rememberLoad(repo) { contacts() }
    val all = contacts?.getOrNull().orEmpty()
    val requests = all.filter { it.status == ContactStatus.REQUEST }
    val people = all.filter { it.status != ContactStatus.REQUEST }.sortedBy { it.displayName.lowercase() }

    Box(Modifier.fillMaxSize()) {
        LazyColumn(Modifier.fillMaxSize().statusBarsPadding()) {
            item {
                Text(
                    "Contacts", style = MaterialTheme.typography.headlineMedium,
                    modifier = Modifier.padding(start = 20.dp, end = 16.dp, top = 20.dp, bottom = 12.dp),
                )
            }
            items(requests, key = { "r${it.id}" }) { r ->
                Row(
                    Modifier.padding(horizontal = 16.dp, vertical = 4.dp).fillMaxWidth().clip(RoundedCornerShape(14.dp))
                        .background(Mesh.AmberBg).clickable { nav.navigate(Routes.request(r.id)) }.padding(horizontal = 14.dp, vertical = 12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    Box(Modifier.size(36.dp).background(Mesh.AmberBadge, CircleShape), contentAlignment = Alignment.Center) {
                        Text(r.displayName.take(1).uppercase(), color = Mesh.AmberInk, fontWeight = FontWeight.Bold)
                    }
                    Column(Modifier.weight(1f)) {
                        Text("Contact request", color = Mesh.AmberInk, fontWeight = FontWeight.SemiBold, fontSize = 15.sp)
                        Text("${r.displayName} · added you", color = Mesh.AmberInk, fontSize = 13.sp)
                    }
                    Icon(Icons.AutoMirrored.Filled.KeyboardArrowRight, contentDescription = null, tint = Mesh.AmberInk)
                }
            }
            if (contacts != null && all.isEmpty()) item {
                Column(
                    Modifier.fillParentMaxHeight(0.75f).fillMaxWidth().padding(32.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(10.dp, Alignment.CenterVertically),
                ) {
                    Text("No contacts yet", style = MaterialTheme.typography.titleLarge)
                    Text(
                        "Scan a friend's QR code, or swap codes in a message. They'll show up here.",
                        textAlign = TextAlign.Center, color = Mesh.Muted, style = MaterialTheme.typography.bodyMedium,
                    )
                    Text(
                        "Add a contact", color = Mesh.TealDark, fontWeight = FontWeight.SemiBold,
                        modifier = Modifier.clip(RoundedCornerShape(8.dp)).clickable { nav.navigate(Routes.ADD) }.padding(12.dp),
                    )
                }
            } else item {
                Text(
                    "${people.size} contact${if (people.size == 1) "" else "s"}".uppercase(),
                    fontSize = 13.sp, fontWeight = FontWeight.SemiBold, color = Mesh.Muted, letterSpacing = 0.6.sp,
                    modifier = Modifier.padding(start = 20.dp, top = 12.dp, bottom = 4.dp),
                )
            }
            items(people, key = { it.id }) { p ->
                Row(
                    Modifier.fillMaxWidth().heightIn(min = 44.dp).clickable { nav.navigate(Routes.contact(p.id)) }
                        .padding(horizontal = 20.dp, vertical = 10.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(14.dp),
                ) {
                    Avatar(p.id, p.displayName, 44.dp)
                    Text(p.displayName, fontWeight = FontWeight.Medium, fontSize = 16.sp, modifier = Modifier.weight(1f))
                    VerifiedLabel(p)
                }
            }
            item { Spacer(Modifier.height(96.dp)) }
        }
        FloatingActionButton(
            onClick = { nav.navigate(Routes.ADD) },
            containerColor = Mesh.Teal, contentColor = Color.White, shape = RoundedCornerShape(18.dp),
            modifier = Modifier.align(Alignment.BottomEnd).padding(20.dp).size(60.dp),
        ) { Icon(Icons.Filled.Add, contentDescription = "Add contact", modifier = Modifier.size(26.dp)) }
    }
}

@Composable
private fun VerifiedLabel(p: ContactItem) {
    when {
        p.status == ContactStatus.BLOCKED -> Text("Blocked", fontSize = 12.sp, fontWeight = FontWeight.SemiBold, color = Mesh.Red)
        p.verified -> Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(4.dp)) {
            Icon(Icons.Outlined.VerifiedUser, contentDescription = null, tint = Mesh.TealDark, modifier = Modifier.size(14.dp))
            Text("Verified", fontSize = 12.sp, fontWeight = FontWeight.SemiBold, color = Mesh.TealDark)
        }
        else -> Text("Not verified", fontSize = 12.sp, fontWeight = FontWeight.SemiBold, color = Mesh.AmberInk)
    }
}

/** Screen 8: someone added us; nothing of theirs shows until we accept. */
@Composable
fun RequestScreen(repo: MeshRepository, nav: NavHostController, id: Long) {
    val scope = rememberCoroutineScope()
    val contact by rememberLoad(repo, id) { contact(id) }
    val firstIncoming by rememberLoad(repo, id) { firstIncoming(id) }
    var reveal by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<String?>(null) }
    var busy by remember { mutableStateOf(false) }
    var confirmBlock by remember { mutableStateOf(false) }
    var confirmDelete by remember { mutableStateOf(false) }
    val c = contact?.getOrNull() ?: return

    // One action at a time: a double tap must not accept twice or pop the back stack twice.
    fun act(block: suspend () -> Unit) {
        if (busy) return
        busy = true
        error = null
        scope.launch {
            runCatching { block() }.onFailure { error = it.userMessage() }
            busy = false
        }
    }

    Column(Modifier.fillMaxSize().statusBarsPadding().navigationBarsPadding()) {
        Row(Modifier.padding(start = 4.dp, top = 8.dp), verticalAlignment = Alignment.CenterVertically) {
            BackButton("Back") { nav.popBackStack() }
            Text("Contact request", style = MaterialTheme.typography.headlineSmall)
        }
        Column(
            Modifier.weight(1f).verticalScroll(rememberScrollState()).padding(horizontal = 20.dp, vertical = 16.dp),
            verticalArrangement = Arrangement.spacedBy(20.dp),
        ) {
            Column(Modifier.fillMaxWidth(), horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(10.dp)) {
                Avatar(c.id, c.displayName, 80.dp)
                Text(c.displayName, fontFamily = Mesh.Display, fontWeight = FontWeight.SemiBold, fontSize = 22.sp)
                Text("ID ${c.shortId}", fontFamily = Mesh.Mono, fontSize = 12.sp, color = Mesh.Muted)
                Row(
                    Modifier.clip(RoundedCornerShape(10.dp)).background(Mesh.AmberBg).padding(horizontal = 10.dp, vertical = 6.dp),
                    verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    Icon(Icons.Outlined.WarningAmber, contentDescription = null, tint = Mesh.AmberInk, modifier = Modifier.size(14.dp))
                    Text("Not verified · added you with your code", color = Mesh.AmberInk, fontSize = 13.sp, fontWeight = FontWeight.SemiBold)
                }
            }
            val first = firstIncoming?.getOrNull()
            Column(
                Modifier.fillMaxWidth().clip(RoundedCornerShape(18.dp)).background(Mesh.Surface).border(1.dp, Mesh.Line, RoundedCornerShape(18.dp)).padding(16.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Text("THEIR FIRST MESSAGE", fontSize = 12.sp, fontWeight = FontWeight.SemiBold, color = Mesh.Muted, letterSpacing = 0.6.sp)
                when {
                    first == null -> Text("No message yet.", fontSize = 15.sp, color = Mesh.Muted)
                    reveal -> Text(messagePreview(first), fontSize = 15.sp, color = Mesh.Ink)
                    else -> {
                        Text("Hidden until you accept. Opening it won't tell ${c.displayName} you've seen it.", fontSize = 15.sp, color = Mesh.Muted, lineHeight = 22.sp)
                        TextButton(onClick = { reveal = true }) { Text("Show message", color = Mesh.TealDark, fontWeight = FontWeight.SemiBold) }
                    }
                }
            }
            Notice(Mesh.LineSoft, Mesh.Ink2) {
                Icon(Icons.Outlined.Info, contentDescription = null, modifier = Modifier.size(18.dp))
                Text("If you don't know ${c.displayName}, block them. They aren't told.", fontSize = 13.sp, lineHeight = 19.sp)
            }
            error?.let { Text(it, color = Mesh.Red, fontSize = 13.sp) }
        }
        Column(Modifier.padding(horizontal = 20.dp, vertical = 16.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
            PrimaryButton("Accept", {
                act {
                    repo.io { acceptContact(id) }
                    repo.contactAccepted()
                    repo.refresh()
                    nav.navigate(Routes.chat(id)) { popUpTo(Routes.CHATS) }
                }
            }, enabled = !busy)
            Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                SecondaryButton("Verify first", { nav.navigate(Routes.safety(id)) }, Modifier.weight(1f))
                SecondaryButton("Block", { confirmBlock = true }, Modifier.weight(1f), danger = true, enabled = !busy)
            }
            SecondaryButton("Delete request", { confirmDelete = true }, danger = true, enabled = !busy)
        }
    }
    if (confirmDelete) {
        androidx.compose.material3.AlertDialog(
            onDismissRequest = { confirmDelete = false },
            title = { Text("Delete this request?") },
            text = {
                Text("The request and what ${c.displayName} wrote are deleted from this phone. They aren't told, and can ask again. To stop that, block them instead.")
            },
            confirmButton = {
                TextButton(onClick = {
                    confirmDelete = false
                    act {
                        repo.io { removeContact(id) }
                        repo.contactRemoved(id)
                        repo.refresh()
                        nav.popBackStack()
                    }
                }) { Text("Delete", color = Mesh.Red) }
            },
            dismissButton = { TextButton(onClick = { confirmDelete = false }) { Text("Cancel") } },
        )
    }
    // As on Contact info: blocking drops their messages from now on, so ask first.
    if (confirmBlock) {
        androidx.compose.material3.AlertDialog(
            onDismissRequest = { confirmBlock = false },
            title = { Text("Block ${c.displayName}?") },
            text = { Text("You won't get their messages any more, and they aren't told. You can unblock them later from their contact info.") },
            confirmButton = {
                TextButton(onClick = {
                    confirmBlock = false
                    act { repo.io { blockContact(id) }; repo.notifier.clear(id); repo.refresh(); nav.popBackStack() }
                }) { Text("Block", color = Mesh.Red) }
            },
            dismissButton = { TextButton(onClick = { confirmBlock = false }) { Text("Cancel") } },
        )
    }
}

/** Screen 12: contact info and block. */
@Composable
fun ContactInfoScreen(repo: MeshRepository, nav: NavHostController, id: Long) {
    val scope = rememberCoroutineScope()
    val contact by rememberLoad(repo, id) { contact(id) }
    var confirm by remember { mutableStateOf(false) }
    var blocking by remember { mutableStateOf(false) }
    var blockError by remember { mutableStateOf<String?>(null) }
    var confirmDelete by remember { mutableStateOf(false) }
    var confirmRemove by remember { mutableStateOf(false) }
    var confirmUnblock by remember { mutableStateOf(false) }
    var renaming by rememberSaveable { mutableStateOf(false) }
    var working by remember { mutableStateOf(false) }
    var actionError by remember { mutableStateOf<String?>(null) }
    // Nodes this contact offers (P12-c), and which we use.
    val offered by rememberLoad(repo, id) { offeredNodes(id) }
    val connection by repo.connection.collectAsState()
    val c = contact?.getOrNull() ?: return

    /** One call at a time; a failure stays on screen (P11-d). */
    fun act(block: suspend () -> Unit) {
        if (working) return
        working = true
        actionError = null
        scope.launch {
            runCatching { block() }.onFailure { actionError = it.userMessage() }
            working = false
        }
    }

    Column(Modifier.fillMaxSize().statusBarsPadding().navigationBarsPadding().verticalScroll(rememberScrollState())) {
        Row(Modifier.padding(start = 4.dp, top = 8.dp)) { BackButton("Back") { nav.popBackStack() } }
        Column(Modifier.fillMaxWidth().padding(bottom = 16.dp), horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(6.dp)) {
            val photo = rememberPhoto(id)
            var large by remember { mutableStateOf(false) }
            Box(if (photo != null) Modifier.clip(CircleShape).clickable(onClickLabel = "See the photo") { large = true } else Modifier) {
                Avatar(c.id, c.displayName, 84.dp)
            }
            if (large && photo != null) Dialog(onDismissRequest = { large = false }) {
                Image(
                    photo, contentDescription = "Photo of ${c.displayName}", contentScale = ContentScale.Fit,
                    modifier = Modifier.fillMaxWidth().aspectRatio(1f).clip(RoundedCornerShape(20.dp)).clickable { large = false },
                )
            }
            Text(c.displayName, fontFamily = Mesh.Display, fontWeight = FontWeight.SemiBold, fontSize = 24.sp, modifier = Modifier.padding(top = 4.dp))
            c.ownName?.let { Text("Calls themselves $it", fontSize = 13.sp, color = Mesh.Muted, textAlign = TextAlign.Center, modifier = Modifier.padding(horizontal = 16.dp)) }
            Text("ID ${c.shortId}", fontFamily = Mesh.Mono, fontSize = 12.sp, color = Mesh.Muted)
            VerifiedLabel(c)
            TextButton(onClick = { renaming = true }) { Text("Change name", color = Mesh.TealDark) }
        }
        Column(Modifier.padding(horizontal = 16.dp), verticalArrangement = Arrangement.spacedBy(18.dp)) {
            if (c.status == ContactStatus.ACCEPTED) {
                PrimaryButton("Message", { nav.navigate(Routes.chat(id)) { popUpTo(Routes.CHATS) } })
            }
            Column(Modifier.fillMaxWidth().clip(RoundedCornerShape(16.dp)).background(Mesh.Surface).border(1.dp, Mesh.Line, RoundedCornerShape(16.dp))) {
                Row(
                    Modifier.fillMaxWidth().clickable { nav.navigate(Routes.safety(id)) }.padding(horizontal = 16.dp, vertical = 14.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    Icon(Icons.Outlined.VerifiedUser, contentDescription = null, tint = Mesh.Ink2, modifier = Modifier.size(20.dp))
                    Text("Safety number", fontSize = 15.sp, fontWeight = FontWeight.Medium, modifier = Modifier.weight(1f))
                    Icon(Icons.AutoMirrored.Filled.KeyboardArrowRight, contentDescription = null, tint = Mesh.Muted)
                }
                HorizontalDivider(color = Mesh.LineSoft)
                if (c.status == ContactStatus.ACCEPTED) {
                    val muted = id in repo.mutedContacts.collectAsState().value
                    Row(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 6.dp), verticalAlignment = Alignment.CenterVertically) {
                        Text("Mute notifications", fontSize = 15.sp, fontWeight = FontWeight.Medium, modifier = Modifier.weight(1f))
                        Switch(checked = muted, enabled = !working, onCheckedChange = { on -> act { repo.muteContact(id, on) } })
                    }
                    HorizontalDivider(color = Mesh.LineSoft)
                    TimerSetting(
                        repo, id, note = if (c.supportsChanges) null else "${c.displayName} needs a newer Mesh for this.",
                        modifier = Modifier.padding(horizontal = 16.dp, vertical = 14.dp),
                    )
                    HorizontalDivider(color = Mesh.LineSoft)
                }
                Row(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 14.dp)) {
                    Text(
                        "Messages with ${c.displayName} are end-to-end encrypted. Community nodes only ever hold scrambled envelopes.",
                        fontSize = 13.sp, color = Mesh.Muted, lineHeight = 19.sp,
                    )
                }
            }
            offered?.getOrNull()?.takeIf { it.isNotEmpty() }?.let { nodes ->
                OfferedNodes(c.displayName, nodes, enabled = !working && c.status == ContactStatus.ACCEPTED,
                    onUse = { addr -> act { repo.io { useOfferedNode(id, addr) }; repo.refresh() } },
                    onStop = { nodeId ->
                        act {
                            repo.io { removeNode(nodeId) }
                            repo.settings.setHoldOfferAnswered(id) // or the chat would offer it right back
                            repo.refresh()
                        }
                    },
                )
            }
            if (c.status != ContactStatus.BLOCKED) {
                SecondaryButton("Block ${c.displayName}", { confirm = true }, danger = true)
                Text(
                    "Blocking drops their inboxes on your mailbox nodes, so their messages are refused. They aren't told.",
                    fontSize = 12.sp, color = Mesh.Muted, textAlign = TextAlign.Center, lineHeight = 17.sp, modifier = Modifier.fillMaxWidth(),
                )
            } else {
                Text("You blocked ${c.displayName}.", color = Mesh.Red, fontSize = 14.sp, textAlign = TextAlign.Center, modifier = Modifier.fillMaxWidth())
                // P11-d, D19: they get your current card again, so they can reach you.
                SecondaryButton("Unblock ${c.displayName}", { confirmUnblock = true }, enabled = !working)
                Text(
                    "To delete this contact, unblock them first: deleting would also forget the block.",
                    fontSize = 12.sp, color = Mesh.Muted, textAlign = TextAlign.Center, lineHeight = 17.sp, modifier = Modifier.fillMaxWidth(),
                )
            }
            SecondaryButton("Delete chat", { confirmDelete = true }, danger = true, enabled = !working)
            // Not while blocked: removing them would forget the block.
            if (c.status != ContactStatus.BLOCKED) {
                SecondaryButton("Delete contact", { confirmRemove = true }, danger = true, enabled = !working)
            }
            actionError?.let { Text(it, color = Mesh.Red, fontSize = 13.sp, textAlign = TextAlign.Center, modifier = Modifier.fillMaxWidth()) }
        }
    }
    if (renaming) NicknameDialog(repo, c) { renaming = false }
    // Unblocking makes them a contact and sends them our card (D19), even
    // someone who was only a request when blocked: say so first.
    if (confirmUnblock) {
        androidx.compose.material3.AlertDialog(
            onDismissRequest = { confirmUnblock = false },
            title = { Text("Unblock ${c.displayName}?") },
            text = { Text("${c.displayName} becomes a contact again and gets your contact card, so they can find you and message you.") },
            confirmButton = {
                TextButton(onClick = {
                    confirmUnblock = false
                    act { repo.io { unblockContact(id) }; repo.contactAccepted(); repo.refresh() }
                }) { Text("Unblock") }
            },
            dismissButton = { TextButton(onClick = { confirmUnblock = false }) { Text("Cancel") } },
        )
    }
    // Deleting or blocking them ends that (another contact may offer the same node).
    val nodeGoes = when {
        offered?.getOrNull().orEmpty().none { it.nodeId != null } -> ""
        connection?.nodes == 1u ->
            "If your node is theirs, Mesh stops using it, and messages can't wait for you while this phone is off until you add another. "
        else -> "If one of your nodes is theirs, Mesh stops using it. "
    }
    if (confirmRemove) {
        androidx.compose.material3.AlertDialog(
            onDismissRequest = { confirmRemove = false },
            title = { Text("Delete ${c.displayName}?") },
            text = {
                Text(
                    "They leave your contacts, and your chat is deleted from this phone. They can no longer reach you, and aren't told. " +
                        "Groups you share stay. " + nodeGoes +
                        "To talk again, scan their code. They could still scan yours and send you a request; to stop that, block them instead.",
                )
            },
            confirmButton = {
                TextButton(onClick = {
                    confirmRemove = false
                    act {
                        repo.io { removeContact(id) }
                        repo.contactRemoved(id)
                        repo.refresh()
                        // Back to the list they were opened from.
                        if (!nav.popBackStack(Routes.CONTACTS, false)) nav.popBackStack(Routes.CHATS, false)
                    }
                }) { Text("Delete", color = Mesh.Red) }
            },
            dismissButton = { TextButton(onClick = { confirmRemove = false }) { Text("Cancel") } },
        )
    }
    if (confirmDelete) {
        androidx.compose.material3.AlertDialog(
            onDismissRequest = { confirmDelete = false },
            title = { Text("Delete your chat with ${c.displayName}?") },
            text = { Text("The messages are deleted from this phone only. ${c.displayName} keeps theirs, and isn't told.") },
            confirmButton = {
                TextButton(onClick = {
                    confirmDelete = false
                    act {
                        repo.io { deleteChat(id) }
                        repo.chatDeleted(id)
                        repo.refresh()
                        nav.popBackStack(Routes.CHATS, false)
                    }
                }) { Text("Delete", color = Mesh.Red) }
            },
            dismissButton = { TextButton(onClick = { confirmDelete = false }) { Text("Cancel") } },
        )
    }
    if (confirm) {
        androidx.compose.material3.AlertDialog(
            onDismissRequest = { if (!blocking) { confirm = false; blockError = null } },
            title = { Text("Block ${c.displayName}?") },
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text("You won't get their messages any more. ${nodeGoes}You can unblock them later here.")
                    // Stay here on failure: leaving would look as if they were blocked.
                    blockError?.let { Text("Not blocked: $it", color = Mesh.Red, fontSize = 14.sp) }
                }
            },
            confirmButton = {
                TextButton(enabled = !blocking, onClick = {
                    blocking = true
                    blockError = null
                    scope.launch {
                        runCatching { repo.io { blockContact(id) } }
                            .onSuccess {
                                confirm = false
                                repo.notifier.clear(id)
                                repo.refresh()
                                nav.popBackStack(Routes.CHATS, false)
                            }
                            .onFailure { blockError = it.userMessage() }
                        blocking = false
                    }
                }) { Text(if (blockError == null) "Block" else "Try again", color = Mesh.Red) }
            },
            dismissButton = { TextButton(enabled = !blocking, onClick = { confirm = false; blockError = null }) { Text("Cancel") } },
        )
    }
}

/** What the user calls [c]. Nobody else gets to know it. */
@Composable
private fun NicknameDialog(repo: MeshRepository, c: ContactItem, onDone: () -> Unit) {
    val own = c.ownName ?: c.displayName
    var name by rememberSaveable { mutableStateOf(c.displayName) }
    var error by remember { mutableStateOf<String?>(null) }
    var saving by remember { mutableStateOf(false) }
    val scope = rememberCoroutineScope()
    androidx.compose.material3.AlertDialog(
        onDismissRequest = onDone,
        title = { Text("Name for this contact") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                // The core takes 64 bytes, as for every name.
                OutlinedTextField(name, { if (it.toByteArray().size <= 64) name = it }, singleLine = true, placeholder = { Text(own) })
                Text("Only you see it. Leave it empty to use the name they chose: $own.", fontSize = 13.sp, color = Mesh.Ink2)
                error?.let { Text(it, fontSize = 13.sp, color = Mesh.Red) }
            }
        },
        confirmButton = {
            TextButton(
                enabled = !saving && name.trim() != c.displayName,
                onClick = {
                    saving = true
                    scope.launch {
                        runCatching { repo.io { setNickname(c.id, name) } }
                            .onSuccess {
                                repo.refresh()
                                onDone()
                            }
                            .onFailure {
                                error = it.userMessage()
                                saving = false
                            }
                    }
                },
            ) { Text("Save") }
        },
        dismissButton = { TextButton(onClick = onDone) { Text("Cancel") } },
    )
}

/**
 * The nodes a contact offers in their card (P12-c): use one to keep a
 * mailbox there, or stop. Their node only lets in people they accepted.
 */
@Composable
private fun OfferedNodes(
    name: String,
    nodes: List<org.mesh.ffi.OfferedNodeItem>,
    enabled: Boolean,
    onUse: (String) -> Unit,
    onStop: (Long) -> Unit,
) {
    Column(
        Modifier.fillMaxWidth().clip(RoundedCornerShape(16.dp)).background(Mesh.Surface).border(1.dp, Mesh.Line, RoundedCornerShape(16.dp)),
    ) {
        Column(Modifier.padding(start = 16.dp, end = 16.dp, top = 14.dp, bottom = 6.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Text(
                "$name can hold messages for you",
                fontSize = 15.sp, fontWeight = FontWeight.SemiBold,
            )
            Text(
                "Messages wait there while your phone is off. " +
                    "$name's device may see your internet address, never what you send.",
                fontSize = 13.sp, color = Mesh.Muted, lineHeight = 18.sp,
            )
        }
        nodes.forEach { n ->
            HorizontalDivider(color = Mesh.LineSoft)
            Row(
                Modifier.fillMaxWidth().padding(start = 16.dp, end = 8.dp, top = 6.dp, bottom = 6.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                    Text(nodeHost(n.addr), fontSize = 15.sp, fontWeight = FontWeight.Medium)
                    Text(
                        (if (n.alwaysOn) "Always on" else "A phone: only while it charges on Wi-Fi") +
                            (if (n.nodeId != null) " · in use" else ""),
                        fontSize = 12.sp, color = if (n.nodeId != null) Mesh.TealDark else Mesh.Muted,
                    )
                }
                val id = n.nodeId
                if (id == null) {
                    TextButton(onClick = { onUse(n.addr) }, enabled = enabled) { Text("Use", color = Mesh.TealDark, fontWeight = FontWeight.SemiBold) }
                } else {
                    TextButton(onClick = { onStop(id) }, enabled = enabled) { Text("Stop using", color = Mesh.Muted) }
                }
            }
        }
    }
}
