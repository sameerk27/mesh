package org.mesh.android.core

import android.annotation.SuppressLint
import android.app.Notification
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.Uri
import android.net.wifi.WifiManager
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import android.provider.Settings
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import androidx.work.Constraints
import androidx.work.CoroutineWorker
import androidx.work.ExistingWorkPolicy
import androidx.work.ForegroundInfo
import androidx.work.NetworkType
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import kotlin.coroutines.cancellation.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.mesh.android.MainActivity
import org.mesh.android.MeshApp
import org.mesh.android.R

/** What this phone does for the network (PROTOCOL.md §7.6.1). */
enum class NodeRole {
    /** A plain client. */
    OFF,
    /** Everyday phone: a mailbox for our contacts while plugged in on Wi-Fi (or mobile data, if allowed). */
    HELPER,
    /** A spare phone that is only a node, all the time. */
    DEDICATED,
}

/**
 * Keeps the node and the CPU/Wi-Fi awake while it runs. A phone on the
 * charger isn't in Doze, but the screen-off Wi-Fi power save still drops
 * inbound connections without a Wi-Fi lock.
 */
private class Locks(context: Context, tag: String) {
    private val wake = context.getSystemService(PowerManager::class.java)
        .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "mesh:$tag").apply { setReferenceCounted(false) }

    private val mode = WifiLockMode.pick(context)

    @Suppress("DEPRECATION") // HIGH_PERF is what keeps inbound sockets alive before API 29's LOW_LATENCY
    private val wifi = mode.wifiMode?.let {
        context.applicationContext.getSystemService(WifiManager::class.java)
            .createWifiLock(it, "mesh:$tag").apply { setReferenceCounted(false) }
    }

    @SuppressLint("WakelockTimeout") // released in stop(); the node runs for as long as the mode says
    fun acquire() {
        runCatching { wake.acquire() }
        runCatching { wifi?.acquire() }
        Log.i("MeshLocks", "node locks held: wake lock, Wi-Fi lock $mode")
    }

    fun release() {
        runCatching { if (wake.isHeld) wake.release() }
        runCatching { wifi?.let { if (it.isHeld) it.release() } }
    }
}

/**
 * Which Wi-Fi lock a node holds (finding A3, P11-c). The default is the
 * one each API level documents; whether it keeps inbound connections alive
 * with the screen off is what P11-c measures. Debug builds take an override
 * from `files/wifi_lock` (LOW_LATENCY, HIGH_PERF or NONE), written with
 * `adb shell run-as`, so the test needs no rebuild. Release builds ignore it.
 */
private enum class WifiLockMode(val wifiMode: Int?) {
    LOW_LATENCY(if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) WifiManager.WIFI_MODE_FULL_LOW_LATENCY else null),
    @Suppress("DEPRECATION")
    HIGH_PERF(WifiManager.WIFI_MODE_FULL_HIGH_PERF),
    NONE(null);

    companion object {
        fun pick(context: Context): WifiLockMode {
            val default = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) LOW_LATENCY else HIGH_PERF
            val debuggable = (context.applicationInfo.flags and android.content.pm.ApplicationInfo.FLAG_DEBUGGABLE) != 0
            if (!debuggable) return default
            val asked = runCatching { java.io.File(context.filesDir, "wifi_lock").readText().trim() }.getOrNull() ?: return default
            return entries.firstOrNull { it.name == asked } ?: default
        }
    }
}

private fun nodeNotification(context: Context, text: Int): Notification {
    val open = PendingIntent.getActivity(context, 0, Intent(context, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE)
    return NotificationCompat.Builder(context, Notifier.CONNECTION)
        .setSmallIcon(R.drawable.ic_stat_mesh)
        .setContentTitle(context.getString(R.string.app_name))
        .setContentText(context.getString(text))
        .setContentIntent(open)
        .setOngoing(true)
        .setSilent(true)
        .build()
}

private fun nodeServiceType(): Int = when {
    Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE -> ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE
    Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q -> ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC
    else -> 0
}

/**
 * Dedicated mode (§7.6.5): the spare phone runs its node all the time, from
 * boot, as a `specialUse` foreground service (§10.2). Nothing else runs on
 * that phone: it has no identity and no chats.
 */
class NodeService : Service() {
    /** Null only when start-up failed (R10): then the service stops at once. */
    private var opened: MeshRepository? = null
    private val repo get() = checkNotNull(opened)
    private lateinit var locks: Locks
    /** The node's start, which onDestroy waits for before stopping it. */
    private var starting: kotlinx.coroutines.Job? = null

    override fun onCreate() {
        super.onCreate()
        // A sticky restart from the background can be refused: stop rather than crash.
        val promoted = runCatching {
            ServiceCompat.startForeground(this, NOTIFICATION_ID, nodeNotification(this, R.string.node_text_dedicated), nodeServiceType())
        }.onFailure { Log.w(TAG, "could not start in the foreground", it) }.isSuccess
        if (!promoted) {
            stopSelf()
            return
        }
        // Wait for start-up without blocking the main thread (R10).
        (application as MeshApp).whenStarted { r ->
            when {
                destroyed -> {}
                r == null -> stopSelf()
                else -> {
                    opened = r
                    locks = Locks(this, "node").also { it.acquire() }
                    starting = r.scope.launch(Dispatchers.IO) {
                        runCatching { r.startNode(r.dedicatedMode(), owner = this@NodeService) }.onFailure { Log.w(TAG, "node start failed", it) }
                    }
                }
            }
        }
    }

    private var destroyed = false

    // The role is a plain preference: readable before the repository opens.
    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int =
        if ((opened?.settings ?: AppSettings(this)).nodeRole.value == NodeRole.DEDICATED) START_STICKY else START_NOT_STICKY.also { stopSelf() }

    override fun onDestroy() {
        destroyed = true
        if (opened != null) {
            locks.release()
            // After our start: a stop that ran first would find nothing of ours and
            // leave the node started a moment later running with no service.
            val start = starting
            repo.scope.launch(Dispatchers.IO) {
                start?.join()
                runCatching { repo.stopNode(owner = this@NodeService) }
            }
        }
        super.onDestroy()
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onTimeout(startId: Int, fgsType: Int) {
        // Only the dataSync fallback (Android 10-13) can time out; specialUse can't.
        stopSelf()
    }

    companion object {
        private const val TAG = "MeshNode"
        private const val NOTIFICATION_ID = 3

        fun start(context: Context) {
            runCatching { ContextCompat.startForegroundService(context, Intent(context, NodeService::class.java)) }
                .onFailure { Log.w(TAG, "cannot start the node service", it) }
        }

        fun stop(context: Context) = context.stopService(Intent(context, NodeService::class.java))
    }
}

/**
 * Helper mode (§7.6.1): the everyday phone serves our contacts only while it
 * is plugged in on unmetered Wi-Fi, or on any network if the owner allowed
 * mobile data ([AppSettings.helperMobileData]).
 *
 * "Plugged in", not "charging": many phones stop charging at a limit (80%,
 * say) while still on the charger, and Android then reports them as not
 * charging. WorkManager's charging constraint would stop the node there for
 * as long as the phone sits on its charger. So WorkManager only waits for
 * the network, and [HelperNodeWorker] checks the power itself: it runs
 * the node while the phone is plugged in, and when it isn't, comes back
 * after [RECHECK_MINUTES] (sooner if [MeshApp] sees the charger connected).
 */
object Helper {
    private const val WORK = "helper-node-v2"
    /** Older builds' work, which required "charging": drop it (KEEP would never replace it). */
    private const val LEGACY_WORK = "helper-node"
    const val RECHECK_MINUTES = 15L

    private fun conditions(context: Context) = Constraints.Builder()
        .setRequiredNetworkType(
            if (AppSettings(context).helperMobileData.value) NetworkType.CONNECTED else NetworkType.UNMETERED,
        )
        .build()

    /** Run now if nothing is queued (app start, switched on). */
    fun schedule(context: Context) {
        WorkManager.getInstance(context).cancelUniqueWork(LEGACY_WORK)
        enqueue(context, ExistingWorkPolicy.KEEP, 0)
    }

    /** Mobile data was allowed or not: queue again with the new network rule. */
    fun networkRuleChanged(context: Context) = enqueue(context, ExistingWorkPolicy.REPLACE, 0)

    /** Tor was switched on or off for the helper: run it again that way. */
    fun torChanged(context: Context) = enqueue(context, ExistingWorkPolicy.REPLACE, 0)

    /** The charger was just connected: check now, replacing a delayed recheck. */
    fun powerConnected(context: Context) = enqueue(context, ExistingWorkPolicy.REPLACE, 0)

    /** Not plugged in: look again later. */
    internal fun recheckLater(context: Context) = enqueue(context, ExistingWorkPolicy.REPLACE, RECHECK_MINUTES)

    private fun enqueue(context: Context, policy: ExistingWorkPolicy, delayMinutes: Long) {
        val req = OneTimeWorkRequestBuilder<HelperNodeWorker>()
            .setConstraints(conditions(context))
            .setInitialDelay(delayMinutes, java.util.concurrent.TimeUnit.MINUTES)
            .build()
        WorkManager.getInstance(context).enqueueUniqueWork(WORK, policy, req)
    }

    fun cancel(context: Context) {
        WorkManager.getInstance(context).cancelUniqueWork(WORK)
        WorkManager.getInstance(context).cancelUniqueWork(LEGACY_WORK)
    }

    /** On a charger (AC, USB, wireless or dock), whether or not it is charging. */
    fun pluggedIn(context: Context): Boolean {
        val battery = context.registerReceiver(null, android.content.IntentFilter(Intent.ACTION_BATTERY_CHANGED))
        return (battery?.getIntExtra(android.os.BatteryManager.EXTRA_PLUGGED, 0) ?: 0) != 0
    }
}

class HelperNodeWorker(context: Context, params: WorkerParameters) : CoroutineWorker(context, params) {
    override suspend fun doWork(): Result {
        val repo = (applicationContext as MeshApp).repoOrNull() ?: return Result.failure()
        if (repo.settings.nodeRole.value != NodeRole.HELPER) return Result.success()
        if (!Helper.pluggedIn(applicationContext)) {
            Helper.recheckLater(applicationContext)
            return Result.success()
        }
        // A long-running worker needs a foreground service. Android 12+ only
        // allows that from the background when Mesh is exempt from battery
        // optimisation; otherwise WorkManager still gives us ~10 minutes,
        // stops us, and runs us again later.
        runCatching { setForeground(getForegroundInfo()) }.onFailure { Log.i(TAG, "helper runs without a foreground service: $it") }
        val locks = Locks(applicationContext, "helper")
        locks.acquire()
        return try {
            repo.startNode(repo.helperMode(), owner = this@HelperNodeWorker)
            // Run until unplugged (losing the allowed network cancels us instead), then
            // queue the next check before stopping.
            while (Helper.pluggedIn(applicationContext)) delay(UNPLUG_POLL_MS)
            Helper.recheckLater(applicationContext)
            Result.success()
        } catch (e: CancellationException) {
            throw e // the network went: WorkManager runs us again when it is back
        } catch (e: Exception) {
            // Failing would end the unique work for good; try again later.
            Log.w(TAG, "helper node failed", e)
            Result.retry()
        } finally {
            withContext(NonCancellable) {
                locks.release()
                // Only our node: a replacement worker may have taken it over (REPLACE).
                runCatching { repo.stopNode(owner = this@HelperNodeWorker) }
            }
        }
    }

    override suspend fun getForegroundInfo(): ForegroundInfo {
        val n = nodeNotification(applicationContext, R.string.node_text_helper)
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) ForegroundInfo(NOTIFICATION_ID, n, nodeServiceType())
        else ForegroundInfo(NOTIFICATION_ID, n)
    }

    private companion object {
        const val TAG = "MeshHelper"
        const val NOTIFICATION_ID = 4
        /** How often a running helper checks it is still on the charger. */
        const val UNPLUG_POLL_MS = 30_000L
    }
}

/** Battery-optimisation exemption (§7.6.5 step 4): lets the node start from the background. */
object BatteryExemption {
    fun granted(context: Context): Boolean =
        context.getSystemService(PowerManager::class.java).isIgnoringBatteryOptimizations(context.packageName)

    @SuppressLint("BatteryLife") // a node is exactly the case this permission exists for; F-Droid build
    fun request(context: Context) {
        runCatching {
            context.startActivity(
                Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS, Uri.parse("package:${context.packageName}"))
                    .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
            )
        }.onFailure {
            runCatching {
                context.startActivity(Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
            }
        }
    }
}
