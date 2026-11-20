package org.mesh.android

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
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.ui.Modifier
import org.mesh.android.ui.MeshNav
import org.mesh.android.ui.screens.LockScreen
import org.mesh.android.ui.theme.MeshTheme

class MainActivity : ComponentActivity() {
    private val repo get() = (application as MeshApp).repo

    /** Android 8–9: the device's own PIN/pattern/password screen. */
    private val confirmCredential = registerForActivityResult(ActivityResultContracts.StartActivityForResult()) {
        if (it.resultCode == RESULT_OK) repo.lock.unlocked() else repo.lock.promptClosed()
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // Mesh has one light theme: keep dark bar icons even when the phone is
        // in dark mode, or the clock and battery vanish on the light screens.
        enableEdgeToEdge(
            statusBarStyle = SystemBarStyle.light(Color.TRANSPARENT, Color.TRANSPARENT),
            navigationBarStyle = SystemBarStyle.light(Color.TRANSPARENT, Color.TRANSPARENT),
        )
        if (savedInstanceState == null) openFrom(intent)
        setContent {
            MeshTheme {
                val lockOn by repo.lock.enabled.collectAsState()
                val locked by repo.lock.locked.collectAsState()
                // With the lock on, keep chats out of the recents thumbnail and screenshots.
                LaunchedEffect(lockOn) {
                    if (lockOn) window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
                    else window.clearFlags(WindowManager.LayoutParams.FLAG_SECURE)
                }
                Box(Modifier.fillMaxSize()) {
                    MeshNav(repo)
                    if (locked) LockScreen(onUnlock = ::authenticate)
                }
            }
        }
    }

    override fun onResume() {
        super.onResume()
        repo.lock.resumed()
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        openFrom(intent)
    }

    /** A notification tap carries the chat to open. */
    private fun openFrom(intent: Intent?) {
        // Contacts are positive ids, groups negative (groupKey); 0 means none.
        val contact = intent?.getLongExtra(EXTRA_CONTACT, 0L) ?: 0L
        if (contact != 0L) repo.openChatLater(contact)
    }

    /** Ask for a fingerprint, face or the device credential. */
    private fun authenticate() {
        val lock = repo.lock
        if (!lock.deviceSecure()) {
            // The screen lock was removed since: nothing left to check against.
            lock.unlocked()
            return
        }
        lock.leavingOnPurpose()
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            val b = BiometricPrompt.Builder(this).setTitle(getString(R.string.unlock_title))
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
                    override fun onAuthenticationSucceeded(result: BiometricPrompt.AuthenticationResult) = lock.unlocked()
                    override fun onAuthenticationError(errorCode: Int, errString: CharSequence) = lock.promptClosed()
                },
            )
        } else {
            val km = getSystemService(KeyguardManager::class.java)
            @Suppress("DEPRECATION")
            val intent = km.createConfirmDeviceCredentialIntent(getString(R.string.unlock_title), null)
            if (intent == null) lock.unlocked() else confirmCredential.launch(intent)
        }
    }

    companion object {
        const val EXTRA_CONTACT = "org.mesh.android.CONTACT"
    }
}
