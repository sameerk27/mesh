package org.mesh.android.ui.screens

import android.widget.Toast
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Checkbox
import androidx.compose.material3.CheckboxDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.navigation.NavHostController
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.mesh.android.core.MediaPrep
import org.mesh.android.core.MeshRepository
import org.mesh.android.core.ToSend
import org.mesh.android.core.groupKey
import org.mesh.android.core.messagePreview
import org.mesh.android.ui.Routes
import org.mesh.android.ui.components.Avatar
import org.mesh.android.ui.components.BackButton
import org.mesh.android.ui.components.PrimaryButton
import org.mesh.android.ui.rememberLoad
import org.mesh.android.ui.theme.Mesh
import org.mesh.ffi.GroupStatus

/** A chat that something can be sent to; [key] as in [groupKey]. */
private class Target(val key: Long, val name: String, val note: String?, val lastMs: Long)

/** What is about to be sent, in a few lines. */
internal fun sharedSummary(text: String?, fileNames: List<String?>): String {
    val named = fileNames.filterNotNull()
    val files = when {
        fileNames.isEmpty() -> null
        fileNames.size == 1 -> named.firstOrNull() ?: "1 file"
        named.isEmpty() -> "${fileNames.size} files"
        else -> "${fileNames.size} files: ${named.joinToString(", ")}"
    }
    return listOfNotNull(files, text).joinToString("\n")
}

/** Pick the chats a forwarded message, or something shared from another app, goes to. */
@Composable
fun SendToScreen(repo: MeshRepository, nav: NavHostController) {
    val item = repo.toSend.collectAsState().value
    // Every way out clears it, or the next one wouldn't open this screen.
    // It is also gone if Android ended the app while this screen was open.
    LaunchedEffect(item) { if (item == null) nav.popBackStack(Routes.SEND_TO, inclusive = true) }
    BackHandler { repo.sendDone() }
    if (item == null) return

    val context = LocalContext.current
    val targets by rememberLoad(repo) {
        val people = chats().map { Target(it.contact.id, it.contact.displayName, null, it.last?.sentAtMs?.toLong() ?: 0L) }
        val groups = groups().filter { it.status == GroupStatus.JOINED }
            .map { Target(groupKey(it.id), it.name, "${it.memberCount} members", it.last?.sentAtMs?.toLong() ?: 0L) }
        (people + groups).sortedByDescending { it.lastMs }
    }
    var picked by remember(item) { mutableStateOf(emptySet<Long>()) }
    val summary by produceState("", item) {
        value = when (item) {
            is ToSend.Forward -> messagePreview(item.message)
            is ToSend.Shared -> withContext(Dispatchers.IO) { sharedSummary(item.text, item.files.map { MediaPrep.fileName(context, it) }) }
        }
    }

    Column(Modifier.fillMaxSize().statusBarsPadding().navigationBarsPadding()) {
        Row(Modifier.padding(start = 4.dp, top = 8.dp), verticalAlignment = Alignment.CenterVertically) {
            BackButton("Cancel") { repo.sendDone() }
            Text(if (item is ToSend.Forward) "Forward to" else "Send to", style = MaterialTheme.typography.headlineSmall)
        }
        Text(
            summary, fontSize = 14.sp, color = Mesh.Ink2, maxLines = 4, overflow = TextOverflow.Ellipsis,
            modifier = Modifier.padding(horizontal = 20.dp, vertical = 8.dp).fillMaxWidth().clip(RoundedCornerShape(12.dp))
                .background(Mesh.Surface).border(1.dp, Mesh.Line, RoundedCornerShape(12.dp)).padding(12.dp),
        )
        val list = targets?.getOrNull()
        if (list != null && list.isEmpty()) {
            Text(
                "No chats yet. Scan someone's QR code first.", color = Mesh.Muted, textAlign = TextAlign.Center,
                modifier = Modifier.weight(1f).fillMaxWidth().padding(32.dp),
            )
        } else {
            LazyColumn(Modifier.weight(1f)) {
                items(list.orEmpty(), key = { it.key }) { t ->
                    val on = t.key in picked
                    Row(
                        Modifier.fillMaxWidth()
                            .toggleable(on, role = Role.Checkbox) { picked = if (it) picked + t.key else picked - t.key }
                            .padding(horizontal = 20.dp, vertical = 10.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(14.dp),
                    ) {
                        Avatar(t.key, t.name, 40.dp)
                        Column(Modifier.weight(1f)) {
                            Text(t.name, fontWeight = FontWeight.SemiBold, fontSize = 16.sp, maxLines = 1, overflow = TextOverflow.Ellipsis)
                            t.note?.let { Text(it, fontSize = 12.sp, color = Mesh.Muted) }
                        }
                        Checkbox(checked = on, onCheckedChange = null, colors = CheckboxDefaults.colors(checkedColor = Mesh.Teal))
                    }
                }
            }
        }
        PrimaryButton(
            if (picked.size > 1) "Send to ${picked.size} chats" else "Send",
            enabled = picked.isNotEmpty(),
            modifier = Modifier.padding(20.dp),
            onClick = {
                repo.sendToChats(item, picked.toList())
                val only = picked.singleOrNull()
                if (only != null) {
                    nav.navigate(if (only < 0) Routes.group(-only) else Routes.chat(only)) {
                        popUpTo(Routes.SEND_TO) { inclusive = true }
                        launchSingleTop = true
                    }
                } else {
                    Toast.makeText(context, "Sending to ${picked.size} chats", Toast.LENGTH_SHORT).show()
                }
                repo.sendDone()
            },
        )
    }
}
