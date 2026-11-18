package org.mesh.android

import android.app.Application
import android.os.Handler
import android.os.Looper
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.ProcessLifecycleOwner
import org.mesh.android.core.MeshRepository
import org.mesh.android.core.MeshService

class MeshApp : Application() {
    lateinit var repo: MeshRepository
        private set

    private val handler = Handler(Looper.getMainLooper())
    private val stopLater = Runnable { MeshService.stop(this) }

    override fun onCreate() {
        super.onCreate()
        repo = MeshRepository(this)
        ProcessLifecycleOwner.get().lifecycle.addObserver(object : DefaultLifecycleObserver {
            override fun onStart(owner: LifecycleOwner) {
                handler.removeCallbacks(stopLater)
                // No identity yet: nothing to connect. Onboarding starts it.
                if (repo.me.value != null) MeshService.start(this@MeshApp)
            }

            override fun onStop(owner: LifecycleOwner) {
                // Grace period so a quick trip to another app (share sheet,
                // camera permission) doesn't drop the connection.
                handler.postDelayed(stopLater, GRACE_MS)
            }
        })
    }

    companion object {
        private const val GRACE_MS = 60_000L
    }
}
