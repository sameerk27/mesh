package org.mesh.android.ui.screens

import android.Manifest
import android.content.Intent
import android.os.Build
import android.provider.Settings
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.NotificationsOff
import androidx.compose.material.icons.outlined.WarningAmber
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Switch
import androidx.compose.material3.SwitchDefaults
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.material3.TextButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.AlertDialog
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.compose.LifecycleResumeEffect
import androidx.navigation.NavHostController
import org.mesh.android.MeshApp
import org.mesh.android.core.Appearance
import org.mesh.android.core.BatteryExemption
import org.mesh.android.core.DATA_COST
import org.mesh.android.core.MediaPrep
import org.mesh.android.core.NodeRole
import org.mesh.android.core.ThemeChoice
import org.mesh.android.core.canSendPush
import org.mesh.android.core.userMessage
import org.mesh.android.core.MeshRepository
import org.mesh.android.core.Push
import org.mesh.android.ui.attempt
import org.mesh.android.ui.components.Avatar
import org.mesh.android.ui.components.BackButton
import org.mesh.android.ui.components.Notice
import org.mesh.android.ui.components.PrimaryButton
import org.mesh.android.ui.components.SecondaryButton
import org.mesh.android.ui.components.timeLabel
import org.mesh.android.ui.LocalConfirmUser
import org.mesh.android.ui.rememberLoad
import org.mesh.android.ui.theme.Mesh
import org.mesh.ffi.MeshClient
import org.mesh.ffi.torSupported

/**
 * Screen 13 (staying reachable: push, always connected, periodic check) and
 * screen 14 (notifications, app lock, encrypted backup).
 */
@Composable
fun SettingsScreen(repo: MeshRepository, nav: NavHostController) {
    val context = LocalContext.current
    val app = context.applicationContext as MeshApp
    val status by rememberLoad(repo) { pushStatus() }
    val pushNodes by rememberLoad(repo) { nodes().canSendPush() }
    val alwaysOn by repo.settings.alwaysOn.collectAsState()
    val hide by repo.settings.hidePreviews.collectAsState()
    val lastWake by repo.settings.lastWake.collectAsState()
    val pushError by repo.settings.pushError.collectAsState()
    val torDialing by repo.settings.torDialing.collectAsState()
    val hasTor = remember { torSupported() }

    // Distributors can be installed and permissions granted while we're away.
    var distributors by remember { mutableStateOf(Push.distributors(context)) }
    var current by remember { mutableStateOf(Push.current(context)) }
    var notifications by remember { mutableStateOf(repo.notifier.allowed()) }
    var exempt by remember { mutableStateOf(BatteryExemption.granted(context)) }
    LifecycleResumeEffect(Unit) {
        exempt = BatteryExemption.granted(context)
        distributors = Push.distributors(context)
        current = Push.current(context)
        notifications = repo.notifier.allowed()
        repo.refresh()
        onPauseOrDispose { }
    }
    val ask = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) {
        notifications = repo.notifier.allowed()
    }

    Column(Modifier.fillMaxSize().statusBarsPadding().navigationBarsPadding().verticalScroll(rememberScrollState()).padding(bottom = 24.dp)) {
        Row(Modifier.padding(start = 4.dp, top = 8.dp), verticalAlignment = Alignment.CenterVertically) {
            BackButton("Back") { nav.popBackStack() }
            Text("Settings", style = MaterialTheme.typography.headlineSmall)
        }

        // ───── Your name (R6) and photo ─────
        val me by repo.me.collectAsState()
        var renaming by remember { mutableStateOf(false) }
        Heading("YOU")
        Card {
            Row(Modifier.fillMaxWidth().padding(start = 16.dp, end = 8.dp, top = 8.dp, bottom = 8.dp), verticalAlignment = Alignment.CenterVertically) {
                Text(me?.displayName ?: "", Modifier.weight(1f), fontSize = 15.sp, fontWeight = FontWeight.SemiBold)
                TextButton(onClick = { renaming = true }, enabled = me != null) { Text("Change name") }
            }
            if (me != null) {
                HorizontalDivider(color = Mesh.LineSoft)
                MyPhoto(repo, me?.displayName ?: "")
            }
        }
        if (renaming) RenameDialog(repo, me?.displayName ?: "") { renaming = false }

        // ───── Network ID (§4.1, R6) ─────
        var rotating by remember { mutableStateOf(false) }
        Heading("NETWORK ID")
        Card {
            Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                Body(
                    "Relays and network nodes see a network ID, separate from who you are. Getting a new one stops " +
                        "them linking your past and future connections. Your contacts and groups keep working.",
                )
                SecondaryButton("Get a new network ID", { rotating = true }, enabled = me != null)
            }
        }
        if (rotating) RotateDeviceKeyDialog(repo) { rotating = false }

        // ───── Screen 13: staying reachable ─────
        Heading("STAYING REACHABLE")
        Card {
            // Only a node on a server sends push (§7.5): without one, a push app would do nothing.
            val canPush = pushNodes?.getOrNull()
            if (current != null || canPush == true) Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                Text("Push wake-ups", fontSize = 15.sp, fontWeight = FontWeight.SemiBold)
                val st = status?.getOrNull()
                val label = distributors.firstOrNull { it.packageName == current }?.label ?: current
                when {
                    current != null && canPush == false -> {
                        Body("$label is set up, but does nothing now: only a node on a server can wake this phone, and you use none.")
                        SecondaryButton("Turn off push", { Push.disable(context); current = null; repo.refresh() })
                    }
                    current != null -> {
                        val line = when {
                            st == null || st.endpoint == null -> "Waiting for $label…"
                            st.nodesPending > 0u -> "Using $label. Telling your nodes…"
                            else -> "Using $label. ${st.nodesPushing} of ${st.nodes} nodes will wake this phone."
                        }
                        Body(line)
                        if (st?.endpoint != null && st.nodesPending == 0u && st.nodesPushing == 0u && st.nodes > 0u) {
                            Warning("None of your nodes sends push wake-ups yet. Its operator can turn this on with --push. Until then Mesh checks every 15 minutes.")
                        }
                        SecondaryButton("Turn off push", { Push.disable(context); current = null; repo.refresh() })
                    }
                    distributors.isEmpty() -> Body(
                        "Install a UnifiedPush app such as ntfy to get messages within a minute while Mesh is closed. " +
                            "Your node sends it an empty nudge; no message content or names ever pass through it.",
                    )
                    else -> {
                        Body("Pick the app that wakes Mesh when mail arrives. It only learns that something arrived.")
                        distributors.forEach { d ->
                            PrimaryButton("Use ${d.label}", { Push.use(context, d.packageName); current = d.packageName }, height = 48.dp)
                        }
                    }
                }
                pushError?.let { Text(it, color = Mesh.Red, fontSize = 13.sp) }
            }
            if (current != null || canPush == true) HorizontalDivider(color = Mesh.LineSoft)
            Toggle(
                "Always connected",
                "Keeps a connection open all the time, so messages arrive instantly. " +
                    "Uses more battery and data ($DATA_COST), and shows a permanent notification. " +
                    "Without it, Mesh disconnects a minute after you leave it.",
                alwaysOn,
            ) { app.alwaysOnChanged(it) }
            if (alwaysOn && !exempt) {
                Column(Modifier.padding(start = 16.dp, end = 16.dp, bottom = 16.dp)) {
                    Notice(Mesh.AmberBg, Mesh.AmberInk) {
                        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                            Text("Android may still disconnect Mesh to save battery. Let it run in the background so it stays connected.", fontSize = 13.sp, lineHeight = 18.sp)
                            TextButton(onClick = {
                                repo.lock.leavingOnPurpose()
                                BatteryExemption.request(context)
                            }) { Text("Allow", color = Mesh.AmberInk, fontWeight = FontWeight.SemiBold) }
                        }
                    }
                }
            }
            HorizontalDivider(color = Mesh.LineSoft)
            if (hasTor) {
                Toggle(
                    "Use Tor when needed",
                    "When there is no direct way, you and your contacts reach each other through Tor, with no Mesh server in between. " +
                        "Only contacts you added can reach this phone that way. Slower, and uses extra data and battery.",
                    torDialing,
                ) { repo.setTorDialing(it) }
                HorizontalDivider(color = Mesh.LineSoft)
            }
            Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                Text("Background check", fontSize = 15.sp, fontWeight = FontWeight.SemiBold)
                Body(
                    "Every 15 minutes Mesh also connects and checks for new messages. " +
                        "Android may delay this while the phone is idle." +
                        if (lastWake > 0) " Last check: ${timeLabel(lastWake)}." else "",
                )
            }
        }

        // ───── P8: this phone as a helper node (§7.6.1) ─────
        Heading("HELP THE NETWORK")
        Card { HelperSettings(repo) }

        // ───── Screen 14: notifications ─────
        Heading("NOTIFICATIONS")
        Card {
            if (!notifications) {
                Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    Notice(Mesh.AmberBg, Mesh.AmberInk) {
                        Icon(Icons.Outlined.NotificationsOff, contentDescription = null)
                        Text("Notifications are off, so new messages arrive silently.", fontSize = 14.sp)
                    }
                    PrimaryButton("Allow notifications", {
                        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU && !repo.settings.askedNotifications) {
                            repo.settings.askedNotifications = true
                            ask.launch(Manifest.permission.POST_NOTIFICATIONS)
                        } else {
                            repo.lock.leavingOnPurpose()
                            context.startActivity(
                                Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS)
                                    .putExtra(Settings.EXTRA_APP_PACKAGE, context.packageName),
                            )
                        }
                    }, height = 48.dp)
                }
                HorizontalDivider(color = Mesh.LineSoft)
            }
            Toggle(
                "Hide message previews",
                "Notifications say only how many messages arrived, without names or text. " +
                    "With previews on, the lock screen still hides them until you unlock.",
                hide,
            ) {
                repo.settings.setHidePreviews(it)
                if (it) repo.notifier.hideShown()
            }
        }

        Heading("APPEARANCE")
        Card { ThemeSettings(app.appearance) }

        // ───── Screen 14: privacy and backup (P7) ─────
        Heading("PRIVACY")
        Card {
            MessagePrivacy(repo)
            HorizontalDivider(color = Mesh.LineSoft)
            AppLockSettings(repo)
        }
        Heading("BACKUP")
        Card {
            BackupSettings(repo)
            HorizontalDivider(color = Mesh.LineSoft)
            AutoBackupSettings(repo)
        }

        var erasing by remember { mutableStateOf(false) }
        Heading("START OVER")
        Card {
            Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                Body("Deletes your identity, contacts, chats and settings from this phone. To keep them, make a backup first.")
                SecondaryButton("Erase everything", { erasing = true }, danger = true)
            }
        }
        if (erasing) EraseDialog(repo, app) { erasing = false }
    }
}

/** The backup part of [SettingsScreen] by itself: where the reminder on Chats leads. */
@Composable
fun BackupScreen(repo: MeshRepository, nav: NavHostController) {
    Column(Modifier.fillMaxSize().statusBarsPadding().navigationBarsPadding().verticalScroll(rememberScrollState()).padding(bottom = 24.dp)) {
        Row(Modifier.padding(start = 4.dp, top = 8.dp, bottom = 12.dp), verticalAlignment = Alignment.CenterVertically) {
            BackButton("Back") { nav.popBackStack() }
            Text("Backup", style = MaterialTheme.typography.headlineSmall)
        }
        Card {
            BackupSettings(repo)
            HorizontalDivider(color = Mesh.LineSoft)
            AutoBackupSettings(repo)
        }
    }
}

@Composable
private fun ThemeSettings(appearance: Appearance) {
    val now by appearance.theme.collectAsState()
    Column(Modifier.padding(vertical = 6.dp)) {
        ThemeChoice.entries.forEach { t ->
            Row(
                Modifier.fillMaxWidth().selectable(selected = t == now, role = Role.RadioButton) { appearance.choose(t) }
                    .padding(horizontal = 16.dp, vertical = 10.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                RadioButton(selected = t == now, onClick = null)
                Text(
                    when (t) {
                        ThemeChoice.SYSTEM -> "Like the phone"
                        ThemeChoice.LIGHT -> "Light"
                        ThemeChoice.DARK -> "Dark"
                    },
                    fontSize = 15.sp,
                )
            }
        }
    }
}

/** The photo people see next to our name. */
@Composable
private fun MyPhoto(repo: MeshRepository, name: String) {
    val context = LocalContext.current.applicationContext
    val has = 0L in repo.photos.collectAsState().value
    var working by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<String?>(null) }
    fun change(photo: suspend () -> ByteArray?) {
        working = true
        error = null
        // The app's scope: leaving the settings right away mustn't lose it.
        repo.scope.launch(Dispatchers.Main.immediate) {
            attempt { repo.changePhoto(photo()) }.onFailure { error = it.userMessage() }
            working = false
        }
    }
    val pick = rememberLauncherForActivityResult(ActivityResultContracts.PickVisualMedia()) { uri ->
        if (uri != null) change { MediaPrep.profilePhoto(context, uri) }
    }
    Column(Modifier.padding(start = 16.dp, end = 8.dp, top = 12.dp, bottom = 12.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Avatar(0L, name, 56.dp)
            Column(Modifier.weight(1f)) {
                Row {
                    TextButton(enabled = !working, onClick = {
                        repo.lock.leavingOnPurpose()
                        pick.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly))
                    }) { Text(if (working) "Saving…" else if (has) "Change photo" else "Add a photo") }
                    if (has) TextButton(enabled = !working, onClick = { change { null } }) { Text("Remove", color = Mesh.Red) }
                }
            }
        }
        Body("Only your contacts get it, encrypted like a message. People you share a group with but haven't added see your first letter.")
        error?.let { Text(it, color = Mesh.Red, fontSize = 13.sp) }
    }
}

/** What people learn while you read and write. Kept in the core, and in backups. */
@Composable
private fun MessagePrivacy(repo: MeshRepository) {
    val scope = rememberCoroutineScope()
    val read by rememberLoad(repo) { readReceipts() }
    val typing by rememberLoad(repo) { typingNotices() }
    var error by remember { mutableStateOf<String?>(null) }
    fun change(set: suspend MeshClient.() -> Unit) {
        scope.launch { runCatching { repo.io(set) }.onSuccess { error = null }.onFailure { error = it.userMessage() }; repo.refresh() }
    }
    Toggle(
        "Read receipts",
        "People can see when you've read their messages, in chats and groups. They always see that a message arrived. Turn it off and you don't see when they read yours either.",
        read?.getOrNull() ?: true,
    ) { on -> change { setReadReceipts(on) } }
    HorizontalDivider(color = Mesh.LineSoft)
    Toggle(
        "Typing indicator",
        "While you're connected, a contact can see that you're typing, and you see when they are. Turn it off and neither shows. Never in groups.",
        typing?.getOrNull() ?: true,
    ) { on -> change { setTypingNotices(on) } }
    error?.let { Text(it, color = Mesh.Red, fontSize = 13.sp, modifier = Modifier.padding(horizontal = 16.dp, vertical = 8.dp)) }
}

/** Rotate the device key after a confirmation; networking reconnects. */
@Composable
private fun RotateDeviceKeyDialog(repo: MeshRepository, onDone: () -> Unit) {
    var error by remember { mutableStateOf<String?>(null) }
    var working by remember { mutableStateOf(false) }
    val scope = rememberCoroutineScope()
    val confirm = LocalConfirmUser.current
    AlertDialog(
        onDismissRequest = { if (!working) onDone() },
        title = { Text("Get a new network ID?") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text("Mesh reconnects with the new ID. Messages may take a little longer until your contacts' apps hear about it.")
                error?.let { Text(it, fontSize = 13.sp, color = Mesh.Red) }
            }
        },
        confirmButton = {
            TextButton(
                enabled = !working,
                onClick = {
                    // A new ID changes how contacts reach us: confirm it's the owner (A10).
                    confirm("Get a new network ID") {
                        working = true
                        scope.launch {
                            runCatching { repo.rotateDeviceKey() }
                                .onSuccess { onDone() }
                                .onFailure {
                                    error = it.userMessage()
                                    working = false
                                }
                        }
                    }
                },
            ) { Text(if (working) "Reconnecting…" else "Get new ID") }
        },
        dismissButton = { TextButton(onClick = onDone, enabled = !working) { Text("Cancel") } },
    )
}

/** Erase Mesh on this phone, after a warning and a check that it's the owner. */
@Composable
private fun EraseDialog(repo: MeshRepository, app: MeshApp, onDone: () -> Unit) {
    var error by remember { mutableStateOf<String?>(null) }
    val role by repo.settings.nodeRole.collectAsState()
    val confirm = LocalConfirmUser.current
    AlertDialog(
        onDismissRequest = onDone,
        title = { Text("Erase everything?") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text("Your identity, contacts, chats and settings are deleted from this phone, and Mesh closes. This can't be undone.")
                Text("Your contacts aren't told, and can't reach you any more. They keep their copies of your chats.")
                if (role != NodeRole.OFF) Text("This phone also holds messages for other people. Those are deleted too.")
                Text("Backup files you saved stay where they are. With the passphrase, one of them brings you back.")
                error?.let { Text(it, fontSize = 13.sp, color = Mesh.Red) }
            }
        },
        confirmButton = {
            TextButton(onClick = {
                confirm("Erase everything in Mesh") {
                    // Ends the process if it works.
                    if (!app.eraseAllData()) error = "Android didn't allow it. You can also clear Mesh's storage in the phone's settings."
                }
            }) { Text("Erase", color = Mesh.Red) }
        },
        dismissButton = { TextButton(onClick = onDone) { Text("Cancel") } },
    )
}

/** Change our display name; contacts and groups see it with our card. */
@Composable
private fun RenameDialog(repo: MeshRepository, current: String, onDone: () -> Unit) {
    var name by remember { mutableStateOf(current) }
    var error by remember { mutableStateOf<String?>(null) }
    var saving by remember { mutableStateOf(false) }
    val scope = rememberCoroutineScope()
    AlertDialog(
        onDismissRequest = onDone,
        title = { Text("Your name") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                OutlinedTextField(value = name, onValueChange = { name = it.take(64) }, singleLine = true)
                Text("Your contacts and groups see the new name.", fontSize = 13.sp, color = Mesh.Ink2)
                error?.let { Text(it, fontSize = 13.sp, color = Mesh.Red) }
            }
        },
        confirmButton = {
            TextButton(
                enabled = !saving && name.isNotBlank() && name.trim() != current,
                onClick = {
                    saving = true
                    scope.launch {
                        runCatching { repo.setDisplayName(name) }
                            .onSuccess { onDone() }
                            .onFailure {
                                error = it.message ?: "Couldn't change your name"
                                saving = false
                            }
                    }
                },
            ) { Text("Save") }
        },
        dismissButton = { TextButton(onClick = onDone) { Text("Cancel") } },
    )
}

@Composable
private fun Heading(text: String) {
    Text(
        text, fontSize = 13.sp, fontWeight = FontWeight.SemiBold, color = Mesh.Muted, letterSpacing = 0.6.sp,
        modifier = Modifier.padding(start = 20.dp, top = 20.dp, bottom = 8.dp),
    )
}

@Composable
private fun Card(content: @Composable ColumnScope.() -> Unit) {
    Column(
        Modifier.padding(horizontal = 16.dp).fillMaxWidth().clip(RoundedCornerShape(16.dp)).background(Mesh.Surface)
            .border(1.dp, Mesh.Line, RoundedCornerShape(16.dp)),
        content = content,
    )
}

@Composable
private fun Body(text: String) {
    Text(text, fontSize = 14.sp, color = Mesh.Muted, lineHeight = 20.sp)
}

@Composable
private fun Warning(text: String) {
    Notice(Mesh.AmberBg, Mesh.AmberInk) {
        Icon(Icons.Outlined.WarningAmber, contentDescription = null)
        Text(text, fontSize = 13.sp, lineHeight = 18.sp)
    }
}

@Composable
private fun Toggle(title: String, body: String, checked: Boolean, onChange: (Boolean) -> Unit) {
    Row(Modifier.fillMaxWidth().padding(16.dp), verticalAlignment = Alignment.CenterVertically) {
        Column(Modifier.weight(1f).padding(end = 12.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Text(title, fontSize = 15.sp, fontWeight = FontWeight.SemiBold)
            Body(body)
        }
        Switch(
            checked = checked, onCheckedChange = onChange,
            colors = SwitchDefaults.colors(checkedTrackColor = Mesh.Teal, checkedThumbColor = Color.White),
        )
    }
}
