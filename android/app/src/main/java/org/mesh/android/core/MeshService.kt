package org.mesh.android.core

import android.app.Notification
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.os.Build
import android.os.IBinder
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import org.mesh.android.MainActivity
import org.mesh.android.MeshApp
import org.mesh.android.R

/**
 * Keeps the core online (§7.5 tier 1) and tells it when the network changes
 * so the outbox retries at once (§6.4 step 4). It runs in one of two modes:
 *
 * - **App open** (default): while the UI is visible plus a short grace
 *   period, as a `dataSync` service.
 * - **Always connected** (opt-in, screen 13): all the time, as a
 *   `specialUse` service on Android 14+ (§10.2; no 6-hour limit), restarted
 *   after a reboot by [BootReceiver].
 *
 * When neither applies, push wake-ups and the 15-minute job ([Wake]) bring
 * the core online briefly instead.
 */
class MeshService : Service() {
    /** Null only when start-up failed (R10): then the service stops at once. */
    private var opened: MeshRepository? = null
    private val repo get() = checkNotNull(opened)
    private lateinit var cm: ConnectivityManager
    private var lastKind: NetKind? = null

    private val callback = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(network: Network) = report(cm.getNetworkCapabilities(network))
        override fun onCapabilitiesChanged(network: Network, caps: NetworkCapabilities) = report(caps)
        override fun onLost(network: Network) = report(null)
    }

    private fun report(caps: NetworkCapabilities?) {
        val kind = when {
            caps == null -> NetKind.NONE
            caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) -> NetKind.WIFI
            caps.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR) -> NetKind.MOBILE
            else -> NetKind.OTHER
        }
        // Capability callbacks repeat often; only a real change is news.
        if (kind != lastKind) {
            lastKind = kind
            repo.onNetworkChanged(kind)
        }
    }

    override fun onCreate() {
        super.onCreate()
        opened = (application as MeshApp).repoOrNull()
        if (opened == null) {
            // Android requires startForeground even when we stop right away.
            ServiceCompat.startForeground(this, NOTIFICATION_ID, notification(false), dataSyncType())
            stopSelf()
            return
        }
        promote()
        repo.hold(HOLD)
        cm = getSystemService(ConnectivityManager::class.java)
        cm.registerDefaultNetworkCallback(callback)
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (opened == null) return START_NOT_STICKY
        // Called again when always-on is switched: update type and notification.
        promote()
        return if (repo.settings.alwaysOn.value) START_STICKY else START_NOT_STICKY
    }

    override fun onDestroy() {
        if (opened != null) {
            runCatching { cm.unregisterNetworkCallback(callback) }
            repo.release(HOLD)
        }
        super.onDestroy()
    }

    override fun onBind(intent: Intent?): IBinder? = null

    /**
     * Android 15+: a `dataSync` service gets 6 hours a day. If it isn't
     * stopped within seconds of this call the system crashes the app.
     * Wake-ups and the next app open bring the core back.
     */
    override fun onTimeout(startId: Int, fgsType: Int) {
        stopSelf()
    }

    private fun promote() {
        val always = repo.settings.alwaysOn.value
        val type = when {
            always && Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE ->
                ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE
            else -> dataSyncType()
        }
        ServiceCompat.startForeground(this, NOTIFICATION_ID, notification(always), type)
    }

    private fun dataSyncType() =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC else 0

    private fun notification(always: Boolean): Notification {
        val open = PendingIntent.getActivity(
            this, 0, Intent(this, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE,
        )
        return NotificationCompat.Builder(this, Notifier.CONNECTION)
            .setSmallIcon(R.drawable.ic_stat_mesh)
            .setContentTitle(getString(R.string.app_name))
            .setContentText(getString(if (always) R.string.service_text_always else R.string.service_text))
            .setContentIntent(open)
            .setOngoing(true)
            .setSilent(true)
            .build()
    }

    companion object {
        private const val NOTIFICATION_ID = 1
        private const val HOLD = "service"

        /** Start or update the service. Only from the foreground or boot. */
        fun start(context: Context) {
            runCatching {
                ContextCompat.startForegroundService(context, Intent(context, MeshService::class.java))
            }
        }

        fun stop(context: Context) = context.stopService(Intent(context, MeshService::class.java))
    }
}

/** Restarts always-connected mode and the phone node after a reboot or an app update. */
class BootReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action != Intent.ACTION_BOOT_COMPLETED && intent.action != Intent.ACTION_MY_PACKAGE_REPLACED) return
        // Start-up failed: nothing to restart; the app shows why when opened.
        val repo = (context.applicationContext as MeshApp).repoOrNull() ?: return
        when (repo.settings.nodeRole.value) {
            NodeRole.DEDICATED -> NodeService.start(context)
            NodeRole.HELPER -> Helper.schedule(context)
            NodeRole.OFF -> {}
        }
        if (repo.me.value != null && repo.settings.alwaysOn.value) MeshService.start(context)
    }
}
