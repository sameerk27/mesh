package org.mesh.android.ui.screens

import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.systemBarsPadding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.Lock
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Checkbox
import androidx.compose.material3.CheckboxDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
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
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale
import kotlinx.coroutines.launch
import androidx.compose.runtime.saveable.rememberSaveable
import org.mesh.android.ui.LocalConfirmUser
import org.mesh.android.core.AppLock
import org.mesh.android.core.MeshRepository
import org.mesh.android.core.userMessage
import org.mesh.android.ui.components.PrimaryButton
import org.mesh.android.ui.components.SecondaryButton
import org.mesh.android.ui.theme.Mesh

/** Covers the app until the user unlocks (P7, screen 14). */
@Composable
fun LockScreen(onUnlock: () -> Unit) {
    // Ask once on appearing; the button asks again after a cancel.
    LaunchedEffect(Unit) { onUnlock() }
    BackHandler { /* stay locked */ }
    Box(
        Modifier.fillMaxSize().background(Mesh.Ground)
            // Swallow touches meant for the screens underneath.
            .clickable(interactionSource = remember { MutableInteractionSource() }, indication = null) {}
            .systemBarsPadding().padding(32.dp),
        contentAlignment = Alignment.Center,
    ) {
        Column(horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(16.dp)) {
            MeshLogo(Modifier.size(64.dp))
            Icon(Icons.Outlined.Lock, contentDescription = null, tint = Mesh.Ink2)
            Text("Mesh is locked", style = MaterialTheme.typography.headlineSmall)
            PrimaryButton("Unlock", onUnlock, height = 52.dp)
        }
    }
}

/** Screen 14, app lock part. Lives in a settings card. */
@Composable
fun AppLockSettings(repo: MeshRepository) {
    val on by repo.lock.enabled.collectAsState()
    val timeout by repo.lock.timeout.collectAsState()
    val confirm = LocalConfirmUser.current
    var note by remember { mutableStateOf<String?>(null) }
    Row(Modifier.fillMaxWidth().padding(16.dp), verticalAlignment = Alignment.CenterVertically) {
        Column(Modifier.weight(1f).padding(end = 12.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Text("App lock", fontSize = 15.sp, fontWeight = FontWeight.SemiBold)
            Muted(
                "Ask for your fingerprint, face or screen lock to open Mesh. Also hides chats from the recent apps view " +
                    "and blocks screenshots. Messages keep arriving while Mesh is locked.",
            )
            note?.let { Text(it, color = Mesh.Red, fontSize = 13.sp) }
        }
        Switch(
            checked = on,
            onCheckedChange = {
                if (it && !repo.lock.deviceSecure()) {
                    note = "Set a screen lock (PIN, pattern or password) in Android settings first."
                } else if (!it) {
                    // Whoever holds the unlocked phone mustn't switch the lock off unasked (A10).
                    note = null
                    confirm("Turn off app lock") { repo.lock.setEnabled(false) }
                } else {
                    note = null
                    repo.lock.setEnabled(true)
                }
            },
            colors = SwitchDefaults.colors(checkedTrackColor = Mesh.Teal, checkedThumbColor = Color.White),
        )
    }
    if (on) {
        HorizontalDivider(color = Mesh.LineSoft)
        var open by remember { mutableStateOf(false) }
        Box {
            Row(
                Modifier.fillMaxWidth().clickable { open = true }.padding(horizontal = 16.dp, vertical = 14.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text("Lock", fontSize = 15.sp, modifier = Modifier.weight(1f))
                Text(AppLock.Timeout.of(timeout).label, fontSize = 15.sp, fontWeight = FontWeight.SemiBold, color = Mesh.TealDark)
            }
            DropdownMenu(expanded = open, onDismissRequest = { open = false }) {
                AppLock.Timeout.entries.forEach { t ->
                    DropdownMenuItem(text = { Text(t.label) }, onClick = { open = false; repo.lock.setTimeout(t.ms) })
                }
            }
        }
    }
}

/** Screen 14, backup part: export an encrypted backup to a file the user picks. */
@Composable
fun BackupSettings(repo: MeshRepository) {
    var asking by remember { mutableStateOf(false) }
    val confirm = LocalConfirmUser.current
    // Owned by the repository: the backup outlives a recreated screen.
    val backup by repo.backup.collectAsState()
    val busy = backup.busy
    var message by remember { mutableStateOf<Pair<String, Boolean>?>(null) }
    LaunchedEffect(backup.result) {
        backup.result?.let { message = it; repo.backupResultShown() }
    }
    // The file was picked but the passphrase is gone (Android ended the app
    // while the picker was open): ask for it again, then write to this file.
    // Only the file is saved across that, never the passphrase.
    var orphan by rememberSaveable { mutableStateOf<android.net.Uri?>(null) }

    fun export(uri: android.net.Uri, pass: String, media: Boolean) {
        message = null
        repo.exportBackupInBackground(uri, pass, media)
    }

    val create = rememberLauncherForActivityResult(ActivityResultContracts.CreateDocument("application/octet-stream")) { uri ->
        // Held by the repository, not this screen: the activity may be
        // recreated (rotation, dark mode) while the picker is open.
        val pending = repo.takePendingBackup()
        if (uri == null) return@rememberLauncherForActivityResult
        if (pending == null) {
            orphan = uri
            message = "Enter the passphrase again to finish the backup." to false
            return@rememberLauncherForActivityResult
        }
        export(uri, pending.first, pending.second)
    }

    Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
        Text("Encrypted backup", fontSize = 15.sp, fontWeight = FontWeight.SemiBold)
        Muted(
            "Saves your identity, contacts and messages to one file, locked with a passphrase you choose. " +
                "Use it to move to a new phone. Restore it once, on a fresh install, before chatting there.",
        )
        message?.let { (text, isError) -> Text(text, color = if (isError) Mesh.Red else Mesh.TealDark, fontSize = 13.sp) }
        if (busy) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                CircularProgressIndicator(color = Mesh.Teal, modifier = Modifier.size(20.dp), strokeWidth = 2.dp)
                Muted("Encrypting…")
            }
        } else {
            // A backup holds the identity and every message: confirm it's the owner (A10).
            SecondaryButton("Create backup", { confirm("Create a backup of your identity and messages") { asking = true } })
        }
    }
    if (asking) {
        PassphraseDialog(
            title = "Backup passphrase",
            confirm = true,
            offerMedia = true,
            onDismiss = { asking = false },
            onDone = { pass, media ->
                asking = false
                repo.holdPendingBackup(pass, media)
                repo.lock.leavingOnPurpose()
                val day = SimpleDateFormat("yyyy-MM-dd", Locale.US).format(Date())
                create.launch("mesh-backup-$day.meshbackup")
            },
        )
    }
    orphan?.let { uri ->
        PassphraseDialog(
            title = "Backup passphrase",
            confirm = true,
            offerMedia = true,
            onDismiss = { orphan = null; message = null },
            onDone = { pass, media ->
                orphan = null
                export(uri, pass, media)
            },
        )
    }
}

/** Screen 1: "Restore from backup". */
@Composable
fun RestoreFromBackup(repo: MeshRepository, onRestored: () -> Unit) {
    val scope = rememberCoroutineScope()
    var file by remember { mutableStateOf<android.net.Uri?>(null) }
    var busy by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<String?>(null) }
    val open = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        if (uri != null) {
            error = null
            file = uri
        }
    }
    when {
        busy -> Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            CircularProgressIndicator(color = Mesh.Teal, modifier = Modifier.size(20.dp), strokeWidth = 2.dp)
            Muted("Restoring…")
        }
        else -> SecondaryButton("Restore from backup", {
            repo.lock.leavingOnPurpose()
            open.launch(arrayOf("*/*"))
        })
    }
    error?.let { Text(it, color = Mesh.Red, style = MaterialTheme.typography.bodySmall) }
    file?.let { uri ->
        PassphraseDialog(
            title = "Enter the backup passphrase",
            confirm = false,
            offerMedia = false,
            onDismiss = { file = null },
            onDone = { pass, _ ->
                file = null
                busy = true
                scope.launch {
                    runCatching { repo.restoreBackup(uri, pass) }
                        .onSuccess { onRestored() }
                        .onFailure { error = it.userMessage(); busy = false }
                }
            },
        )
    }
}

private const val MIN_PASSPHRASE = 12

@Composable
private fun PassphraseDialog(
    title: String,
    confirm: Boolean,
    offerMedia: Boolean,
    onDismiss: () -> Unit,
    onDone: (String, Boolean) -> Unit,
) {
    var pass by remember { mutableStateOf("") }
    var again by remember { mutableStateOf("") }
    var media by remember { mutableStateOf(false) }
    val problem = when {
        !confirm -> if (pass.isEmpty()) "" else null
        pass.length < MIN_PASSPHRASE -> "Use at least $MIN_PASSPHRASE characters. A few unrelated words work well."
        again != pass -> "The two passphrases don't match."
        else -> null
    }
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text(title) },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                if (confirm) {
                    Muted("There is no way to recover a forgotten passphrase.")
                }
                PassField(pass, { pass = it }, "Passphrase")
                if (confirm) PassField(again, { again = it }, "Passphrase again")
                if (confirm && problem != null && pass.isNotEmpty()) Text(problem, color = Mesh.Muted, fontSize = 13.sp)
                if (offerMedia) {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Checkbox(media, { media = it }, colors = CheckboxDefaults.colors(checkedColor = Mesh.Teal))
                        Text("Include photos and videos (larger file)", fontSize = 14.sp)
                    }
                }
            }
        },
        confirmButton = {
            TextButton(onClick = { onDone(pass, media) }, enabled = problem == null) { Text("Continue", color = Mesh.TealDark) }
        },
        dismissButton = { TextButton(onClick = onDismiss) { Text("Cancel", color = Mesh.Muted) } },
    )
}

@Composable
private fun PassField(value: String, onChange: (String) -> Unit, label: String) {
    OutlinedTextField(
        value = value, onValueChange = onChange, label = { Text(label) }, singleLine = true,
        visualTransformation = PasswordVisualTransformation(),
        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password),
        modifier = Modifier.fillMaxWidth(), shape = RoundedCornerShape(12.dp),
        colors = OutlinedTextFieldDefaults.colors(
            focusedBorderColor = Mesh.Teal, unfocusedBorderColor = Mesh.Field,
            focusedContainerColor = Mesh.Surface, unfocusedContainerColor = Mesh.Surface,
        ),
    )
}

@Composable
private fun Muted(text: String) {
    Text(text, fontSize = 14.sp, color = Mesh.Muted, lineHeight = 20.sp)
}
