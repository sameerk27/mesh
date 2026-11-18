package org.mesh.android

import android.content.Intent
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import org.mesh.android.ui.MeshNav
import org.mesh.android.ui.theme.MeshTheme

class MainActivity : ComponentActivity() {
    private val repo get() = (application as MeshApp).repo

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        if (savedInstanceState == null) openFrom(intent)
        setContent {
            MeshTheme {
                MeshNav(repo)
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        openFrom(intent)
    }

    /** A notification tap carries the chat to open. */
    private fun openFrom(intent: Intent?) {
        val contact = intent?.getLongExtra(EXTRA_CONTACT, -1L) ?: -1L
        if (contact >= 0) repo.openChatLater(contact)
    }

    companion object {
        const val EXTRA_CONTACT = "org.mesh.android.CONTACT"
    }
}
