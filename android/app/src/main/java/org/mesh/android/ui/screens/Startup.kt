package org.mesh.android.ui.screens

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.systemBarsPadding
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import org.mesh.android.ui.components.PrimaryButton
import org.mesh.android.ui.theme.Mesh

/** While the database opens off the main thread (R10). */
@Composable
fun SplashScreen() {
    Box(Modifier.fillMaxSize().background(Mesh.Ground), contentAlignment = Alignment.Center) {
        Column(horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(24.dp)) {
            MeshLogo(Modifier.size(64.dp))
            CircularProgressIndicator(Modifier.size(24.dp), color = Mesh.Ink2, strokeWidth = 2.dp)
        }
    }
}

/**
 * Mesh could not open its data (R10): the wrapped database key is gone or
 * damaged, or the database is. Before, the app crashed on every launch.
 * The only way forward on this phone is to erase and start again, then
 * restore a backup from onboarding, so that is offered, behind a warning.
 */
@Composable
fun StartupFailedScreen(error: Throwable, onErase: () -> Unit) {
    var confirming by remember { mutableStateOf(false) }
    Box(Modifier.fillMaxSize().background(Mesh.Ground).systemBarsPadding().padding(32.dp), contentAlignment = Alignment.Center) {
        Column(horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(16.dp)) {
            MeshLogo(Modifier.size(64.dp))
            Text("Mesh can't open its data", style = MaterialTheme.typography.headlineSmall, textAlign = TextAlign.Center)
            Text(
                "The key that protects your messages on this phone is missing or damaged, so Mesh can't read them. " +
                    "This can happen after restoring the phone from a backup or changing its security settings.",
                fontSize = 15.sp, color = Mesh.Ink2, textAlign = TextAlign.Center,
            )
            Text(
                "If you have a Mesh backup file, you can erase Mesh and restore it during setup. " +
                    "Without a backup, erasing loses your chats and contacts on this phone.",
                fontSize = 15.sp, color = Mesh.Ink2, textAlign = TextAlign.Center,
            )
            Text(
                error.message ?: error.javaClass.simpleName,
                fontSize = 12.sp, color = Mesh.Ink2, textAlign = TextAlign.Center,
            )
            PrimaryButton("Erase Mesh and start again", { confirming = true }, height = 52.dp)
        }
    }
    if (confirming) {
        AlertDialog(
            onDismissRequest = { confirming = false },
            title = { Text("Erase everything?") },
            text = { Text("All Mesh chats, contacts and settings on this phone are deleted. This can't be undone.") },
            confirmButton = { TextButton(onClick = onErase) { Text("Erase", color = Mesh.Red) } },
            dismissButton = { TextButton(onClick = { confirming = false }) { Text("Cancel") } },
        )
    }
}
