package org.mesh.android.ui.screens

import org.mesh.android.ui.attempt
import org.mesh.android.ui.PollWhileVisible
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import org.mesh.android.core.AutoDownload
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.Delete
import androidx.compose.material.icons.outlined.Settings
import androidx.compose.material.icons.outlined.VerifiedUser
import androidx.compose.material.icons.outlined.WarningAmber
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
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
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.navigation.NavHostController
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import org.mesh.android.core.MeshRepository
import org.mesh.android.core.NodeRole
import org.mesh.android.core.NetKind
import org.mesh.android.core.canHoldMail
import org.mesh.android.core.connected
import org.mesh.android.core.letsIn
import org.mesh.android.core.userMessage
import org.mesh.android.ui.Routes
import org.mesh.android.ui.components.BackButton
import org.mesh.android.ui.components.Notice
import org.mesh.android.ui.components.PrimaryButton
import org.mesh.android.ui.components.SecondaryButton
import org.mesh.android.ui.rememberLoad
import org.mesh.android.ui.theme.Mesh
import org.mesh.ffi.ContactStatus
import org.mesh.ffi.HelperState
import org.mesh.ffi.DeliveryPath
import org.mesh.ffi.NodeKind
import org.mesh.ffi.NodeStatus
import org.mesh.ffi.ConnectionInfo
import org.mesh.ffi.Reachability
import org.mesh.ffi.TorState
import org.mesh.ffi.torSupported

/** Screen 5: safety number (§4.3). */
@Composable
fun SafetyNumberScreen(repo: MeshRepository, nav: NavHostController, id: Long) {
    val scope = rememberCoroutineScope()
    val contact by rememberLoad(repo, id) { contact(id) }
    val number by rememberLoad(repo, id) { safetyNumber(id) }
    val path by rememberLoad(repo, id) { lastPath(id) }
    val connection by repo.connection.collectAsState()
    var verifyError by remember { mutableStateOf<String?>(null) }
    val c = contact?.getOrNull() ?: return
    val groups = number?.getOrNull()?.split(' ').orEmpty()

    Column(Modifier.fillMaxSize().statusBarsPadding().navigationBarsPadding()) {
        Row(Modifier.padding(start = 4.dp, top = 8.dp), verticalAlignment = Alignment.CenterVertically) {
            BackButton("Back") { nav.popBackStack() }
            Text("Safety number", style = MaterialTheme.typography.headlineSmall)
        }
        Column(
            Modifier.weight(1f).verticalScroll(rememberScrollState()).padding(horizontal = 20.dp, vertical = 16.dp),
            verticalArrangement = Arrangement.spacedBy(20.dp),
        ) {
            if (c.verified) {
                Notice(Mesh.TealTint, Mesh.TealDark) {
                    Icon(Icons.Outlined.VerifiedUser, contentDescription = null, modifier = Modifier.size(22.dp))
                    Text("Verified with ${c.displayName}", fontWeight = FontWeight.SemiBold, fontSize = 15.sp)
                }
            } else {
                Notice(Mesh.AmberBg, Mesh.AmberInk) {
                    Icon(Icons.Outlined.WarningAmber, contentDescription = null, modifier = Modifier.size(22.dp))
                    Text("Not verified yet", fontWeight = FontWeight.SemiBold, fontSize = 15.sp)
                }
            }
            Text(
                "Compare these numbers with ${c.displayName}'s screen. If they match, nobody is intercepting your chat.",
                fontSize = 15.sp, lineHeight = 22.sp, color = Mesh.Ink2,
            )
            Column(
                Modifier.fillMaxWidth().clip(RoundedCornerShape(20.dp)).background(Mesh.Surface).border(1.dp, Mesh.Line, RoundedCornerShape(20.dp))
                    .padding(horizontal = 18.dp, vertical = 22.dp).semantics { contentDescription = "Safety number ${groups.joinToString(" ")}" },
                verticalArrangement = Arrangement.spacedBy(14.dp),
            ) {
                groups.chunked(4).forEach { row ->
                    Row(Modifier.fillMaxWidth()) {
                        row.forEach { g ->
                            Text(g, fontFamily = Mesh.Mono, fontSize = 20.sp, letterSpacing = 1.sp, textAlign = TextAlign.Center, color = Mesh.Ink, modifier = Modifier.weight(1f))
                        }
                    }
                }
            }
            Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                PrimaryButton("Scan ${c.displayName}'s code to verify", { nav.navigate(Routes.scan(ScanMode.VERIFY, id)) })
                // No numbers on screen, nothing to compare: don't offer to mark them as matching.
                SecondaryButton(if (c.verified) "Mark as not verified" else "Numbers match: mark as verified", {
                    verifyError = null
                    scope.launch {
                        runCatching { repo.io { setVerified(id, !c.verified) } }
                            .onSuccess { repo.refresh() }
                            .onFailure { verifyError = it.userMessage() }
                    }
                }, enabled = c.verified || groups.isNotEmpty())
                verifyError?.let { Text(it, color = Mesh.Red, fontSize = 14.sp) }
            }
            Spacer(Modifier.height(8.dp))
            Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                Text("HOW MESSAGES REACH ${c.displayName.uppercase()}", fontSize = 13.sp, fontWeight = FontWeight.SemiBold, color = Mesh.Muted, letterSpacing = 0.6.sp)
                val p = path?.getOrNull()
                Route("Direct connection", p == DeliveryPath.DIRECT, if (p == DeliveryPath.DIRECT) "Last used" else "When both phones can reach each other")
                if (remember { torSupported() }) {
                    Route("Through Tor", p == DeliveryPath.TOR, if (p == DeliveryPath.TOR) "Last used" else "When no direct connection works")
                }
                Route("Through a relay node", p == DeliveryPath.RELAY, if (p == DeliveryPath.RELAY) "Last used" else "If a direct connection fails")
                Route("Their mailbox", p == DeliveryPath.MAILBOX, if (p == DeliveryPath.MAILBOX) "Last used" else "While their phone is offline")
                if (connection?.online != true) Text("You're offline right now.", fontSize = 13.sp, color = Mesh.Muted)
            }
        }
    }
}

@Composable
private fun Route(label: String, active: Boolean, state: String) {
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
        Box(Modifier.size(10.dp).background(if (active) Mesh.Teal else Mesh.Outline, CircleShape))
        Text(label, fontSize = 14.sp, modifier = Modifier.weight(1f))
        Text(state, fontSize = 13.sp, color = Mesh.Muted)
    }
}

/**
 * Screen 6: how this phone is connected, the community nodes it uses with
 * their live state, adding a node by code or QR, and auto-download rules.
 */
@Composable
fun NetworkScreen(repo: MeshRepository, nav: NavHostController) {
    val scope = rememberCoroutineScope()
    val connection by repo.connection.collectAsState()
    val net by repo.net.collectAsState()
    // Live: poll while the screen is visible, and sooner on a core event.
    var nodes by remember { mutableStateOf<List<NodeStatus>?>(null) }
    // A node on this phone (helper or dedicated) runs a confirmed reachability
    // check; prefer it so this screen and Settings tell the same story.
    var localReach by remember { mutableStateOf<Reachability?>(null) }
    val role by repo.settings.nodeRole.collectAsState()
    val helperMobileData by repo.settings.helperMobileData.collectAsState()
    PollWhileVisible(periodMs = 3_000, wake = repo.version) {
        nodes = attempt { repo.io { nodeStatuses() } }.getOrNull() ?: nodes
        localReach = attempt { repo.io { localNode() } }.getOrNull()?.info?.reachability
    }
    var removeError by remember { mutableStateOf<String?>(null) }
    var advanced by rememberSaveable { mutableStateOf(false) }

    Column(Modifier.fillMaxSize().statusBarsPadding().verticalScroll(rememberScrollState()).padding(bottom = 24.dp)) {
        Row(Modifier.fillMaxWidth().padding(start = 20.dp, end = 8.dp, top = 12.dp, bottom = 4.dp), verticalAlignment = Alignment.CenterVertically) {
            Text("Network", style = MaterialTheme.typography.headlineMedium, modifier = Modifier.weight(1f))
            IconButton(onClick = { nav.navigate(Routes.SETTINGS) }) {
                Icon(Icons.Outlined.Settings, contentDescription = "Settings", tint = Mesh.Ink2)
            }
        }
        connection?.let { c ->
            ReachableHeadline(reachLine(c, net, localReach))
            Column(Modifier.padding(horizontal = 16.dp).fillMaxWidth().clip(RoundedCornerShape(16.dp)).background(Mesh.Surface).border(1.dp, Mesh.Line, RoundedCornerShape(16.dp))) {
                // "Online" means a node is actually reachable, as on the Chats strip,
                // not just that the networking engine is running.
                Stat("Status", when {
                    !c.online -> "Offline"
                    net == NetKind.NONE -> "No internet"
                    c.connected -> "Online"
                    c.nodes > 0u || c.tor == TorState.STARTING -> "Connecting…"
                    c.tor == null && c.helper == null -> "Not reachable"
                    else -> "Not connected"
                })
                HorizontalDivider(color = Mesh.LineSoft)
                Stat("Phone network", when (net) { NetKind.WIFI -> "Wi-Fi"; NetKind.MOBILE -> "Mobile data"; NetKind.OTHER -> "Connected"; NetKind.NONE -> "None" })
                HorizontalDivider(color = Mesh.LineSoft)
                if (c.tor != null) {
                    Stat("Contacts through Tor", torStatus(c.tor))
                    HorizontalDivider(color = Mesh.LineSoft)
                }
                if (c.nodes > 0u) {
                    Stat("Nodes connected", "${c.nodesConnected} of ${c.nodes}")
                    HorizontalDivider(color = Mesh.LineSoft)
                }
                c.helper?.let { h ->
                    Stat("This phone's helper", when (h) {
                        HelperState.OFF -> "Off"
                        HelperState.RUNNING -> "On"
                        HelperState.REACHABLE -> "On · reachable"
                    })
                    HorizontalDivider(color = Mesh.LineSoft)
                }
                Stat("Relay reservations", "${c.relays}")
                HorizontalDivider(color = Mesh.LineSoft)
                Stat("Reachable directly", when (localReach) {
                    Reachability.PUBLIC -> "Yes"
                    Reachability.UNREACHABLE -> "No"
                    Reachability.UNKNOWN -> "Checking…"
                    null -> if (c.direct) "Yes" else "Not confirmed"
                })
                HorizontalDivider(color = Mesh.LineSoft)
                Stat("Waiting to send", "${c.outbox}")
            }
        }
        // Default nodes (P12-a) last: they are the fallback, used only when needed.
        val list = nodes.orEmpty().sortedBy { it.kind == NodeKind.DEFAULT }
        if (list.isNotEmpty()) {
            Text(
                "YOUR NODES", fontSize = 13.sp, fontWeight = FontWeight.SemiBold, color = Mesh.Muted, letterSpacing = 0.6.sp,
                modifier = Modifier.padding(start = 20.dp, top = 24.dp, bottom = 8.dp),
            )
        }
        var removing by remember { mutableStateOf<NodeStatus?>(null) }
        var managing by remember { mutableStateOf<NodeStatus?>(null) }
        list.forEach { n ->
            val off = if (connection?.helper == HelperState.OFF) helperOffLine(role, helperMobileData) else null
            NodeRow(n, online = connection?.online == true, helperOff = off, onOpen = { if (n.kind == NodeKind.PAIRED) managing = n }) { removing = n }
        }
        managing?.let { n -> PairedNodeDialog(repo, n) { managing = null } }
        removing?.let { n ->
            AlertDialog(
                onDismissRequest = { removing = null },
                title = { Text("Remove this node?") },
                text = {
                    Text(
                        (if (n.inboxes > 0u) "${n.inboxes} of your contacts reach your mailbox through it. They will fall back to your other nodes, or to reaching you directly."
                        else "Mesh will stop using it.") +
                            if (n.kind == NodeKind.DEFAULT) {
                                " It's one of Mesh's default nodes and won't be added back. Without it, you need a node of your own or a contact's."
                            } else "",
                    )
                },
                confirmButton = {
                    TextButton(onClick = {
                        removing = null
                        removeError = null
                        scope.launch {
                            // A failure must show: otherwise the node looks removed but stays in use.
                            runCatching { repo.io { removeNode(n.id) } }.onFailure { removeError = it.userMessage() }
                            repo.refresh()
                        }
                    }) { Text("Remove", color = Mesh.Red) }
                },
                dismissButton = { TextButton(onClick = { removing = null }) { Text("Cancel", color = Mesh.Muted) } },
            )
        }
        removeError?.let { Text(it, color = Mesh.Red, fontSize = 13.sp, modifier = Modifier.padding(horizontal = 20.dp, vertical = 8.dp)) }
        // Nodes are optional (docs/P13_PLAN.md): contacts reach each other
        // without one, so nobody has to understand them first.
        TextButton(onClick = { advanced = !advanced }, modifier = Modifier.padding(start = 8.dp, top = 12.dp)) {
            Text(if (advanced) "Hide advanced" else "Advanced: use a node", color = Mesh.TealDark)
        }
        if (advanced) {
            NodeIntro("A node is optional. It holds your messages while your phone is off, and groups need one. It only ever sees scrambled data.")
            AddNode(repo, nav)
        }
        AutoDownloadRules(repo)
    }
}

/**
 * Where a group that needs a node leads: contacts who offer theirs, which
 * takes no setting up, then the ways the Network screen has under Advanced.
 */
@Composable
fun UseNodeScreen(repo: MeshRepository, nav: NavHostController) {
    val ready by rememberLoad(repo) { nodes().canHoldMail() }
    val offering by rememberLoad(repo) {
        contacts().filter { c -> c.status == ContactStatus.ACCEPTED && offeredNodes(c.id).isNotEmpty() }
    }
    Column(
        Modifier.fillMaxSize().statusBarsPadding().navigationBarsPadding().imePadding()
            .verticalScroll(rememberScrollState()).padding(bottom = 24.dp),
    ) {
        Row(Modifier.padding(start = 4.dp, top = 8.dp), verticalAlignment = Alignment.CenterVertically) {
            BackButton("Back") { nav.popBackStack() }
            Text("Find a node", style = MaterialTheme.typography.headlineSmall)
        }
        if (ready?.getOrNull() == true) {
            Notice(Mesh.TealTint, Mesh.TealDark, Modifier.padding(horizontal = 16.dp, vertical = 8.dp)) {
                Text("This phone uses a node now, so you can start and join groups.", fontSize = 14.sp, lineHeight = 20.sp)
            }
        }
        NodeIntro("A node holds your messages until your phone fetches them. It only ever sees scrambled data.")
        val friends = offering?.getOrNull()
        SectionLabel("FROM A CONTACT")
        if (friends != null && friends.isEmpty()) {
            NodeIntro("The easiest way is a friend's node. None of your contacts offers one yet; when one does, they appear here.")
        } else if (friends != null) {
            Column(Modifier.padding(horizontal = 16.dp).fillMaxWidth().clip(RoundedCornerShape(16.dp)).background(Mesh.Surface).border(1.dp, Mesh.Line, RoundedCornerShape(16.dp))) {
                friends.forEachIndexed { i, c ->
                    if (i > 0) HorizontalDivider(color = Mesh.LineSoft)
                    NodeOption(c.displayName, "Can hold messages for you.", action = "Open" to { nav.navigate(Routes.contact(c.id)) })
                }
            }
        }
        SectionLabel("BY ITS CODE")
        AddNode(repo, nav)
    }
}

@Composable
private fun SectionLabel(text: String) {
    Text(
        text, fontSize = 13.sp, fontWeight = FontWeight.SemiBold, color = Mesh.Muted, letterSpacing = 0.6.sp,
        modifier = Modifier.padding(start = 20.dp, top = 16.dp, bottom = 8.dp),
    )
}

@Composable
private fun NodeIntro(text: String) {
    Text(text, fontSize = 14.sp, color = Mesh.Muted, lineHeight = 21.sp, modifier = Modifier.padding(horizontal = 20.dp, vertical = 8.dp))
}

/** Add a node by its code or QR code, or run one. */
@Composable
private fun AddNode(repo: MeshRepository, nav: NavHostController) {
    val scope = rememberCoroutineScope()
    var code by remember { mutableStateOf("") }
    var busy by remember { mutableStateOf(false) }
    var message by remember { mutableStateOf<Pair<String, Boolean>?>(null) }

    fun add() {
        if (busy || code.isBlank()) return
        busy = true
        scope.launch {
            message = runCatching { repo.io { addNode(code.trim()) } }
                .fold({ code = ""; (if (it.isEmpty()) "You already have that node." else "Node added. Reconnecting…") to false }, { it.userMessage() to true })
            repo.refresh()
            busy = false
        }
    }

    Column(Modifier.padding(horizontal = 20.dp, vertical = 8.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
        OutlinedTextField(
            value = code, onValueChange = { code = it; message = null },
            label = { Text("Node code (MESHNODE1:… or /ip4/…/p2p/…)") },
            modifier = Modifier.fillMaxWidth(), maxLines = 4, shape = RoundedCornerShape(12.dp),
            colors = OutlinedTextFieldDefaults.colors(focusedBorderColor = Mesh.Teal, unfocusedBorderColor = Mesh.Field, focusedContainerColor = Mesh.Surface, unfocusedContainerColor = Mesh.Surface),
        )
        message?.let { (text, isError) -> Text(text, color = if (isError) Mesh.Red else Mesh.TealDark, fontSize = 13.sp) }
        PrimaryButton(if (busy) "Adding…" else "Add node", ::add, enabled = !busy && code.isNotBlank(), height = 52.dp)
        SecondaryButton("Scan a node's QR code", { nav.navigate(Routes.scan(ScanMode.NODE)) })
    }
    RunANode { nav.navigate(Routes.SETTINGS) }
}

/** Screen 6: when photos, videos and files download without a tap (§8.3 step 4). */
@Composable
private fun AutoDownloadRules(repo: MeshRepository) {
    val rules by repo.mediaRules.rules.collectAsState()
    Text(
        "AUTO-DOWNLOAD", fontSize = 13.sp, fontWeight = FontWeight.SemiBold, color = Mesh.Muted, letterSpacing = 0.6.sp,
        modifier = Modifier.padding(start = 20.dp, top = 8.dp, bottom = 8.dp),
    )
    Column(Modifier.padding(horizontal = 16.dp).fillMaxWidth().clip(RoundedCornerShape(16.dp)).background(Mesh.Surface).border(1.dp, Mesh.Line, RoundedCornerShape(16.dp))) {
        RuleRow("Photos and voice messages", rules.images) { repo.mediaRules.set(rules.copy(images = it)) }
        HorizontalDivider(color = Mesh.LineSoft)
        RuleRow("Videos", rules.videos) { repo.mediaRules.set(rules.copy(videos = it)) }
        HorizontalDivider(color = Mesh.LineSoft)
        RuleRow("Files", rules.files) { repo.mediaRules.set(rules.copy(files = it)) }
    }
    Text(
        "Anything else waits until you tap it.",
        fontSize = 13.sp, color = Mesh.Muted, modifier = Modifier.padding(horizontal = 20.dp, vertical = 8.dp),
    )
}

@Composable
private fun RuleRow(label: String, value: AutoDownload, onChange: (AutoDownload) -> Unit) {
    var open by remember { mutableStateOf(false) }
    Box {
        Row(
            Modifier.fillMaxWidth().clickable { open = true }.padding(horizontal = 16.dp, vertical = 12.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(label, fontSize = 15.sp, modifier = Modifier.weight(1f))
            Text(value.label, fontSize = 15.sp, fontWeight = FontWeight.SemiBold, color = Mesh.TealDark)
        }
        DropdownMenu(expanded = open, onDismissRequest = { open = false }) {
            AutoDownload.entries.forEach { option ->
                DropdownMenuItem(text = { Text(option.label) }, onClick = { open = false; onChange(option) })
            }
        }
    }
}

/** Why this phone's helper doesn't run, as under "Help the network" in Settings. */
internal fun helperOffLine(role: NodeRole, mobileData: Boolean): String = when {
    role != NodeRole.HELPER -> "Off · turn it on in Settings"
    mobileData -> "Off · waiting for the charger and a connection"
    else -> "Off · waiting for the charger and Wi-Fi"
}

/** One community node and what it is doing for us right now. [helperOff] says why our own helper isn't running, if so. */
@Composable
private fun NodeRow(n: NodeStatus, online: Boolean, helperOff: String?, onOpen: () -> Unit, onRemove: () -> Unit) {
    val (dot, state) = when {
        !online -> Mesh.Outline to "Offline"
        n.kind == NodeKind.OWN && helperOff != null -> Mesh.Outline to helperOff
        n.kind == NodeKind.OWN && n.connected -> Mesh.Teal to "Running"
        n.connected && n.relayed -> Mesh.Teal to "Connected through a relay"
        n.connected -> Mesh.Teal to "Connected"
        else -> Mesh.AmberInk to "Connecting…"
    }
    val roles = buildList {
        when (n.kind) {
            NodeKind.PAIRED -> add("your node")
            NodeKind.CONTACT -> add(if (n.alwaysOn) "a contact's node" else "a contact's phone")
            NodeKind.OWN -> add("this phone's helper")
            NodeKind.DEFAULT -> add("Mesh default node")
            NodeKind.ADDED -> {}
        }
        if (n.mailbox) add("mailbox") else if (online) add("mailbox pending")
        if (n.push) add("push")
        if (n.inboxes > 0u) add("${n.inboxes} ${if (n.inboxes == 1u) "inbox" else "inboxes"}")
    }
    Row(
        Modifier.fillMaxWidth().clickable(enabled = n.kind == NodeKind.PAIRED, onClick = onOpen)
            .padding(start = 20.dp, end = 8.dp, top = 6.dp, bottom = 6.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Box(Modifier.size(10.dp).background(dot, CircleShape))
        Column(Modifier.weight(1f).padding(start = 12.dp), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            Text(nodeHost(n.addr), fontSize = 15.sp, fontWeight = FontWeight.SemiBold)
            Text(
                (listOf(state) + roles).joinToString(" · "),
                fontSize = 13.sp, color = Mesh.Muted,
            )
            Text(n.addr, fontFamily = Mesh.Mono, fontSize = 11.sp, color = Mesh.Muted, maxLines = 1, overflow = TextOverflow.Ellipsis)
        }
        IconButton(onClick = onRemove) { Icon(Icons.Outlined.Delete, contentDescription = "Remove node", tint = Mesh.Muted) }
    }
}

/** `/ip4/203.0.113.7/udp/4001/…` → `203.0.113.7`; `/dns4/node.example/…` → `node.example`. */
internal fun nodeHost(addr: String): String {
    val parts = addr.split('/').filter { it.isNotEmpty() }
    val i = parts.indexOfFirst { it in setOf("ip4", "ip6", "dns", "dns4", "dns6") }
    return if (i >= 0 && i + 1 < parts.size) parts[i + 1] else addr.take(24)
}

@Composable
private fun Stat(label: String, value: String) {
    Row(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 12.dp)) {
        Text(label, fontSize = 15.sp, modifier = Modifier.weight(1f))
        Text(value, fontSize = 15.sp, fontWeight = FontWeight.SemiBold, color = Mesh.Ink2)
    }
}

private fun torStatus(t: TorState?): String = when (t) {
    TorState.REACHABLE, TorState.RENEWING -> "Ready"
    TorState.STARTING -> "Connecting\u2026"
    TorState.UNAVAILABLE -> "Blocked here"
    TorState.FAILED -> "Not working"
    null -> "Off"
}

/** How contacts can reach this phone right now, in one line (P12-e). Good news or not. */
internal fun reachLine(c: ConnectionInfo, net: NetKind, localReach: Reachability?): Pair<String, Boolean> = when {
    !c.online -> "Offline: messages wait on this phone until Mesh connects." to false
    net == NetKind.NONE -> "No internet: messages wait on this phone." to false
    c.direct || localReach == Reachability.PUBLIC -> "Reachable directly: contacts connect straight to this phone." to true
    c.relays > 0u -> "Reachable through a relay: contacts connect through your node, and directly when the networks allow." to true
    c.tor.letsIn -> when {
        c.nodes == 0u -> "Contacts you added reach this phone through Tor while Mesh is running. Nobody else can."
        c.nodesConnected == 0u ->
            "Reachable through Tor: contacts you added connect while Mesh is running. Your nodes can't be reached right now."
        else -> "Reachable through Tor: contacts you added connect while Mesh is running. Otherwise messages wait on your node."
    } to true
    c.nodesConnected > 0u -> "Reachable by mailbox only: messages wait on your node until this phone checks." to true
    c.helper == HelperState.REACHABLE && c.tor != TorState.STARTING ->
        "Contacts can leave messages on this phone's helper while it runs. A node elsewhere would keep them while this phone is off." to true
    c.nodes > 0u -> "Connecting to your nodes\u2026" to false
    c.tor == TorState.STARTING ->
        "Connecting to Tor, so your contacts can reach this phone. On a slow network this can take several minutes." to false
    c.tor == null && c.helper == HelperState.OFF ->
        "This phone's helper is off and you have no other node, so contacts can't reach you. The list below says what it waits for." to false
    c.tor != null || c.helper != null -> {
        val who = if (c.tor != null) "Tor doesn't work here right now, so contacts" else "Contacts"
        val where = if (net == NetKind.WIFI) "reach you on the same Wi-Fi only" else "can't reach you on this network"
        "$who $where." to false
    }
    else -> "Contacts can't reach you yet. Turn on \u201cUse Tor when needed\u201d in Settings." to false
}

@Composable
private fun ReachableHeadline(line: Pair<String, Boolean>) {
    val (text, good) = line
    Row(
        Modifier.padding(start = 16.dp, end = 16.dp, bottom = 12.dp).fillMaxWidth().clip(RoundedCornerShape(12.dp))
            .background(if (good) Mesh.TealTint else Mesh.AmberBg).padding(horizontal = 14.dp, vertical = 12.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Box(Modifier.size(8.dp).background(if (good) Mesh.Teal else Mesh.AmberInk, CircleShape))
        Text(text, color = if (good) Mesh.TealDark else Mesh.AmberInk, fontSize = 14.sp, lineHeight = 20.sp, modifier = Modifier.weight(1f))
    }
}

/**
 * The ways to run a node, with what each costs the owner (P12-e). A node
 * holds your mail while your phone is off and lets contacts reach you.
 */
@Composable
private fun RunANode(onHelper: () -> Unit) {
    Text(
        "RUN A NODE", fontSize = 13.sp, fontWeight = FontWeight.SemiBold, color = Mesh.Muted, letterSpacing = 0.6.sp,
        modifier = Modifier.padding(start = 20.dp, top = 8.dp, bottom = 8.dp),
    )
    Column(Modifier.padding(horizontal = 16.dp).fillMaxWidth().clip(RoundedCornerShape(16.dp)).background(Mesh.Surface).border(1.dp, Mesh.Line, RoundedCornerShape(16.dp))) {
        NodeOption(
            "This phone, while charging",
            "Holds mail for your contacts while plugged in. Runs on Wi-Fi, and on mobile data only if you allow it. " +
                "Contacts see your internet address.",
            action = "Settings" to onHelper,
        )
        HorizontalDivider(color = Mesh.LineSoft)
        NodeOption(
            "A spare phone at home",
            "Always on. Install Mesh on it, choose \u201cUse this phone as a node\u201d, then scan its pairing code here. " +
                "Needs a router that lets it be reached; it uses your home connection and power.",
        )
        HorizontalDivider(color = Mesh.LineSoft)
        NodeOption(
            "A server",
            "Most reliable, and works when everyone is on mobile data. Run mesh-node on a server with a public address, " +
                "open UDP and TCP port 4001, and add its code above.",
        )
    }
    Spacer(Modifier.height(16.dp))
}

@Composable
private fun NodeOption(title: String, detail: String, action: Pair<String, () -> Unit>? = null) {
    Row(Modifier.fillMaxWidth().padding(start = 16.dp, end = 8.dp, top = 12.dp, bottom = 12.dp), verticalAlignment = Alignment.CenterVertically) {
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
            Text(title, fontSize = 15.sp, fontWeight = FontWeight.SemiBold)
            Text(detail, fontSize = 13.sp, color = Mesh.Muted, lineHeight = 18.sp)
        }
        action?.let { (label, onClick) -> TextButton(onClick = onClick) { Text(label, color = Mesh.TealDark) } }
    }
}
