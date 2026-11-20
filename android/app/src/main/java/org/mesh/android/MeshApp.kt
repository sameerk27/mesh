package org.mesh.android

import android.app.Application
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.os.Handler
import androidx.core.content.ContextCompat
import android.os.Looper
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.ProcessLifecycleOwner
import org.mesh.android.core.MeshRepository
import org.mesh.android.core.Helper
import org.mesh.android.core.MeshService
import org.mesh.android.core.NodeRole
import org.mesh.android.core.NodeService
import org.mesh.android.core.NativeContext
import org.mesh.android.core.Notifier
import org.mesh.android.core.Push
import org.mesh.android.core.Wake

class MeshApp : Application() {
    lateinit var repo: MeshRepository
        private set

    private val handler = Handler(Looper.getMainLooper())
    private val stopLater = Runnable { if (!repo.settings.alwaysOn.value) MeshService.stop(this) }

    override fun onCreate() {
        super.onCreate()
        Notifier.createChannels(this)
        NativeContext.init(this)
        repo = MeshRepository(this)
        if (repo.me.value != null) {
            // Both survive restarts; KEEP makes these cheap no-ops after the first time.
            Wake.schedulePeriodic(this)
            Push.refresh(this)
        }
        // The phone node (§7.6): make sure its work or service is in place
        // after an update or a force stop. Both calls are cheap if it is.
        when (repo.settings.nodeRole.value) {
            NodeRole.HELPER -> Helper.schedule(this)
            NodeRole.DEDICATED -> NodeService.start(this)
            NodeRole.OFF -> {}
        }
        // A helper waiting for the charger starts as soon as it is connected
        // while the app is alive; otherwise its 15-minute recheck catches it.
        // (Only a runtime receiver can hear this broadcast on Android 8+.)
        ContextCompat.registerReceiver(
            this,
            object : BroadcastReceiver() {
                override fun onReceive(context: Context, intent: Intent) {
                    if (repo.settings.nodeRole.value == NodeRole.HELPER) Helper.powerConnected(context)
                }
            },
            IntentFilter(Intent.ACTION_POWER_CONNECTED),
            ContextCompat.RECEIVER_NOT_EXPORTED,
        )
        ProcessLifecycleOwner.get().lifecycle.addObserver(object : DefaultLifecycleObserver {
            override fun onStart(owner: LifecycleOwner) {
                repo.lock.onForeground()
                repo.uiVisible = true
                repo.notifier.clearHidden()
                handler.removeCallbacks(stopLater)
                // No identity yet: nothing to connect. Onboarding starts it.
                if (repo.me.value != null) MeshService.start(this@MeshApp)
            }

            override fun onStop(owner: LifecycleOwner) {
                repo.lock.onBackground()
                repo.uiVisible = false
                // Grace period so a quick trip to another app (share sheet,
                // camera permission) doesn't drop the connection.
                handler.postDelayed(stopLater, GRACE_MS)
            }
        })
    }

    /** Always-connected was switched on screen 13 (called from the UI). */
    fun alwaysOnChanged(on: Boolean) {
        repo.settings.setAlwaysOn(on)
        if (on || repo.uiVisible) MeshService.start(this) else MeshService.stop(this)
    }

    companion object {
        private const val GRACE_MS = 60_000L
    }
}
