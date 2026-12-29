package org.mesh.android.ui.screens

import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.QrCodeScanner
import androidx.compose.material.icons.outlined.WarningAmber
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.navigation.NavHostController
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import org.mesh.android.core.MeshRepository
import org.mesh.android.core.PASTE_CODE
import org.mesh.android.core.contactCodeInPicture
import org.mesh.android.core.sendCode
import org.mesh.android.core.userMessage
import org.mesh.android.ui.Routes
import org.mesh.android.ui.attempt
import org.mesh.android.ui.components.BackButton
import org.mesh.android.ui.components.Notice
import org.mesh.android.ui.components.PrimaryButton
import org.mesh.android.ui.components.QrCode
import org.mesh.android.ui.components.SecondaryButton
import org.mesh.android.ui.rememberLoad
import org.mesh.android.ui.theme.Mesh
import org.mesh.ffi.ContactItem
import org.mesh.ffi.ContactStatus
import org.mesh.ffi.MeshException
import org.mesh.ffi.torSupported

/** Screen 4: my code, with a way into the scanner (screen 7). */
@Composable
fun AddContactScreen(repo: MeshRepository, nav: NavHostController) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    val me by repo.me.collectAsState()
    var paste by remember { mutableStateOf(false) }
    var reading by remember { mutableStateOf(false) }
    var problem by remember { mutableStateOf<String?>(null) }
    var sending by remember { mutableStateOf(false) }
    // Just added from a code that was sent to us: their number and name, and
    // whether that code let us ask them.
    var added by rememberSaveable { mutableStateOf<Triple<Long, String, Boolean>?>(null) }
    val pick = rememberLauncherForActivityResult(ActivityResultContracts.PickVisualMedia()) { uri ->
        if (uri != null) {
            reading = true
            scope.launch {
                // Unverified, like a pasted code: a picture can come from anyone.
                attempt { contactCodeInPicture(context, uri).let { code -> repo.io { addContact(code, false) } } }
                    .onSuccess { repo.refresh(); added = it.shown() }
                    .onFailure { problem = it.userMessage() }
                reading = false
            }
        }
    }
    val torDialing by repo.settings.torDialing.collectAsState()
    val hasTor = remember { torSupported() }
    val hosting = hasTor && torDialing
    // The card is made once per visit: each one carries fresh inbox IDs. And
    // again when a request came, as the code may let in no one else then.
    val waiting by rememberLoad(repo) { contacts().count { it.status == ContactStatus.REQUEST } }
    val requests = waiting?.getOrDefault(0)
    val card by produceState<Result<String>?>(null, hosting, requests) {
        if (requests == null) return@produceState
        var tries = 0
        while (true) {
            val r = runCatching { repo.io { myCard() } }
            // A new phone has its own address, and so a code, once Tor has started.
            val soon = hosting && r.exceptionOrNull() is MeshException.NoNode
            if (!soon || ++tries >= CARD_TRIES) value = r
            if (!soon) break
            delay(2_000)
        }
    }
    fun send(back: Boolean, then: () -> Unit = {}) {
        problem = null
        sending = true
        scope.launch {
            attempt { repo.sendCode(context, back) }.onSuccess { then() }.onFailure { problem = it.userMessage() }
            sending = false
        }
    }

    Column(Modifier.fillMaxSize().statusBarsPadding().navigationBarsPadding()) {
        Row(Modifier.padding(start = 4.dp, end = 8.dp, top = 8.dp), verticalAlignment = Alignment.CenterVertically) {
            BackButton("Back") { nav.popBackStack() }
            Text("Add a contact", style = MaterialTheme.typography.headlineSmall)
        }
        Column(
            Modifier.weight(1f).verticalScroll(rememberScrollState()).padding(horizontal = 20.dp, vertical = 16.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(18.dp),
        ) {
            Column(
                Modifier.clip(RoundedCornerShape(24.dp)).background(Mesh.Surface).border(1.dp, Mesh.Line, RoundedCornerShape(24.dp)).padding(20.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.spacedBy(14.dp),
            ) {
                Box(Modifier.size(232.dp), contentAlignment = Alignment.Center) {
                    val r = card
                    when {
                        r == null -> CircularProgressIndicator(color = Mesh.Teal)
                        r.isSuccess -> QrCode(r.getOrThrow(), Modifier.size(232.dp), "Your contact QR code")
                        else -> NoCard(
                            r.exceptionOrNull()!!, hasTor = hasTor, torOff = hasTor && !torDialing,
                            onScan = { nav.navigate(Routes.scan(ScanMode.CONTACT)) },
                            onSettings = { nav.navigate(Routes.SETTINGS) },
                        )
                    }
                }
                Column(horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(2.dp)) {
                    Text(me?.displayName ?: "", fontFamily = Mesh.Display, fontWeight = FontWeight.SemiBold, fontSize = 18.sp)
                    Text("ID ${me?.shortId ?: ""}", fontFamily = Mesh.Mono, fontSize = 12.sp, color = Mesh.Muted2)
                }
            }
            Text(
                "Let your friend scan this, or send them your code in a message. They send you a request, and you can chat once " +
                    "you accept it. When you are together, scan their code too: then you both know who is who.",
                textAlign = TextAlign.Center, color = Mesh.Muted, fontSize = 14.sp, lineHeight = 21.sp,
            )
            Button(
                onClick = { nav.navigate(Routes.scan(ScanMode.CONTACT)) },
                modifier = Modifier.fillMaxWidth().height(56.dp),
                shape = RoundedCornerShape(16.dp),
                colors = ButtonDefaults.buttonColors(containerColor = Mesh.Teal, contentColor = Color.White),
            ) {
                Icon(Icons.Outlined.QrCodeScanner, contentDescription = null, modifier = Modifier.size(20.dp))
                Text("  Scan their code", style = MaterialTheme.typography.labelLarge)
            }
            SecondaryButton(if (reading) "Reading the picture…" else "Scan a saved picture", enabled = !reading, onClick = {
                problem = null
                repo.lock.leavingOnPurpose()
                pick.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly))
            })
            problem?.let { Text(it, color = Mesh.Red, fontSize = 13.sp, textAlign = TextAlign.Center) }
            // Without a card (no address yet, or still loading) there is nothing to share.
            SecondaryButton("Send my code in a message", enabled = card?.isSuccess == true && !sending, onClick = { send(back = false) })
            TextButton(onClick = { paste = true }) { Text(PASTE_CODE, color = Mesh.TealDark, fontWeight = FontWeight.SemiBold) }
            Notice(Mesh.AmberBg, Mesh.AmberInk) {
                Icon(Icons.Outlined.WarningAmber, contentDescription = null, modifier = Modifier.size(18.dp))
                Text("Whoever gets your code can ask to chat with you, so send it only to your friend. Codes from text or a picture aren't verified.", fontSize = 13.sp, lineHeight = 19.sp)
            }
        }
    }

    if (paste) {
        PasteDialog(onDismiss = { paste = false }) { code, setError ->
            scope.launch {
                runCatching { repo.io { addContact(code, false) } }
                    .onSuccess { paste = false; repo.refresh(); added = it.shown() }
                    .onFailure { setError(it.userMessage()) }
            }
        }
    }

    added?.let { (id, name, asked) ->
        fun openChat() {
            added = null
            nav.navigate(Routes.chat(id)) { popUpTo(Routes.CHATS) }
        }
        if (asked) AskedDialog(name, ::openChat)
        else SendBackDialog(name, ready = card?.isSuccess == true && !sending, onSend = { send(back = true, ::openChat) }, onSkip = ::openChat)
    }
}

private fun ContactItem.shown() = Triple(id, displayName, invite != null)

/** Their code let us in with a request, so all that is left is theirs to do. */
@Composable
private fun AskedDialog(name: String, onDone: () -> Unit) {
    AlertDialog(
        onDismissRequest = onDone,
        title = { Text("$name is added") },
        text = { Text("$name gets a request from you. You can chat once they accept it, and they don't need your code.") },
        confirmButton = { TextButton(onClick = onDone) { Text("Start chatting") } },
    )
}

/** Their code can't let us in, so adding them is half of it: without our code they can't be reached, and nothing would say so. */
@Composable
private fun SendBackDialog(name: String, ready: Boolean, onSend: () -> Unit, onSkip: () -> Unit) {
    AlertDialog(
        onDismissRequest = onSkip,
        title = { Text("$name is added") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text("You can chat once $name has added you too. If they don't have your code yet, send it now.")
                if (!ready) {
                    Text("Your code isn't ready yet. Wait a moment, or send it later with + on the Chats screen.", color = Mesh.Muted, fontSize = 13.sp)
                }
            }
        },
        confirmButton = { TextButton(onClick = onSend, enabled = ready) { Text("Send my code") } },
        dismissButton = { TextButton(onClick = onSkip) { Text("They have it") } },
    )
}

/** How often to ask for a code before saying that there is none yet; it is still asked for after that. */
private const val CARD_TRIES = 6

@Composable
private fun NoCard(e: Throwable, hasTor: Boolean, torOff: Boolean, onScan: () -> Unit, onSettings: () -> Unit) {
    Column(horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(10.dp)) {
        if (e is MeshException.NoNode) {
            // P12-e: no dead end. The code appears by itself once Tor has
            // started; a friend's code can be scanned meanwhile.
            Text(
                when {
                    torOff -> "Your code needs a way to reach this phone. Turn on \u201cUse Tor when needed\u201d in Settings."
                    hasTor -> "Your code isn't ready: Tor hasn't started on this phone yet. You can scan a friend's code meanwhile."
                    else -> "Your code isn't ready yet. Scan a friend's code first."
                },
                textAlign = TextAlign.Center, color = Mesh.Ink2, fontSize = 14.sp, lineHeight = 20.sp,
            )
            if (torOff) PrimaryButton("Open Settings", onSettings, height = 44.dp)
            else PrimaryButton("Scan a friend's code", onScan, height = 44.dp)
        } else {
            Text(e.userMessage(), textAlign = TextAlign.Center, color = Mesh.Ink2, fontSize = 14.sp)
        }
    }
}

@Composable
private fun PasteDialog(onDismiss: () -> Unit, onAdd: (String, (String) -> Unit) -> Unit) {
    var text by remember { mutableStateOf("") }
    var error by remember { mutableStateOf<String?>(null) }
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text("Paste their code") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                OutlinedTextField(text, { text = it; error = null }, placeholder = { Text("Paste the whole message") }, maxLines = 4)
                error?.let { Text(it, color = Mesh.Red, fontSize = 13.sp) }
            }
        },
        confirmButton = { TextButton(onClick = { onAdd(text.trim()) { error = it } }, enabled = text.isNotBlank()) { Text("Add") } },
        dismissButton = { TextButton(onClick = onDismiss) { Text("Cancel") } },
    )
}
