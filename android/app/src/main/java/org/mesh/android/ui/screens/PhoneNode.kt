package org.mesh.android.ui.screens

import org.mesh.android.ui.attempt
import org.mesh.android.ui.PollWhileVisible
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.systemBarsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.Info
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.RadioButton
import androidx.compose.material3.RadioButtonDefaults
import androidx.compose.material3.Switch
import androidx.compose.material3.SwitchDefaults
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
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
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.compose.LifecycleResumeEffect
import androidx.navigation.NavHostController
import kotlinx.coroutines.delay
import androidx.compose.ui.text.style.TextAlign
import org.mesh.android.ui.LocalConfirmUser
import kotlinx.coroutines.launch
import android.content.Context
import android.content.Intent
import android.os.Build
import android.provider.Settings
import org.mesh.android.core.BatteryExemption
import org.mesh.android.core.PublicIpv6
import org.mesh.android.core.MeshRepository
import org.mesh.android.core.NodeRole
import org.mesh.android.core.userMessage
import org.mesh.android.ui.Routes
import org.mesh.android.ui.components.BackButton
import org.mesh.android.ui.components.Notice
import org.mesh.android.ui.components.PrimaryButton
import org.mesh.android.ui.components.QrCode
import org.mesh.android.ui.components.SecondaryButton
import org.mesh.android.ui.theme.Mesh
import org.mesh.ffi.LocalNode
import org.mesh.ffi.NodeInfo
import org.mesh.ffi.NodeScope
import org.mesh.ffi.NodeStatus
import org.mesh.ffi.Reachability
import org.mesh.ffi.TorState
import org.mesh.ffi.torSupported

/** What sharing a node means, said before anyone turns one on (§7.6.8). */
private const val HOME_IP_NOTE =
    "People who use your node see your home internet address, as they would with any server. " +
        "By default only your contacts can keep a mailbox or relay through it."

// ───────────── dedicated mode: setup and status (§7.6.5) ─────────────

/** First launch on a spare phone: "Use this phone as a node". */
@Composable
fun NodeSetupScreen(repo: MeshRepository, nav: NavHostController) {
    val context = LocalContext.current
    var storage by remember { mutableStateOf(repo.settings.dedicatedStorageMib) }
    Column(
        Modifier.fillMaxSize().systemBarsPadding().verticalScroll(rememberScrollState())
            .padding(start = 24.dp, end = 24.dp, top = 16.dp, bottom = 32.dp),
        verticalArrangement = Arrangement.spacedBy(20.dp),
    ) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            BackButton("Back") { nav.popBackStack() }
            Text("Use this phone as a node", style = MaterialTheme.typography.headlineSmall)
        }
        Text(
            "A spare phone left on the charger at home can do the job of a server: it holds encrypted mail " +
                "while your contacts' phones are off, and helps phones find and reach each other.",
            style = MaterialTheme.typography.bodyLarge, color = Mesh.Ink2,
        )
        Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
            Point("This phone won't have an identity or chats. You manage it from your everyday phone by scanning its code.")
            Point("Keep it plugged in and on Wi-Fi. It starts by itself after a restart.")
            Point("It only ever stores scrambled data it can't read.")
        }
        Notice(Mesh.AmberBg, Mesh.AmberInk) {
            Icon(Icons.Outlined.Info, contentDescription = null)
            Text(HOME_IP_NOTE, fontSize = 13.sp, lineHeight = 18.sp)
        }
        Text("STORAGE FOR OTHERS", fontSize = 13.sp, fontWeight = FontWeight.SemiBold, color = Mesh.Muted, letterSpacing = 0.6.sp)
        Column(Modifier.fillMaxWidth().clip(RoundedCornerShape(16.dp)).background(Mesh.Surface).border(1.dp, Mesh.Line, RoundedCornerShape(16.dp))) {
            listOf(2048L to "2 GB", 4096L to "4 GB", 8192L to "8 GB", 16384L to "16 GB").forEachIndexed { i, (mib, label) ->
                if (i > 0) HorizontalDivider(color = Mesh.LineSoft)
                Row(
                    Modifier.fillMaxWidth().clickable { storage = mib }.padding(horizontal = 12.dp, vertical = 4.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    RadioButton(selected = storage == mib, onClick = { storage = mib }, colors = RadioButtonDefaults.colors(selectedColor = Mesh.Teal))
                    Text(label, fontSize = 15.sp)
                }
            }
        }
        Spacer(Modifier.height(4.dp))
        PrimaryButton("Start the node", {
            repo.becomeDedicatedNode(storage)
            if (!BatteryExemption.granted(context)) BatteryExemption.request(context)
            nav.navigate(Routes.NODE_STATUS) { popUpTo(0) { inclusive = true } }
        })
    }
}

/** The spare phone's only screen: pairing code and what the node is doing. */
@Composable
fun NodeStatusScreen(repo: MeshRepository, nav: NavHostController) {
    val context = LocalContext.current
    var node by remember { mutableStateOf<LocalNode?>(null) }
    var error by remember { mutableStateOf<String?>(null) }
    var exempt by remember { mutableStateOf(BatteryExemption.granted(context)) }
    var confirmStop by remember { mutableStateOf(false) }
    var showOld by remember { mutableStateOf(false) }
    // D20: the pairing code makes whoever scans it first this node's admin,
    // even from a photo. Show it only on request, and only for a while.
    var showPairing by remember { mutableStateOf(false) }
    LaunchedEffect(showPairing) {
        if (showPairing) {
            delay(PAIRING_SHOWN_MS)
            showPairing = false
        }
    }
    val confirm = LocalConfirmUser.current
    LifecycleResumeEffect(Unit) {
        exempt = BatteryExemption.granted(context)
        onPauseOrDispose { }
    }
    PollWhileVisible(periodMs = 3_000) {
        attempt { repo.io { localNode() } }
            .onSuccess { node = it; error = null }
            .onFailure { error = it.userMessage() }
    }

    Column(
        Modifier.fillMaxSize().systemBarsPadding().verticalScroll(rememberScrollState())
            .padding(start = 20.dp, end = 20.dp, top = 20.dp, bottom = 32.dp),
        verticalArrangement = Arrangement.spacedBy(18.dp),
    ) {
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            MeshLogo(Modifier.size(40.dp))
            Column {
                Text("Mesh node", style = MaterialTheme.typography.headlineSmall)
                Text("This phone serves the network", fontSize = 13.sp, color = Mesh.Muted)
            }
        }
        if (!exempt) {
            Notice(Mesh.AmberBg, Mesh.AmberInk) {
                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text("Android may pause the node to save battery. Let Mesh run in the background so it stays up.", fontSize = 13.sp, lineHeight = 18.sp)
                    TextButton(onClick = { BatteryExemption.request(context) }) { Text("Allow", color = Mesh.AmberInk, fontWeight = FontWeight.SemiBold) }
                }
            }
        }
        val n = node
        when {
            n == null && error != null -> Text(error!!, color = Mesh.Red, fontSize = 14.sp)
            n == null -> Text("Starting…", color = Mesh.Muted, fontSize = 15.sp)
            else -> {
                val pairing = n.pairingCode
                if (pairing != null && !showPairing) {
                    Column(
                        Modifier.fillMaxWidth().clip(RoundedCornerShape(20.dp)).background(Mesh.Surface)
                            .border(1.dp, Mesh.Line, RoundedCornerShape(20.dp)).padding(20.dp),
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(12.dp),
                    ) {
                        Text("Not paired yet", fontWeight = FontWeight.SemiBold, fontSize = 17.sp)
                        Text(
                            "Whoever scans the pairing code first manages this node. Show it only when your own phone is ready to scan.",
                            fontSize = 13.sp, color = Mesh.Muted, lineHeight = 18.sp, textAlign = TextAlign.Center,
                        )
                        PrimaryButton("Show pairing code", { showPairing = true }, height = 48.dp)
                    }
                } else if (pairing != null) {
                    Column(
                        Modifier.fillMaxWidth().clip(RoundedCornerShape(20.dp)).background(Mesh.Surface)
                            .border(1.dp, Mesh.Line, RoundedCornerShape(20.dp)).padding(20.dp),
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(12.dp),
                    ) {
                        Text("Pair with your phone", fontWeight = FontWeight.SemiBold, fontSize = 17.sp)
                        QrCode(pairing, Modifier.size(240.dp), description = "Pairing code for this node")
                        Text(
                            "On your everyday phone: Network → Scan a node's QR code. The code works once; " +
                                "after that, only paired phones can manage this node. It hides again after 5 minutes.",
                            fontSize = 13.sp, color = Mesh.Muted, lineHeight = 18.sp,
                        )
                        TextButton(onClick = { showPairing = false }) { Text("Hide code", color = Mesh.TealDark) }
                    }
                } else {
                    Notice(Mesh.TealTint, Mesh.TealDark) {
                        Text("Paired. Manage this node from your phone's Network screen.", fontSize = 14.sp)
                    }
                }
                InfoCard(n.info)
                TextButton(onClick = { showOld = !showOld }) {
                    Text(if (showOld) "Hide code for older apps" else "Code for older Mesh apps", color = Mesh.TealDark)
                }
                if (showOld) {
                    Column(horizontalAlignment = Alignment.CenterHorizontally, modifier = Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        QrCode(n.nodeCode, Modifier.size(200.dp), description = "Node code for older apps")
                        Text(
                            "Older apps can't pair. They can still add this node with this code, " +
                                "but only use it while it is open to anyone.",
                            fontSize = 12.sp, color = Mesh.Muted, lineHeight = 17.sp,
                        )
                    }
                }
            }
        }
        Notice(Mesh.Surface, Mesh.Muted) {
            Icon(Icons.Outlined.Info, contentDescription = null)
            Text(HOME_IP_NOTE, fontSize = 12.sp, lineHeight = 17.sp)
        }
        // D21: anyone holding the spare phone could stop it; ask for its screen lock.
        SecondaryButton("Stop being a node", { confirm("Stop this phone being a node") { confirmStop = true } })
    }
    if (confirmStop) {
        AlertDialog(
            onDismissRequest = { confirmStop = false },
            title = { Text("Stop the node?") },
            text = { Text("Mail waiting here stays on this phone until it expires, but nobody can fetch it while the node is off.") },
            confirmButton = {
                TextButton(onClick = {
                    confirmStop = false
                    repo.leaveDedicatedNode()
                    nav.navigate(Routes.ONBOARDING) { popUpTo(0) { inclusive = true } }
                }) { Text("Stop", color = Mesh.Red) }
            },
            dismissButton = { TextButton(onClick = { confirmStop = false }) { Text("Cancel", color = Mesh.Muted) } },
        )
    }
}

@Composable
private fun Point(text: String) {
    Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
        Box(Modifier.padding(top = 7.dp).size(8.dp).background(Mesh.Teal, CircleShape))
        Text(text, fontSize = 14.sp, color = Mesh.Ink2, lineHeight = 20.sp)
    }
}

/** One line on what reachability means for the people using the node (§7.6.3). */
fun reachabilityText(r: Reachability): Pair<String, String> = when (r) {
    Reachability.PUBLIC -> "Reachable" to "Holds mail, relays connections and helps phones find each other."
    Reachability.UNREACHABLE -> "Not reachable from outside" to
        "Your router doesn't let others connect in (no UPnP). It still holds mail, through a relay, but can't relay for others."
    Reachability.UNKNOWN -> "Checking…" to "Finding out whether others can connect to it."
}

/**
 * How contacts can reach a running helper, for "Running: …"
 * (docs/TOR_PLAN.md, T4). Tor that doesn't work is [torProblem]'s to tell.
 */
internal fun helperReach(r: Reachability, tor: TorState?): String {
    val public = r == Reachability.PUBLIC
    return when (tor) {
        TorState.REACHABLE, TorState.RENEWING -> if (public) "reachable directly and through Tor" else "reachable through Tor"
        TorState.STARTING -> if (public) "reachable directly, starting Tor\u2026" else "starting Tor\u2026"
        TorState.UNAVAILABLE, TorState.FAILED, null -> reachabilityText(r).first.lowercase()
    }
}

/** Why contacts can't come in through Tor although it is on, if they can't. */
internal fun torProblem(tor: TorState?): String? = when (tor) {
    TorState.UNAVAILABLE -> "Tor unavailable on this network."
    TorState.FAILED -> "Tor couldn't start. It is tried again the next time this phone starts helping."
    TorState.STARTING, TorState.REACHABLE, TorState.RENEWING, null -> null
}

/** "holding mail for 2 of your contacts", without "1 … contacts" or "0 of". */
fun heldFor(accounts: UInt): String = when (accounts) {
    0u -> "not holding mail for anyone yet"
    1u -> "holding mail for 1 contact"
    else -> "holding mail for $accounts contacts"
}

@Composable
fun InfoCard(info: NodeInfo) {
    val (reach, detail) = reachabilityText(info.reachability)
    Column(Modifier.fillMaxWidth().clip(RoundedCornerShape(16.dp)).background(Mesh.Surface).border(1.dp, Mesh.Line, RoundedCornerShape(16.dp))) {
        Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                val dot = when (info.reachability) {
                    Reachability.PUBLIC -> Mesh.Teal
                    Reachability.UNREACHABLE -> Mesh.AmberInk
                    Reachability.UNKNOWN -> Mesh.Outline
                }
                Box(Modifier.size(10.dp).background(dot, CircleShape))
                Text(reach, fontSize = 15.sp, fontWeight = FontWeight.SemiBold)
            }
            Text(detail, fontSize = 13.sp, color = Mesh.Muted, lineHeight = 18.sp)
        }
        HorizontalDivider(color = Mesh.LineSoft)
        Line("Mailboxes held", "${info.accounts}")
        HorizontalDivider(color = Mesh.LineSoft)
        Line("Storage", "${mb(info.storageUsed)} of ${mb(info.storageTotal)}")
        HorizontalDivider(color = Mesh.LineSoft)
        Line("Who can use it", if (info.scope == NodeScope.OPEN) "Anyone" else "${info.allowlisted} contacts")
        HorizontalDivider(color = Mesh.LineSoft)
        Line("Up for", duration(info.uptimeSecs.toLong()))
    }
}

@Composable
private fun Line(label: String, value: String) {
    Row(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 12.dp)) {
        Text(label, fontSize = 15.sp, modifier = Modifier.weight(1f))
        Text(value, fontSize = 15.sp, fontWeight = FontWeight.SemiBold, color = Mesh.Ink2)
    }
}

private fun mb(bytes: ULong): String {
    val mib = bytes.toLong() / (1024 * 1024)
    return if (mib >= 1024) "%.1f GB".format(mib / 1024.0) else "$mib MB"
}

private fun duration(secs: Long): String = when {
    secs < 60 -> "${secs}s"
    secs < 3600 -> "${secs / 60} min"
    secs < 86_400 -> "${secs / 3600} h ${secs % 3600 / 60} min"
    else -> "${secs / 86_400} d ${secs % 86_400 / 3600} h"
}

// ───────────── helper mode (§7.6.1, decision D5) ─────────────

private const val HELPER_TEXT =
    "While this phone is plugged in, it holds encrypted mail for your contacts when their phones are off " +
        "(up to 512 MB). It runs on Wi-Fi, and on mobile data only if you allow it. It stops as soon as you unplug."

/** What to ask before the helper starts, from the network the phone is on now. */
private enum class NetworkPrompt {
    /**
     * On Wi-Fi. Even with a public IPv6 address, home routers usually block
     * incoming connections, so contacts on mobile data can't reach the
     * helper; mobile data may fix that.
     */
    SWITCH_TO_MOBILE,
    /** On mobile data with public IPv6: contacts can connect in, at the cost of data. */
    USE_MOBILE,
}

private fun networkPrompt(context: Context): NetworkPrompt? {
    val now = PublicIpv6.current(context)
    return when {
        now.link == PublicIpv6.Link.WIFI -> NetworkPrompt.SWITCH_TO_MOBILE
        now.link == PublicIpv6.Link.MOBILE && now.publicV6 -> NetworkPrompt.USE_MOBILE
        else -> null
    }
}

/** Opens the Wi-Fi switch, so the owner can move to mobile data. */
private fun openWifiSettings(context: Context) {
    val panel = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) Intent(Settings.Panel.ACTION_WIFI) else Intent(Settings.ACTION_WIFI_SETTINGS)
    runCatching { context.startActivity(panel.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)) }
}

/**
 * Turns the helper on. Asks for the battery exemption first if it's
 * missing; otherwise, when the owner chose mobile data while on Wi-Fi,
 * opens the Wi-Fi switch. Two system screens at once would bury one; the
 * Settings card offers the Wi-Fi switch again while it still matters.
 */
private fun startHelper(repo: MeshRepository, context: Context, mobileData: Boolean, offerWifiSwitch: Boolean) {
    repo.setHelperMobileData(mobileData)
    repo.setHelper(true)
    when {
        !BatteryExemption.granted(context) -> {
            // The system battery screen is ours to come back from: don't trip the app lock.
            repo.lock.leavingOnPurpose()
            BatteryExemption.request(context)
        }
        offerWifiSwitch -> openWifiSettings(context)
    }
}

/**
 * Turning the helper on: checks for a public IPv6 address first and, when
 * mobile data would make the phone reachable, asks about using it. Returns
 * the action to run and the dialog to place in the composition.
 */
@Composable
private fun rememberHelperStarter(repo: MeshRepository): Pair<() -> Unit, @Composable () -> Unit> {
    val context = LocalContext.current
    var prompt by remember { mutableStateOf<NetworkPrompt?>(null) }
    val start: () -> Unit = {
        val p = networkPrompt(context)
        if (p == null) startHelper(repo, context, mobileData = false, offerWifiSwitch = false) else prompt = p
    }
    val dialog: @Composable () -> Unit = {
        prompt?.let { p ->
            val why = when (p) {
                NetworkPrompt.SWITCH_TO_MOBILE ->
                    "Home Wi-Fi routers usually stop other phones from connecting in, so your contacts may not reach " +
                        "this phone while it's on Wi-Fi. Many mobile networks let them, over IPv6.\n\nTo help over mobile " +
                        "data, turn Wi-Fi off while the phone is plugged in. This uses your data plan."
                NetworkPrompt.USE_MOBILE ->
                    "Your mobile network gives this phone a public IPv6 address, so your contacts' phones can connect to it " +
                        "directly.\n\nHelping over mobile data uses your data plan while the phone is plugged in. " +
                        "Without it, this phone only helps on Wi-Fi."
            }
            AlertDialog(
                onDismissRequest = { prompt = null },
                title = { Text("Help over mobile data?") },
                text = { Text(why) },
                confirmButton = {
                    TextButton(onClick = {
                        prompt = null
                        startHelper(repo, context, mobileData = true, offerWifiSwitch = p == NetworkPrompt.SWITCH_TO_MOBILE)
                    }) { Text("Use mobile data", color = Mesh.TealDark, fontWeight = FontWeight.SemiBold) }
                },
                dismissButton = {
                    TextButton(onClick = {
                        prompt = null
                        startHelper(repo, context, mobileData = false, offerWifiSwitch = false)
                    }) { Text("Wi-Fi only", color = Mesh.Muted) }
                },
            )
        }
    }
    return start to dialog
}

/** Suggested once after onboarding; off until accepted. */
@Composable
fun HelperOfferDialog(repo: MeshRepository) {
    val me by repo.me.collectAsState()
    var show by remember { mutableStateOf(false) }
    val (turnOn, networkDialog) = rememberHelperStarter(repo)
    networkDialog()
    LaunchedEffect(me) {
        if (me != null && !repo.settings.helperOffered && repo.settings.nodeRole.value == NodeRole.OFF) show = true
    }
    val locked by repo.lock.locked.collectAsState()
    if (!show || locked) return // a dialog that comes now would lie above the lock
    fun done() {
        repo.settings.helperOffered = true
        show = false
    }
    AlertDialog(
        onDismissRequest = ::done,
        title = { Text("Hold messages for friends?") },
        text = { Text("$HELPER_TEXT\n\n$HOME_IP_NOTE People who have your code can also tell when it is running. You can change this in Settings.") },
        confirmButton = {
            TextButton(onClick = {
                done()
                turnOn()
            }) { Text("Turn on", color = Mesh.TealDark, fontWeight = FontWeight.SemiBold) }
        },
        dismissButton = { TextButton(onClick = ::done) { Text("Not now", color = Mesh.Muted) } },
    )
}

/** Settings → Help the network. */
@Composable
fun HelperSettings(repo: MeshRepository) {
    val context = LocalContext.current
    val role by repo.settings.nodeRole.collectAsState()
    val mobileData by repo.settings.helperMobileData.collectAsState()
    val tor by repo.settings.helperTor.collectAsState()
    val hasTor = remember { torSupported() }
    val on = role == NodeRole.HELPER
    val (turnOn, networkDialog) = rememberHelperStarter(repo)
    networkDialog()
    var node by remember { mutableStateOf<LocalNode?>(null) }
    var network by remember { mutableStateOf(PublicIpv6.current(context)) }
    if (on) {
        PollWhileVisible(periodMs = 5_000) {
            node = attempt { repo.io { localNode() } }.getOrNull()
            network = PublicIpv6.current(context)
        }
    } else {
        LaunchedEffect(Unit) { node = null }
    }
    Row(Modifier.fillMaxWidth().padding(16.dp), verticalAlignment = Alignment.CenterVertically) {
        Column(Modifier.weight(1f).padding(end = 12.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Text("Help the network", fontSize = 15.sp, fontWeight = FontWeight.SemiBold)
            Text(HELPER_TEXT, fontSize = 14.sp, color = Mesh.Muted, lineHeight = 20.sp)
        }
        Switch(
            checked = on,
            onCheckedChange = { if (it) turnOn() else repo.setHelper(false) },
            colors = SwitchDefaults.colors(checkedTrackColor = Mesh.Teal, checkedThumbColor = Color.White),
        )
    }
    if (on) {
        HorizontalDivider(color = Mesh.LineSoft)
        Row(Modifier.fillMaxWidth().padding(16.dp), verticalAlignment = Alignment.CenterVertically) {
            Column(Modifier.weight(1f).padding(end = 12.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                Text("Also use mobile data", fontSize = 15.sp, fontWeight = FontWeight.SemiBold)
                Text(
                    "Mobile networks often give the phone a public IPv6 address, so contacts can connect to it directly. " +
                        "Uses your data plan.",
                    fontSize = 13.sp, color = Mesh.Muted, lineHeight = 18.sp,
                )
            }
            Switch(
                checked = mobileData,
                onCheckedChange = { repo.setHelperMobileData(it) },
                colors = SwitchDefaults.colors(checkedTrackColor = Mesh.Teal, checkedThumbColor = Color.White),
            )
        }
        if (hasTor) {
            HorizontalDivider(color = Mesh.LineSoft)
            Row(Modifier.fillMaxWidth().padding(16.dp), verticalAlignment = Alignment.CenterVertically) {
                Column(Modifier.weight(1f).padding(end = 12.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    Text("Reachable through Tor", fontSize = 15.sp, fontWeight = FontWeight.SemiBold)
                    Text(
                        "Lets contacts, and people who write to them, leave messages here from any network. Whoever has the address " +
                            "can connect, but not read anything. Uses a little extra data while it is on the charger.",
                        fontSize = 13.sp, color = Mesh.Muted, lineHeight = 18.sp,
                    )
                }
                Switch(
                    checked = tor,
                    onCheckedChange = { repo.setHelperTor(it) },
                    colors = SwitchDefaults.colors(checkedTrackColor = Mesh.Teal, checkedThumbColor = Color.White),
                )
            }
        }
        Column(Modifier.padding(start = 16.dp, end = 16.dp, bottom = 16.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            val n = node
            Text(
                when {
                    n != null -> "Running: ${helperReach(n.info.reachability, n.tor?.state)}, ${heldFor(n.info.accounts)}."
                    mobileData -> "Waiting for the charger and a connection."
                    else -> "Waiting for the charger and Wi-Fi."
                },
                fontSize = 13.sp, color = Mesh.TealDark,
            )
            val t = n?.tor
            if (n != null && t != null) {
                torProblem(t.state)?.let { Text(it, fontSize = 12.sp, color = Mesh.AmberInk, lineHeight = 17.sp) }
                Text(
                    "Mail stored: ${sizeLabel(n.info.storageUsed.toLong())}. " +
                        "Tor data: ${sizeLabel(t.bytes.toLong())} in ${duration(n.info.uptimeSecs.toLong())}.",
                    fontSize = 12.sp, color = Mesh.Muted, lineHeight = 17.sp,
                )
            }
            if (mobileData && network.link == PublicIpv6.Link.WIFI) {
                Text(
                    "On Wi-Fi, where your router may stop contacts from connecting in. Turn Wi-Fi off to help over mobile data.",
                    fontSize = 12.sp, color = Mesh.AmberInk, lineHeight = 17.sp,
                )
                TextButton(onClick = { openWifiSettings(context) }) {
                    Text("Wi-Fi settings", color = Mesh.TealDark, fontWeight = FontWeight.SemiBold)
                }
            }
            Text(HOME_IP_NOTE, fontSize = 12.sp, color = Mesh.Muted, lineHeight = 17.sp)
        }
    }
}

// ───────────── a paired node, on the Network screen (screen 6) ─────────────

/** Live state of a node we paired, with its scope and an unpair button. */
@Composable
fun PairedNodeDialog(repo: MeshRepository, node: NodeStatus, onClose: () -> Unit) {
    val scope = rememberCoroutineScope()
    var info by remember { mutableStateOf<NodeInfo?>(null) }
    var error by remember { mutableStateOf<String?>(null) }
    var busy by remember { mutableStateOf(false) }
    var confirmUnpair by remember { mutableStateOf(false) }
    var confirmOpen by remember { mutableStateOf(false) }
    fun setScope(i: NodeInfo, open: Boolean) {
        busy = true
        scope.launch {
            runCatching { repo.io { setPairedNodeScope(node.id, if (open) NodeScope.OPEN else NodeScope.FRIENDS) } }
                .onSuccess { info = i.copy(scope = if (open) NodeScope.OPEN else NodeScope.FRIENDS) }
                .onFailure { error = it.userMessage() }
            busy = false
        }
    }
    PollWhileVisible(node.id, periodMs = 4_000) {
        attempt { repo.io { pairedNodeInfo(node.id) } }
            .onSuccess { info = it; error = null }
            .onFailure { error = it.userMessage() }
    }
    AlertDialog(
        onDismissRequest = onClose,
        title = { Text("Your node") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                val i = info
                when {
                    i != null -> {
                        InfoCard(i)
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            Column(Modifier.weight(1f)) {
                                Text("Open to anyone", fontSize = 15.sp, fontWeight = FontWeight.SemiBold)
                                Text("Off: only your contacts can use it.", fontSize = 13.sp, color = Mesh.Muted)
                            }
                            Switch(
                                checked = i.scope == NodeScope.OPEN, enabled = !busy,
                                // Opening it exposes your home address to strangers: ask first.
                                onCheckedChange = { open -> if (open) confirmOpen = true else setScope(i, false) },
                                colors = SwitchDefaults.colors(checkedTrackColor = Mesh.Teal, checkedThumbColor = Color.White),
                            )
                        }
                    }
                    error != null -> Text("Can't reach it right now: $error", fontSize = 14.sp, color = Mesh.Red)
                    else -> Text("Asking the node…", fontSize = 14.sp, color = Mesh.Muted)
                }
                if (i != null && error != null) Text(error!!, fontSize = 13.sp, color = Mesh.Red)
            }
        },
        confirmButton = { TextButton(onClick = onClose) { Text("Done", color = Mesh.TealDark) } },
        dismissButton = { TextButton(onClick = { confirmUnpair = true }) { Text("Unpair", color = Mesh.Red) } },
    )
    if (confirmOpen) {
        AlertDialog(
            onDismissRequest = { confirmOpen = false },
            title = { Text("Open your node to anyone?") },
            text = {
                Text(
                    "Anyone on the Mesh network can then keep a mailbox and relay through it, not just your contacts. " +
                        "They see your home internet address, and their mail uses its storage.",
                )
            },
            confirmButton = {
                TextButton(onClick = {
                    confirmOpen = false
                    info?.let { setScope(it, true) }
                }) { Text("Open to anyone", color = Mesh.Red) }
            },
            dismissButton = { TextButton(onClick = { confirmOpen = false }) { Text("Cancel", color = Mesh.Muted) } },
        )
    }
    if (confirmUnpair) {
        AlertDialog(
            onDismissRequest = { confirmUnpair = false },
            title = { Text("Unpair this node?") },
            text = { Text("You stop managing it and Mesh stops using it. It shows a new pairing code, so you can pair it again later.") },
            confirmButton = {
                TextButton(onClick = {
                    confirmUnpair = false
                    scope.launch {
                        // Stay open on failure, so the error is seen; it closes once unpaired.
                        runCatching { repo.io { unpairNode(node.id) } }
                            .onSuccess { repo.refresh(); onClose() }
                            .onFailure { error = it.userMessage() }
                    }
                }) { Text("Unpair", color = Mesh.Red) }
            },
            dismissButton = { TextButton(onClick = { confirmUnpair = false }) { Text("Cancel", color = Mesh.Muted) } },
        )
    }
}

/** How long the pairing code stays on screen once shown (D20). */
private const val PAIRING_SHOWN_MS = 5 * 60_000L
