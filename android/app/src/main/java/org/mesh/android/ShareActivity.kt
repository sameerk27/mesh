package org.mesh.android

import android.app.Activity
import android.content.ComponentName
import android.content.Intent
import android.os.Bundle
import android.util.Log
import android.widget.Toast
import org.mesh.android.core.into
import org.mesh.android.core.sharedFrom

/**
 * What Android's share sheet opens. It has no screen: it checks what another
 * app hands over and passes it on to [MainActivity], in Mesh's own task
 * instead of the other app's. The user picks the chats there; nothing is
 * sent before that.
 */
class ShareActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // Another app made this intent: reading it, or passing its files on, may throw.
        val passed = runCatching {
            val shared = sharedFrom(intent, packageName) ?: return@runCatching false
            val open = Intent().setComponent(ComponentName(this, MainActivity.SHARED))
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP)
            shared.into(open)
            startActivity(open)
            true
        }.onFailure { Log.w("Mesh", "could not take what was shared", it) }.getOrDefault(false)
        if (!passed) Toast.makeText(this, "Mesh can't send that.", Toast.LENGTH_LONG).show()
        finish()
    }
}
