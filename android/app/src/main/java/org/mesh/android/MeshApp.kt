package org.mesh.android

import android.app.ActivityManager
import android.app.Application
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.os.Handler
import androidx.core.content.ContextCompat
import android.os.Looper
import android.util.Log
import java.util.concurrent.CountDownLatch
import kotlin.concurrent.thread
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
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

/** Where start-up is (R10): the repository opens off the main thread. */
sealed interface Startup {
    data object Loading : Startup
    data class Ready(val repo: MeshRepository) : Startup
    /** The database or its key could not be opened; the UI offers a reset. */
    data class Failed(val error: Throwable) : Startup
}

class MeshApp : Application() {
    private val _startup = MutableStateFlow<Startup>(Startup.Loading)
    /** Loading until the repository is open; the UI shows a splash meanwhile. */
    val startup: StateFlow<Startup> = _startup.asStateFlow()
    private val opened = CountDownLatch(1)

    /**
     * The repository, waiting for start-up if it is still running. Throws if
     * start-up failed; background components use [repoOrNull] instead.
     */
    val repo: MeshRepository
        get() = repoOrNull() ?: throw IllegalStateException("Mesh failed to start", (startup.value as? Startup.Failed)?.error)

    /** The repository once open (waiting for start-up), or null if it failed. */
    fun repoOrNull(): MeshRepository? {
        opened.await()
        return (startup.value as? Startup.Ready)?.repo
    }

    /** The repository if it is already open; never waits. */
    fun readyRepo(): MeshRepository? = (startup.value as? Startup.Ready)?.repo

    /**
     * Run [block] on the main thread once start-up is over, with the
     * repository (null if start-up failed). For services and receivers,
     * which run on the main thread and must not wait on [repoOrNull]:
     * opening the database can take seconds (R10).
     */
    fun whenStarted(block: (MeshRepository?) -> Unit) {
        if (startup.value !is Startup.Loading) {
            block(readyRepo())
            return
        }
        thread(name = "mesh-wait") {
            opened.await()
            handler.post { block(readyRepo()) }
        }
    }

    private val handler = Handler(Looper.getMainLooper())
    private val stopLater = Runnable { readyRepo()?.let { if (!it.settings.alwaysOn.value) MeshService.stop(this) } }

    override fun onCreate() {
        super.onCreate()
        Notifier.createChannels(this)
        NativeContext.init(this)
        // Unwrapping the key, opening SQLCipher and migrating can take a
        // while, and must never crash the process on every launch: do it
        // off the main thread and report the outcome (R10).
        thread(name = "mesh-start") {
            val result = runCatching { MeshRepository(this) }
            _startup.value = result.fold({ Startup.Ready(it) }, {
                Log.e(TAG, "Mesh could not open its data", it)
                Startup.Failed(it)
            })
            opened.countDown()
            result.getOrNull()?.let { repo -> handler.post { started(repo) } }
        }
    }

    /** On the main thread, once the repository is open. */
    private fun started(repo: MeshRepository) {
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
        // Added once the repository is open; if the UI is already showing,
        // the observer gets onStart straight away.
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

    /**
     * Erase everything Mesh keeps on this phone and end the process (the
     * recovery screen's last resort, after confirmation). The next start is
     * a fresh install: onboarding, where a backup can be restored.
     */
    fun eraseAllData() {
        getSystemService(ActivityManager::class.java).clearApplicationUserData()
    }

    /** Always-connected was switched on screen 13 (called from the UI). */
    fun alwaysOnChanged(on: Boolean) {
        repo.settings.setAlwaysOn(on)
        if (on || repo.uiVisible) MeshService.start(this) else MeshService.stop(this)
    }

    companion object {
        private const val GRACE_MS = 60_000L
        private const val TAG = "MeshApp"
    }
}
