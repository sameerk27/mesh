package org.mesh.android.core

import android.app.Notification
import android.content.Context
import android.content.pm.ServiceInfo
import android.os.Build
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.work.Constraints
import androidx.work.CoroutineWorker
import androidx.work.ExistingPeriodicWorkPolicy
import androidx.work.ExistingWorkPolicy
import androidx.work.ForegroundInfo
import androidx.work.NetworkType
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.OutOfQuotaPolicy
import androidx.work.PeriodicWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import java.util.concurrent.TimeUnit
import org.mesh.android.MeshApp
import org.mesh.android.R

/**
 * Background wake-ups (PROTOCOL.md §7.5 tiers 2 and 3): a push asks for an
 * expedited run now, and a periodic job checks every 15 minutes in case
 * pushes are missing. Each run connects, drains the mailboxes, lets
 * receipts go out, and disconnects unless the app is open. It also brings
 * "Always connected" back after Android stopped it.
 */
object Wake {
    private const val NOW = "wake-now"
    private const val PERIODIC = "wake-periodic"

    private val online = Constraints.Builder().setRequiredNetworkType(NetworkType.CONNECTED).build()

    /** A push arrived: check now. Runs after any wake already in progress. */
    fun now(context: Context) {
        val req = OneTimeWorkRequestBuilder<WakeWorker>()
            .setExpedited(OutOfQuotaPolicy.RUN_AS_NON_EXPEDITED_WORK_REQUEST)
            .setConstraints(online)
            .build()
        WorkManager.getInstance(context).enqueueUniqueWork(NOW, ExistingWorkPolicy.APPEND_OR_REPLACE, req)
    }

    /** The 15-minute fallback; 15 is the minimum Android allows, and Doze may stretch it. */
    fun schedulePeriodic(context: Context) {
        val req = PeriodicWorkRequestBuilder<WakeWorker>(15, TimeUnit.MINUTES).setConstraints(online).build()
        WorkManager.getInstance(context).enqueueUniquePeriodicWork(PERIODIC, ExistingPeriodicWorkPolicy.KEEP, req)
    }
}

class WakeWorker(context: Context, params: WorkerParameters) : CoroutineWorker(context, params) {
    override suspend fun doWork(): Result {
        // Start-up failed (R10): nothing to wake; don't retry in a loop.
        val repo = (applicationContext as MeshApp).repoOrNull() ?: return Result.failure()
        if (repo.me.value != null && repo.settings.alwaysOn.value && !MeshService.running && !MeshService.start(applicationContext)) {
            // From the background Android lets us only without battery
            // optimisation; otherwise the user has to open Mesh.
            repo.notifier.connectionStopped()
        }
        return runCatching { repo.wake() }
            .onFailure { Log.w("MeshWake", "wake failed", it) }
            .fold({ Result.success() }, { Result.retry() })
    }

    /** Expedited work runs as a foreground service before Android 12; this is its notification. */
    override suspend fun getForegroundInfo(): ForegroundInfo {
        val n: Notification = NotificationCompat.Builder(applicationContext, Notifier.CONNECTION)
            .setSmallIcon(R.drawable.ic_stat_mesh)
            .setContentTitle(applicationContext.getString(R.string.app_name))
            .setContentText(applicationContext.getString(R.string.wake_text))
            .setSilent(true)
            .build()
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            ForegroundInfo(WAKE_NOTIFICATION, n, ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC)
        } else {
            ForegroundInfo(WAKE_NOTIFICATION, n)
        }
    }

    private companion object {
        const val WAKE_NOTIFICATION = 2
    }
}
