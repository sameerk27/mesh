package org.mesh.android

import androidx.compose.ui.focus.focusProperties
import androidx.compose.foundation.focusGroup
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.semantics.clearAndSetSemantics
import android.app.KeyguardManager
import android.content.Intent
import android.graphics.Color
import android.hardware.biometrics.BiometricManager
import android.hardware.biometrics.BiometricPrompt
import android.os.Build
import android.os.Bundle
import android.os.CancellationSignal
import android.view.WindowManager
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.remember
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.ui.Modifier
import org.mesh.android.core.MeshRepository
import org.mesh.android.core.ThemeChoice
import org.mesh.android.core.ToSend
import org.mesh.android.core.sharedOut
import org.mesh.android.ui.LocalConfirmUser
import org.mesh.android.ui.MeshNav
import org.mesh.android.ui.screens.SplashScreen
import org.mesh.android.ui.screens.StartupFailedScreen
import org.mesh.android.ui.screens.LockCover
import org.mesh.android.ui.theme.MeshTheme

class MainActivity : ComponentActivity() {
    private val app get() = application as MeshApp

    /** The repository once start-up is done; the UI waits for it (R10). */
    private val repo get() = app.readyRepo()

    /** A notification tap that came before start-up finished. */
    private var pendingChat = 0L

    /** Something shared from another app that came before start-up finished. */
    private var pendingShare: ToSend? = null

    /** Android 8–9: the device's own PIN/pattern/password screen. */
    private val confirmCredential = registerForActivityResult(ActivityResultContracts.StartActivityForResult()) {
        val lock = repo?.lock ?: return@registerForActivityResult
        if (it.resultCode == RESULT_OK) lock.unlocked() else lock.promptClosed()
    }

    /** Android 8–9: the action waiting for [confirmAction]'s answer. */
    private var pendingConfirm: (() -> Unit)? = null

    /** Android 8–9: the device credential screen before a sensitive action (A10). */
    private val confirmAction = registerForActivityResult(ActivityResultContracts.StartActivityForResult()) {
        val action = pendingConfirm
        pendingConfirm = null
        repo?.lock?.promptClosed()
        if (it.resultCode == RESULT_OK) action?.invoke()
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        if (savedInstanceState == null) openFrom(intent)
        setContent {
            val theme by app.appearance.theme.collectAsState()
            val dark = when (theme) {
                ThemeChoice.SYSTEM -> isSystemInDarkTheme()
                ThemeChoice.LIGHT -> false
                ThemeChoice.DARK -> true
            }
            // The bar icons follow Mesh's theme, not the phone's, or the clock
            // and battery vanish when the two differ. At once, not in a
            // coroutine: that would undo what a dark screen below sets.
            DisposableEffect(dark) {
                val bars = if (dark) SystemBarStyle.dark(Color.TRANSPARENT) else SystemBarStyle.light(Color.TRANSPARENT, Color.TRANSPARENT)
                enableEdgeToEdge(statusBarStyle = bars, navigationBarStyle = bars)
                onDispose {}
            }
            MeshTheme(dark) {
                val startup by app.startup.collectAsState()
                when (val s = startup) {
                    Startup.Loading -> SplashScreen()
                    is Startup.Failed -> StartupFailedScreen(s.error, s.keyLost, onRetry = app::retryStartup, onErase = { app.eraseAllData() })
                    is Startup.Ready -> ReadyContent(s.repo)
                }
            }
        }
    }

    @Composable
    private fun ReadyContent(repo: MeshRepository) {
        val lockOn by repo.lock.enabled.collectAsState()
        val locked by repo.lock.locked.collectAsState()
        // With the lock on, keep chats out of the recents thumbnail and screenshots.
        LaunchedEffect(lockOn) {
            if (lockOn) window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
            else window.clearFlags(WindowManager.LayoutParams.FLAG_SECURE)
        }
        // onResume ran before start-up finished: catch up now.
        LaunchedEffect(repo) {
            repo.lock.resumed()
            if (pendingChat != 0L) {
                repo.openChatLater(pendingChat)
                pendingChat = 0L
            }
            pendingShare?.let(repo::pickChatsFor)
            pendingShare = null
        }
        // The chats stay composed under the lock (navigation state survives),
        // so hide them from TalkBack and drop the focus: a hardware keyboard
        // must not keep typing into the composer behind the lock screen.
        val focus = LocalFocusManager.current
        LaunchedEffect(locked) { if (locked) focus.clearFocus(force = true) }
        Box(Modifier.fillMaxSize()) {
            val hidden = Modifier.fillMaxSize().clearAndSetSemantics {}
                .focusProperties { onEnter = { cancelFocusChange() } }.focusGroup()
            val confirm: (String, () -> Unit) -> Unit = remember { { reason, onConfirmed -> confirmUser(reason, onConfirmed) } }
            Box(if (locked) hidden else Modifier.fillMaxSize()) {
                CompositionLocalProvider(LocalConfirmUser provides confirm) { MeshNav(repo) }
            }
            if (locked) LockCover(onUnlock = ::authenticate)
        }
    }

    override fun onResume() {
        super.onResume()
        repo?.lock?.resumed()
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        openFrom(intent)
    }

    /**
     * A notification tap carries the chat to open. Only through the
     * non-exported [OPEN_CHAT] alias (A7): MainActivity itself is exported
     * for the launcher, and another app must not open a chat (which would
     * send read receipts) by starting it with this extra. The same goes for
     * what [ShareActivity] took from another app, through [SHARED].
     */
    private fun openFrom(intent: Intent?) {
        // Reopened from the recent apps, the old intent comes again: that was dealt with.
        val again = intent != null && intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY != 0
        if (intent?.component?.className == SHARED && !again) {
            val item = sharedOut(intent) ?: return
            val r = repo
            if (r != null) r.pickChatsFor(item) else pendingShare = item
            return
        }
        if (intent?.component?.className != OPEN_CHAT) return
        // Contacts are positive ids, groups negative (groupKey); 0 means none.
        val contact = intent.getLongExtra(EXTRA_CONTACT, 0L)
        if (contact == 0L) return
        val r = repo
        if (r != null) r.openChatLater(contact) else pendingChat = contact
    }

    /** Ask for a fingerprint, face or the device credential. */
    private fun authenticate() {
        val lock = repo?.lock ?: return
        if (!lock.deviceSecure()) {
            // The screen lock was removed since: nothing left to check against.
            lock.unlocked()
            return
        }
        lock.leavingOnPurpose()
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            biometricPrompt(getString(R.string.unlock_title), null, onSuccess = lock::unlocked, onClosed = lock::promptClosed)
        } else {
            val km = getSystemService(KeyguardManager::class.java)
            @Suppress("DEPRECATION")
            val intent = km.createConfirmDeviceCredentialIntent(getString(R.string.unlock_title), null)
            if (intent == null) lock.unlocked() else confirmCredential.launch(intent)
        }
    }

    /**
     * Confirm it's the owner before a sensitive action (A10): a backup
     * export, turning the app lock off, a new network ID. Without a screen
     * lock there is nothing to check against, so the action just runs.
     */
    private fun confirmUser(reason: String, onConfirmed: () -> Unit) {
        val lock = repo?.lock ?: return
        if (!lock.deviceSecure()) {
            onConfirmed()
            return
        }
        lock.leavingOnPurpose()
        val title = getString(R.string.confirm_title)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            biometricPrompt(title, reason, onSuccess = {
                lock.promptClosed()
                onConfirmed()
            }, onClosed = lock::promptClosed)
        } else {
            val km = getSystemService(KeyguardManager::class.java)
            @Suppress("DEPRECATION")
            val intent = km.createConfirmDeviceCredentialIntent(title, reason)
            if (intent == null) {
                lock.promptClosed()
                onConfirmed()
            } else {
                pendingConfirm = onConfirmed
                confirmAction.launch(intent)
            }
        }
    }

    /** Android 10+: the system prompt, biometrics or the device credential. */
    private fun biometricPrompt(title: String, description: String?, onSuccess: () -> Unit, onClosed: () -> Unit) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return
        val b = BiometricPrompt.Builder(this).setTitle(title)
        if (description != null) b.setDescription(description)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            b.setAllowedAuthenticators(
                BiometricManager.Authenticators.BIOMETRIC_STRONG or BiometricManager.Authenticators.DEVICE_CREDENTIAL,
            )
        } else {
            @Suppress("DEPRECATION")
            b.setDeviceCredentialAllowed(true)
        }
        b.build().authenticate(
            CancellationSignal(), mainExecutor,
            object : BiometricPrompt.AuthenticationCallback() {
                override fun onAuthenticationSucceeded(result: BiometricPrompt.AuthenticationResult) = onSuccess()
                override fun onAuthenticationError(errorCode: Int, errString: CharSequence) = onClosed()
            },
        )
    }

    companion object {
        const val EXTRA_CONTACT = "org.mesh.android.CONTACT"

        /** The notification alias in the manifest (a class name, not tied to the debug package suffix). */
        const val OPEN_CHAT = "org.mesh.android.OpenChat"
        /** The alias [ShareActivity] uses. */
        const val SHARED = "org.mesh.android.Shared"
    }
}
