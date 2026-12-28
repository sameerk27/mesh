package org.mesh.android.ui.screens

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.systemBarsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Check
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.coroutines.launch
import org.mesh.android.core.MeshRepository
import org.mesh.android.core.MeshService
import org.mesh.android.core.userMessage
import org.mesh.android.ui.components.PrimaryButton
import org.mesh.android.ui.theme.Mesh

/** Screen 1: create identity. */
@Composable
fun OnboardingScreen(repo: MeshRepository, onDone: () -> Unit, onUseAsNode: () -> Unit = {}) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var name by remember { mutableStateOf("") }
    var busy by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<String?>(null) }

    fun create() {
        if (busy || name.isBlank()) return
        busy = true
        error = null
        scope.launch {
            runCatching { repo.createIdentity(name) }
                .onSuccess {
                    MeshService.start(context)
                    onDone()
                }
                .onFailure { error = it.userMessage(); busy = false }
        }
    }

    Column(
        Modifier.fillMaxSize().systemBarsPadding().imePadding().verticalScroll(rememberScrollState())
            .padding(start = 24.dp, end = 24.dp, top = 56.dp, bottom = 32.dp),
        verticalArrangement = Arrangement.spacedBy(28.dp),
    ) {
        MeshLogo(Modifier.size(64.dp))
        Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
            Text("Messages that don't need a company in the middle.", style = MaterialTheme.typography.headlineLarge)
            Text(
                "Your identity is a key made on this phone. No phone number, no email, no account.",
                style = MaterialTheme.typography.bodyLarge, color = Mesh.Muted,
            )
        }
        Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Text("Display name (only your contacts see it)", style = MaterialTheme.typography.labelMedium, color = Mesh.Ink2)
            OutlinedTextField(
                value = name,
                onValueChange = { if (it.toByteArray().size <= 64) name = it },
                singleLine = true,
                modifier = Modifier.fillMaxWidth(),
                shape = RoundedCornerShape(12.dp),
                keyboardOptions = KeyboardOptions(capitalization = KeyboardCapitalization.Words, imeAction = ImeAction.Done),
                keyboardActions = androidx.compose.foundation.text.KeyboardActions(onDone = { create() }),
                colors = OutlinedTextFieldDefaults.colors(
                    focusedBorderColor = Mesh.Teal, unfocusedBorderColor = Mesh.Field,
                    focusedContainerColor = Mesh.Surface, unfocusedContainerColor = Mesh.Surface,
                ),
            )
        }
        Column(verticalArrangement = Arrangement.spacedBy(14.dp)) {
            listOf(
                "Messages are end-to-end encrypted, even while they wait for an offline phone.",
                "Add people by scanning their QR code, or by swapping codes in a message.",
                "Your phones talk to each other directly or through Tor, with no Mesh server in between.",
            ).forEach { Point(it) }
        }
        // Said before it matters: with no account, nobody can give a lost identity back.
        Text(
            "No account also means nobody can restore yours. If you lose this phone without a backup, your identity, " +
                "contacts and messages are gone. You can make a backup in Settings.",
            style = MaterialTheme.typography.bodySmall.copy(fontSize = 14.sp), color = Mesh.Ink2,
        )
        error?.let { Text(it, color = Mesh.Red, style = MaterialTheme.typography.bodySmall) }
        Spacer(Modifier.weight(1f))
        if (busy) {
            Box(Modifier.fillMaxWidth().padding(16.dp), contentAlignment = Alignment.Center) {
                CircularProgressIndicator(color = Mesh.Teal)
            }
        } else {
            PrimaryButton("Create my identity", ::create, enabled = name.isNotBlank())
            RestoreFromBackup(repo) {
                MeshService.start(context)
                onDone()
            }
            TextButton(onClick = onUseAsNode, modifier = Modifier.fillMaxWidth()) {
                Text("Spare phone? Use this phone as a node", color = Mesh.TealDark, fontSize = 14.sp)
            }
        }
    }
}

@Composable
private fun Point(text: String) {
    Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
        Box(Modifier.size(24.dp).background(Mesh.TealTint, CircleShape), contentAlignment = Alignment.Center) {
            Icon(Icons.Filled.Check, contentDescription = null, tint = Mesh.Teal, modifier = Modifier.size(14.dp))
        }
        Text(text, style = MaterialTheme.typography.bodySmall.copy(fontSize = 14.sp), color = Mesh.Ink2)
    }
}

/** The three-node mark from screen 1. */
@Composable
fun MeshLogo(modifier: Modifier = Modifier) {
    Canvas(modifier.semantics { contentDescription = "Mesh logo" }) {
        val s = size.minDimension / 64f
        fun p(x: Float, y: Float) = Offset(x * s, y * s)
        val stroke = Stroke(width = 3 * s, cap = StrokeCap.Round)
        listOf(p(32f, 12f), p(12f, 48f), p(52f, 48f)).forEach { drawCircle(Mesh.Teal, 6 * s, it, style = stroke) }
        drawCircle(Mesh.Teal, 4 * s, p(32f, 36f))
        listOf(
            p(29f, 17f) to p(15f, 43f), p(35f, 17f) to p(49f, 43f), p(18f, 48f) to p(46f, 48f),
            p(32f, 18f) to p(32f, 32f), p(15f, 45f) to p(29f, 38f), p(49f, 45f) to p(35f, 38f),
        ).forEach { (a, b) -> drawLine(Mesh.Teal, a, b, 3 * s, StrokeCap.Round) }
    }
}
