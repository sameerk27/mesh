package org.mesh.android.ui.screens

import android.Manifest
import android.content.pm.PackageManager
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.camera.core.Camera
import androidx.camera.core.CameraSelector
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.ImageProxy
import androidx.camera.core.Preview
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.camera.view.PreviewView
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.outlined.FlashlightOff
import androidx.compose.material.icons.outlined.FlashlightOn
import androidx.compose.material.icons.outlined.PhotoLibrary
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.content.ContextCompat
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.navigation.NavHostController
import com.google.zxing.BarcodeFormat
import com.google.zxing.BinaryBitmap
import com.google.zxing.DecodeHintType
import com.google.zxing.MultiFormatReader
import com.google.zxing.NotFoundException
import com.google.zxing.PlanarYUVLuminanceSource
import com.google.zxing.common.HybridBinarizer
import java.util.concurrent.Executors
import kotlinx.coroutines.launch
import org.mesh.android.core.MeshRepository
import org.mesh.android.core.contactCodeInPicture
import org.mesh.android.core.sendCode
import org.mesh.android.core.userMessage
import org.mesh.android.ui.Routes
import org.mesh.android.ui.attempt
import org.mesh.android.ui.components.Avatar
import org.mesh.android.ui.components.DarkSystemBars
import org.mesh.android.ui.components.PrimaryButton
import org.mesh.android.ui.components.SecondaryButton
import org.mesh.android.ui.components.bottomBarPadding
import org.mesh.android.ui.components.topBarPadding
import org.mesh.android.ui.theme.Mesh
import org.mesh.ffi.ContactItem

/** What a scan is for. */
enum class ScanMode {
    /** Add a new contact (screen 7). */
    CONTACT,
    /** Verify an existing contact: their code must match (screen 5). */
    VERIFY,
    /** A community node's MESHNODE1 code, or a spare phone's MESHNODE2 pairing code (screen 6). */
    NODE,
}

/** What accepting a contact's offer to hold our messages means (P13-d). */
internal fun holdOfferText(name: String): String =
    "$name can hold messages for you while this phone is off. Their device can't read them, " +
        "but it may see your internet address. You can stop this on their contact info."

private sealed interface ScanResult {
    /**
     * [offers]: addresses of nodes their card offers that we don't use yet (P12-c).
     * [fromAfar]: from a saved picture, or the user said that it wasn't in person.
     */
    data class Added(
        val contact: ContactItem,
        val offers: List<String> = emptyList(),
        val offerNote: String? = null,
        val fromAfar: Boolean = false,
    ) : ScanResult
    data class Verified(val contact: ContactItem) : ScanResult
    data class NodeAdded(val count: Int) : ScanResult
    data object NodePaired : ScanResult
    data class Failed(val message: String) : ScanResult
}

/** Screen 7: camera scanner with the result sheet. */
@Composable
fun ScanScreen(repo: MeshRepository, nav: NavHostController, mode: ScanMode, contactId: Long) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var granted by remember {
        mutableStateOf(ContextCompat.checkSelfPermission(context, Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED)
    }
    val ask = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted = it }
    LaunchedEffect(Unit) { if (!granted) ask.launch(Manifest.permission.CAMERA) }
    var torch by remember { mutableStateOf(false) }
    var busy by remember { mutableStateOf(false) }
    var result by remember { mutableStateOf<ScanResult?>(null) }

    DarkSystemBars()

    fun isPairing(code: String) = code.startsWith("MESHNODE2:")
    fun isNode(code: String) = code.startsWith("MESHNODE1:") || code.startsWith("/ip")
    fun isContact(code: String) = code.startsWith("MESH1:")

    fun use(fromPicture: Boolean, read: suspend () -> String) {
        busy = true
        scope.launch {
            // Only act on the kind of code this scan is for: a node code read
            // while adding a contact must not add or pair a node unasked.
            result = runCatching {
                val code = read()
                when (mode) {
                    ScanMode.NODE -> when {
                        isPairing(code) -> repo.io { pairNode(code) }.let { ScanResult.NodePaired }
                        isNode(code) -> ScanResult.NodeAdded(repo.io { addNode(code) }.size)
                        else -> ScanResult.Failed("That is a contact's code. To add them, scan it from Add contact.")
                    }
                    ScanMode.VERIFY -> when {
                        !isContact(code) -> ScanResult.Failed("That is a node code, not a contact's code.")
                        // Compared first: a different person's code is never added.
                        repo.io { verifyContactCode(contactId, code) } -> ScanResult.Verified(repo.io { contact(contactId) })
                        else -> ScanResult.Failed("That code belongs to someone else, not this contact. Nothing was changed.")
                    }
                    ScanMode.CONTACT -> when {
                        // Added unverified: a QR code can be photographed and sent on, so
                        // the sheet asks whether this was in person (A6, D15).
                        isContact(code) -> repo.io { addContact(code, false) }.let { c ->
                            val offers = repo.io { offeredNodes(c.id) }.filter { it.nodeId == null }.map { it.addr }
                            ScanResult.Added(c, offers, fromAfar = fromPicture)
                        }
                        else -> ScanResult.Failed("That is a node code. To add a node, scan it from Network.")
                    }
                }
            }.getOrElse { ScanResult.Failed(it.userMessage()) }
            repo.refresh()
            busy = false
        }
    }

    // Every frame with a code lands here; while a result is showing (even a
    // failure) wait for the user. "Scan again" clears it and the next frame
    // reads the same code afresh.
    fun handle(code: String) {
        if (busy || result != null) return
        if (!isNode(code) && !isPairing(code) && !isContact(code)) return // someone else's QR code: keep looking
        use(fromPicture = false) { code }
    }

    val pick = rememberLauncherForActivityResult(ActivityResultContracts.PickVisualMedia()) { uri ->
        if (uri != null) {
            use(fromPicture = true) { contactCodeInPicture(context, uri) }
        } else {
            busy = false
        }
    }

    Box(Modifier.fillMaxSize().background(Mesh.ScanBg)) {
        Column(Modifier.fillMaxSize()) {
            Row(Modifier.topBarPadding().padding(start = 4.dp, end = 8.dp, top = 8.dp, bottom = 8.dp), verticalAlignment = Alignment.CenterVertically) {
                IconButton(onClick = { nav.popBackStack() }) { Icon(Icons.Filled.Close, contentDescription = "Close scanner", tint = Color.White) }
                Text(
                    when (mode) {
                        ScanMode.NODE -> "Scan a node code"
                        ScanMode.VERIFY -> "Scan their code to verify"
                        ScanMode.CONTACT -> "Scan their code"
                    },
                    color = Color.White, fontFamily = Mesh.Display, fontWeight = FontWeight.SemiBold, fontSize = 20.sp, modifier = Modifier.weight(1f),
                )
                // Only for adding: verifying has to happen in person, from their screen.
                if (mode == ScanMode.CONTACT) {
                    IconButton(enabled = !busy && result == null, onClick = {
                        busy = true // the camera may keep running behind the picker
                        repo.lock.leavingOnPurpose()
                        pick.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly))
                    }) {
                        Icon(Icons.Outlined.PhotoLibrary, contentDescription = "Scan a saved picture", tint = Color.White)
                    }
                }
                IconButton(onClick = { torch = !torch }) {
                    Icon(
                        if (torch) Icons.Outlined.FlashlightOff else Icons.Outlined.FlashlightOn,
                        contentDescription = if (torch) "Turn off torch" else "Turn on torch", tint = Color.White,
                    )
                }
            }
            Box(Modifier.weight(1f).fillMaxWidth(), contentAlignment = Alignment.Center) {
                if (granted) CameraPreview(torch, ::handle) else {
                    Text(
                        "Mesh needs the camera to read QR codes. Nothing is recorded or sent anywhere.",
                        color = Color(0xFF9AA3A8), textAlign = TextAlign.Center, modifier = Modifier.padding(32.dp),
                    )
                }
                Viewfinder(Modifier.size(248.dp))
                if (busy) CircularProgressIndicator(color = Mesh.ScanAccent)
            }
            result?.let { r ->
                ResultSheet(
                    r, mode, nav,
                    onRetry = { result = null },
                    onInPerson = { c ->
                        scope.launch {
                            result = runCatching {
                                repo.io { setVerified(c.id, true) }
                                // From the sheet as it is now: the offer may have been taken meanwhile.
                                val shown = result as? ScanResult.Added
                                ScanResult.Added(repo.io { contact(c.id) }, shown?.offers.orEmpty(), shown?.offerNote)
                            }.getOrElse { ScanResult.Failed(it.userMessage()) }
                            repo.refresh()
                        }
                    },
                    onFromAfar = { (result as? ScanResult.Added)?.let { result = it.copy(fromAfar = true) } },
                    onSendCode = { c ->
                        if (!busy) {
                            busy = true
                            scope.launch {
                                attempt { repo.sendCode(context, back = true) }
                                    .onSuccess { nav.navigate(Routes.chat(c.id)) { popUpTo(Routes.CHATS) } }
                                    .onFailure { e -> (result as? ScanResult.Added)?.let { result = it.copy(offerNote = e.userMessage()) } }
                                busy = false
                            }
                        }
                    },
                    onUseOffer = { added ->
                        if (!busy) {
                            busy = true
                            scope.launch {
                                val done = runCatching { added.offers.forEach { addr -> repo.io { useOfferedNode(added.contact.id, addr) } } }
                                (result as? ScanResult.Added)?.let { now ->
                                    result = done.fold(
                                        { now.copy(offers = emptyList(), offerNote = "Done. Messages can now wait with ${now.contact.displayName}.") },
                                        { now.copy(offerNote = it.userMessage()) },
                                    )
                                }
                                repo.refresh()
                                busy = false
                            }
                        }
                    },
                )
            }
        }
    }
}

@Composable
private fun ResultSheet(
    r: ScanResult,
    mode: ScanMode,
    nav: NavHostController,
    onRetry: () -> Unit,
    onInPerson: (ContactItem) -> Unit,
    onFromAfar: () -> Unit,
    onSendCode: (ContactItem) -> Unit,
    onUseOffer: (ScanResult.Added) -> Unit,
) {
    Column(
        Modifier.fillMaxWidth().clip(RoundedCornerShape(topStart = 24.dp, topEnd = 24.dp)).background(Mesh.Surface)
            .bottomBarPadding().padding(start = 20.dp, end = 20.dp, top = 20.dp, bottom = 16.dp),
        verticalArrangement = Arrangement.spacedBy(16.dp),
    ) {
        when (r) {
            is ScanResult.Added, is ScanResult.Verified -> {
                val c = if (r is ScanResult.Added) r.contact else (r as ScanResult.Verified).contact
                val fromAfar = r is ScanResult.Added && r.fromAfar
                // Their code let us ask them, so they needn't have ours.
                val asked = c.invite != null
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                    Avatar(c.id, c.displayName)
                    Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                        Text(c.displayName, fontWeight = FontWeight.SemiBold, fontSize = 17.sp, color = Mesh.Ink)
                        Text("ID ${c.shortId}", fontFamily = Mesh.Mono, fontSize = 12.sp, color = Mesh.Muted)
                    }
                    Text(
                        "Code read", color = Mesh.TealDark, fontWeight = FontWeight.SemiBold, fontSize = 12.sp,
                        modifier = Modifier.clip(RoundedCornerShape(8.dp)).background(Mesh.TealTint).padding(horizontal = 8.dp, vertical = 4.dp),
                    )
                }
                Text(
                    when {
                        r is ScanResult.Verified -> "Codes match. ${c.displayName} is now marked as verified."
                        c.verified && asked -> "${c.displayName} is marked as verified and gets a request from you. You can chat once " +
                            "they accept it. If they scan your code too, you are verified on their phone as well."
                        c.verified -> "${c.displayName} is marked as verified. Show them your code next so they can add you too."
                        fromAfar -> (if (asked) "${c.displayName} gets a request from you. You can chat once they accept it.\n\n"
                        else "You can chat once ${c.displayName} has added you too. If they don't have your code yet, send it now.\n\n") +
                            "They aren't verified: a code that was sent on doesn't prove who made it. " +
                            "When you meet, open Safety number in their contact info and scan the code on their phone."
                        else -> "Did you scan this from ${c.displayName}'s phone, in person? A code someone sent you as a photo " +
                            "or screenshot doesn't prove who made it."
                    },
                    fontSize = 14.sp, lineHeight = 21.sp, color = Mesh.Ink2,
                )
                if (r is ScanResult.Added && r.offers.isNotEmpty()) {
                    Text(
                        holdOfferText(c.displayName),
                        fontSize = 13.sp, lineHeight = 19.sp, color = Mesh.Ink2,
                    )
                    SecondaryButton("Let ${c.displayName} hold messages", { onUseOffer(r) })
                }
                (r as? ScanResult.Added)?.offerNote?.let { Text(it, fontSize = 13.sp, lineHeight = 19.sp, color = Mesh.TealDark) }
                if (r is ScanResult.Added && !c.verified && !fromAfar) {
                    Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                        SecondaryButton("Yes, in person", { onInPerson(c) }, Modifier.weight(1f))
                        SecondaryButton("No, leave unverified", onFromAfar, Modifier.weight(1f))
                    }
                } else Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                    if (mode == ScanMode.VERIFY) {
                        PrimaryButton("Done", { nav.popBackStack() }, Modifier.weight(1f), height = 52.dp)
                    } else {
                        val chat = { nav.navigate(Routes.chat(c.id)) { popUpTo(Routes.CHATS) } }
                        if (fromAfar && asked) PrimaryButton("Start chatting", chat, Modifier.weight(1f), height = 52.dp)
                        // They need our code as well, so that comes first.
                        else SecondaryButton("Start chatting", chat, Modifier.weight(1f))
                        if (fromAfar && asked) Unit
                        else if (fromAfar) PrimaryButton("Send my code", { onSendCode(c) }, Modifier.weight(1f), height = 52.dp)
                        else PrimaryButton("Show my code", { nav.navigate(Routes.ADD) { popUpTo(Routes.CHATS) } }, Modifier.weight(1f), height = 52.dp)
                    }
                }
            }
            is ScanResult.NodeAdded -> {
                Text(
                    if (r.count == 0) "You already have this node." else "Node added. Mesh is reconnecting through it.",
                    fontSize = 15.sp, color = Mesh.Ink,
                )
                PrimaryButton("Done", { nav.popBackStack() }, height = 52.dp)
            }
            ScanResult.NodePaired -> {
                Text(
                    "Paired. The spare phone now holds mail for you and your contacts, and shows under Network.",
                    fontSize = 15.sp, color = Mesh.Ink,
                )
                PrimaryButton("Done", { nav.popBackStack() }, height = 52.dp)
            }
            is ScanResult.Failed -> {
                Text(r.message, fontSize = 15.sp, color = Mesh.Red)
                SecondaryButton("Scan again", onRetry)
            }
        }
    }
}

@Composable
private fun Viewfinder(modifier: Modifier) {
    Canvas(modifier) {
        val len = 44.dp.toPx()
        val w = 4.dp.toPx()
        val (x0, y0, x1, y1) = listOf(0f, 0f, size.width, size.height)
        fun l(a: Offset, b: Offset) = drawLine(Mesh.ScanAccent, a, b, w, StrokeCap.Round)
        l(Offset(x0, y0), Offset(x0 + len, y0)); l(Offset(x0, y0), Offset(x0, y0 + len))
        l(Offset(x1, y0), Offset(x1 - len, y0)); l(Offset(x1, y0), Offset(x1, y0 + len))
        l(Offset(x0, y1), Offset(x0 + len, y1)); l(Offset(x0, y1), Offset(x0, y1 - len))
        l(Offset(x1, y1), Offset(x1 - len, y1)); l(Offset(x1, y1), Offset(x1, y1 - len))
    }
}

@Composable
private fun CameraPreview(torch: Boolean, onCode: (String) -> Unit) {
    val context = LocalContext.current
    val owner = LocalLifecycleOwner.current
    val latest by rememberUpdatedState(onCode)
    val view = remember { PreviewView(context) }
    var camera by remember { mutableStateOf<Camera?>(null) }

    DisposableEffect(owner) {
        val executor = Executors.newSingleThreadExecutor()
        val main = ContextCompat.getMainExecutor(context)
        val future = ProcessCameraProvider.getInstance(context)
        future.addListener({
            val provider = future.get()
            val preview = Preview.Builder().build().also { it.setSurfaceProvider(view.surfaceProvider) }
            val analysis = ImageAnalysis.Builder()
                .setBackpressureStrategy(ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST)
                .build()
                .also { it.setAnalyzer(executor, QrAnalyzer { text -> main.execute { latest(text) } }) }
            provider.unbindAll()
            camera = runCatching {
                provider.bindToLifecycle(owner, CameraSelector.DEFAULT_BACK_CAMERA, preview, analysis)
            }.getOrNull()
        }, main)
        onDispose {
            runCatching { future.get().unbindAll() }
            executor.shutdown()
        }
    }
    LaunchedEffect(torch, camera) { camera?.cameraControl?.enableTorch(torch) }
    AndroidView({ view }, Modifier.fillMaxSize())
}

/** Decodes QR codes from the camera's luminance plane with ZXing. */
private class QrAnalyzer(private val onText: (String) -> Unit) : ImageAnalysis.Analyzer {
    private val reader = MultiFormatReader().apply {
        setHints(mapOf(DecodeHintType.POSSIBLE_FORMATS to listOf(BarcodeFormat.QR_CODE), DecodeHintType.TRY_HARDER to true))
    }
    override fun analyze(image: ImageProxy) {
        try {
            val plane = image.planes[0]
            val buf = plane.buffer
            val data = ByteArray(buf.remaining()).also { buf.get(it) }
            val source = PlanarYUVLuminanceSource(data, plane.rowStride, image.height, 0, 0, image.width, image.height, false)
            // No de-duplication here: the screen ignores codes while it is
            // busy or showing a result, so "Scan again" can read the same code.
            onText(reader.decodeWithState(BinaryBitmap(HybridBinarizer(source))).text)
        } catch (_: NotFoundException) {
            // No code in this frame.
        } catch (_: Exception) {
            // Checksum/format errors on partial codes: try the next frame.
        } finally {
            reader.reset()
            image.close()
        }
    }
}
