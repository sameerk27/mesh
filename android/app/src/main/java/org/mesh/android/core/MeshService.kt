package org.mesh.android.core

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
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
 * Keeps the core online while the app is open (BUILD_PLAN P4), and tells it
 * when the network changes so the outbox retries at once (§6.4 step 4).
 * The always-on mode (`specialUse`) and push wake-ups come in P6.
 */
class MeshService : Service() {
    private val repo get() = (application as MeshApp).repo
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
        val nm = getSystemService(NotificationManager::class.java)
        nm.createNotificationChannel(
            NotificationChannel(CHANNEL, getString(R.string.service_channel), NotificationManager.IMPORTANCE_MIN),
        )
        val type = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC else 0
        ServiceCompat.startForeground(this, NOTIFICATION_ID, notification(), type)
        repo.goOnline()
        cm = getSystemService(ConnectivityManager::class.java)
        cm.registerDefaultNetworkCallback(callback)
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int = START_NOT_STICKY

    override fun onDestroy() {
        runCatching { cm.unregisterNetworkCallback(callback) }
        repo.goOffline()
        super.onDestroy()
    }

    override fun onBind(intent: Intent?): IBinder? = null

    private fun notification(): Notification {
        val open = PendingIntent.getActivity(
            this, 0, Intent(this, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE,
        )
        return NotificationCompat.Builder(this, CHANNEL)
            .setSmallIcon(R.drawable.ic_stat_mesh)
            .setContentTitle(getString(R.string.app_name))
            .setContentText(getString(R.string.service_text))
            .setContentIntent(open)
            .setOngoing(true)
            .setSilent(true)
            .build()
    }

    companion object {
        private const val CHANNEL = "connection"
        private const val NOTIFICATION_ID = 1

        fun start(context: Context) =
            ContextCompat.startForegroundService(context, Intent(context, MeshService::class.java))

        fun stop(context: Context) = context.stopService(Intent(context, MeshService::class.java))
    }
}
