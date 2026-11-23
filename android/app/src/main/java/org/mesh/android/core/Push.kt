package org.mesh.android.core

import android.content.Context
import android.content.pm.PackageManager
import android.os.Build
import android.util.Log
import org.mesh.android.MeshApp
import org.unifiedpush.android.connector.FailedReason
import org.unifiedpush.android.connector.PushService
import org.unifiedpush.android.connector.UnifiedPush
import org.unifiedpush.android.connector.data.PushEndpoint
import org.unifiedpush.android.connector.data.PushMessage

/** A UnifiedPush distributor app installed on the phone (ntfy, NextPush, …). */
data class Distributor(val packageName: String, val label: String)

/**
 * UnifiedPush wake-ups (PROTOCOL.md §7.5). The distributor app hands us an
 * endpoint URL; we give it to our mailbox nodes, and they POST an empty body
 * to it when mail arrives. No Google services are involved unless the user
 * picks a distributor that uses them.
 */
object Push {
    private const val TAG = "MeshPush"

    fun distributors(context: Context): List<Distributor> {
        val pm = context.packageManager
        return UnifiedPush.getDistributors(context).map { pkg ->
            val label = runCatching {
                val info = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                    pm.getApplicationInfo(pkg, PackageManager.ApplicationInfoFlags.of(0))
                } else {
                    @Suppress("DEPRECATION")
                    pm.getApplicationInfo(pkg, 0)
                }
                pm.getApplicationLabel(info).toString()
            }.getOrDefault(pkg)
            Distributor(pkg, label)
        }
    }

    /** The distributor we are registered with, if any. */
    fun current(context: Context): String? = UnifiedPush.getAckDistributor(context)

    /** Use `distributor` and ask it for an endpoint; the answer arrives in [PushReceiver]. */
    fun use(context: Context, distributor: String) {
        UnifiedPush.saveDistributor(context, distributor)
        register(context)
    }

    /**
     * Register again with the saved distributor. The spec asks apps to do
     * this on every start, so an endpoint that changed is picked up.
     */
    fun refresh(context: Context) {
        if (UnifiedPush.getSavedDistributor(context) != null) register(context)
    }

    /** Stop push: unregister, and tell the nodes to stop pushing. */
    fun disable(context: Context) {
        runCatching { UnifiedPush.unregister(context, INSTANCE) }
        runCatching { UnifiedPush.removeDistributor(context) }
        withRepo(context) { it.setPushEndpoint(null) }
    }

    private fun register(context: Context) {
        runCatching { UnifiedPush.register(context, INSTANCE, null, null) }
            .onFailure { Log.w(TAG, "register failed", it) }
    }

    /**
     * Run [block] once start-up is over, on the main thread but without
     * blocking it (R10). Skipped if start-up failed: push events are then
     * ignored.
     */
    internal fun withRepo(context: Context, block: (MeshRepository) -> Unit) =
        (context.applicationContext as MeshApp).whenStarted { it?.let(block) }

    private const val INSTANCE = "default"
}

/** Receives endpoints and wake-ups from the distributor app. */
class PushReceiver : PushService() {
    override fun onNewEndpoint(endpoint: PushEndpoint, instance: String) {
        Push.withRepo(this) { repo ->
            repo.settings.setPushError(null)
            repo.setPushEndpoint(endpoint.url)
        }
    }

    /** The body is empty (§7.5); its arrival is the whole message. */
    override fun onMessage(message: PushMessage, instance: String) {
        Wake.now(this)
    }

    override fun onRegistrationFailed(reason: FailedReason, instance: String) {
        val error = when (reason) {
            FailedReason.NETWORK -> "The push app could not reach its server. It will retry."
            FailedReason.ACTION_REQUIRED -> "Open your push app; it needs your attention."
            FailedReason.VAPID_REQUIRED -> "This push app needs VAPID, which Mesh nodes don't support yet. Try ntfy."
            FailedReason.INTERNAL_ERROR -> "The push app reported an internal error."
        }
        Push.withRepo(this) { repo ->
            repo.settings.setPushError(error)
            repo.setPushEndpoint(null)
        }
    }

    override fun onUnregistered(instance: String) {
        Push.withRepo(this) { it.setPushEndpoint(null) }
    }
}
