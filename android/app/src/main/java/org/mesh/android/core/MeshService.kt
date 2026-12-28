package org.mesh.android.core

import android.app.Notification
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ServiceInfo
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import kotlinx.coroutines.MainScope
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.launch
import org.mesh.android.MainActivity
import org.mesh.android.MeshApp
import org.mesh.android.R

/**
 * Keeps the core online (§7.5 tier 1) and tells it when the network changes
 * so the outbox retries at once (§6.4 step 4). It runs in one of two modes:
 *
 * - **Always connected** (default, screen 13): all the time, as a
 *   `specialUse` service on Android 14+ (§10.2; no 6-hour limit), restarted
 *   after a reboot by [BootReceiver], and by [WakeWorker] if Android stopped
 *   it.
 * - **App open** (when that is turned off): while the UI is visible plus a
 *   short grace period, as a `dataSync` service.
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
    private var lastNetwork: Network? = null
    private var lastAddresses: Set<java.net.InetAddress> = emptySet()

    private val callback = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(network: Network) = report(network, cm.getNetworkCapabilities(network))
        override fun onCapabilitiesChanged(network: Network, caps: NetworkCapabilities) = report(network, caps)
        override fun onLost(network: Network) = report(null, null)

        // A new address on the same network (DHCP renewal, IPv6 privacy
        // address): connections bound to the old one are dead.
        // Only a lost address matters: a new one (IPv4 arriving after IPv6,
        // a fresh privacy address) breaks nothing.
        override fun onLinkPropertiesChanged(network: Network, props: LinkProperties) {
            if (network != lastNetwork) return
            val addresses = props.linkAddresses.map { it.address }.filterNot { it.isLinkLocalAddress }.toSet()
            val lost = lastAddresses.any { it !in addresses }
            lastAddresses = addresses
            if (lost) lastKind?.let(repo::onNetworkChanged)
        }
    }

    private fun report(network: Network?, caps: NetworkCapabilities?) {
        val kind = when {
            caps == null -> NetKind.NONE
            caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) -> NetKind.WIFI
            caps.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR) -> NetKind.MOBILE
            else -> NetKind.OTHER
        }
        // Capability callbacks repeat often; only a real change is news. A new
        // default network is one even when its kind is the same (one Wi-Fi
        // to another): the default-network callback switches with onAvailable,
        // without an onLost for the old one.
        if (kind != lastKind || network != lastNetwork) {
            lastKind = kind
            if (network != lastNetwork) lastAddresses = emptySet()
            lastNetwork = network
            repo.onNetworkChanged(kind)
        }
    }

    /** Read before the repository opens, to pick the service type at once. */
    private val settings by lazy { AppSettings(this) }
    private var destroyed = false
    private val scope = MainScope()
    private val notices by lazy { getSystemService(NotificationManager::class.java) }

    /** What the notification says. */
    private var state = stateLine(null, NetKind.NONE)
    private var screenOn = false

    /** Android 14+ lets people swipe the notification away. Then it stays away until Mesh is opened. */
    private var dismissed = false

    private val watcher = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            when (intent.action) {
                Intent.ACTION_SCREEN_ON -> screenOn = true
                Intent.ACTION_SCREEN_OFF -> screenOn = false
                // Unless an update crossed the swipe and brought it back: then keep that one true.
                DISMISSED -> dismissed = notices.activeNotifications.none { it.id == NOTIFICATION_ID }
            }
            noticeChanged()
        }
    }

    /** With the screen off nobody sees the notification, so nobody has to keep it up to date. */
    private fun noticeChanged() {
        opened?.noticeVisible = screenOn && !dismissed
    }

    private fun show(line: String) {
        state = line
        if (running && !dismissed) {
            runCatching { notices.notify(NOTIFICATION_ID, notification()) }
        }
    }

    override fun onCreate() {
        super.onCreate()
        // Foreground first, without waiting for start-up: the system allows
        // only a few seconds, and onCreate runs on the main thread (R10).
        if (!promote()) {
            stopSelf()
            return
        }
        cm = getSystemService(ConnectivityManager::class.java)
        (application as MeshApp).whenStarted { r ->
            when {
                destroyed -> {}
                r == null -> stopSelf() // start-up failed; the app shows why when opened
                else -> {
                    opened = r
                    r.hold(HOLD)
                    r.notifier.connectionBack()
                    // Without a network the callback says nothing, and the
                    // repository may still know the one an earlier service had.
                    if (cm.activeNetwork == null) report(null, null)
                    cm.registerDefaultNetworkCallback(callback)
                    watch(r)
                }
            }
        }
    }

    /** Keep the notification saying what the connection really is. */
    private fun watch(r: MeshRepository) {
        val filter = IntentFilter(Intent.ACTION_SCREEN_ON).apply {
            addAction(Intent.ACTION_SCREEN_OFF)
            addAction(DISMISSED)
        }
        ContextCompat.registerReceiver(this, watcher, filter, ContextCompat.RECEIVER_NOT_EXPORTED)
        screenOn = getSystemService(PowerManager::class.java).isInteractive
        noticeChanged()
        scope.launch {
            combine(r.connection, r.net) { c, net -> stateLine(c, net) }.distinctUntilChanged().collect { show(it) }
        }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        // This shows the notification again, swiped away or not.
        dismissed = false
        noticeChanged()
        // Called again when always-on is switched: update type and notification.
        if (!promote()) {
            stopSelf()
            return START_NOT_STICKY
        }
        return if ((opened?.settings ?: settings).alwaysOn.value) START_STICKY else START_NOT_STICKY
    }

    override fun onDestroy() {
        destroyed = true
        running = false
        scope.cancel()
        // An update while Android was already stopping us is no longer the
        // service's own, and would stay behind.
        notices.cancel(NOTIFICATION_ID)
        if (opened != null) {
            runCatching { cm.unregisterNetworkCallback(callback) }
            runCatching { unregisterReceiver(watcher) }
            repo.noticeVisible = false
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

    /**
     * Become (or update) the foreground service. False if Android refused,
     * e.g. a sticky restart from the background that it no longer allows.
     */
    private fun promote(): Boolean {
        val always = (opened?.settings ?: settings).alwaysOn.value
        val type = when {
            always && Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE ->
                ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE
            else -> dataSyncType()
        }
        return runCatching { ServiceCompat.startForeground(this, NOTIFICATION_ID, notification(), type) }
            .onFailure { android.util.Log.w("MeshService", "could not start in the foreground", it) }
            .isSuccess
            .also { running = it }
    }

    private fun dataSyncType() =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC else 0

    private fun notification(): Notification {
        val open = PendingIntent.getActivity(
            this, 0, Intent(this, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE,
        )
        val swiped = PendingIntent.getBroadcast(
            this, 0, Intent(DISMISSED).setPackage(packageName), PendingIntent.FLAG_IMMUTABLE,
        )
        return NotificationCompat.Builder(this, Notifier.CONNECTION)
            .setSmallIcon(R.drawable.ic_stat_mesh)
            .setContentTitle(getString(R.string.app_name))
            .setContentText(state)
            .setContentIntent(open)
            .setDeleteIntent(swiped)
            .setOngoing(true)
            .setSilent(true)
            .build()
    }

    companion object {
        private const val NOTIFICATION_ID = 1
        private const val HOLD = "service"
        private const val DISMISSED = "org.mesh.android.CONNECTION_NOTICE_DISMISSED"

        /** Whether the service is there. A new process starts without one. */
        @Volatile var running = false
            private set

        /**
         * Start or update the service. Android 12+ allows it only from the
         * foreground, at boot, or without battery optimisation. False if it
         * refused.
         */
        fun start(context: Context): Boolean = runCatching {
            ContextCompat.startForegroundService(context, Intent(context, MeshService::class.java))
        }.isSuccess

        fun stop(context: Context) = context.stopService(Intent(context, MeshService::class.java))
    }
}

/** Restarts always-connected mode and the phone node after a reboot or an app update. */
class BootReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action != Intent.ACTION_BOOT_COMPLETED && intent.action != Intent.ACTION_MY_PACKAGE_REPLACED) return
        // Don't wait for the database on the main thread (R10): finish once
        // start-up is over. Start-up failed: nothing to restart; the app
        // shows why when opened.
        val pending = goAsync()
        val app = context.applicationContext as MeshApp
        app.whenStarted { repo ->
            try {
                if (repo != null) {
                    when (repo.settings.nodeRole.value) {
                        NodeRole.DEDICATED -> NodeService.start(app)
                        NodeRole.HELPER -> Helper.schedule(app)
                        NodeRole.OFF -> {}
                    }
                    if (repo.me.value != null && repo.settings.alwaysOn.value) MeshService.start(app)
                }
            } finally {
                pending.finish()
            }
        }
    }
}
