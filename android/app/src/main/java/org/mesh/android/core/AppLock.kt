package org.mesh.android.core

import android.app.KeyguardManager
import android.content.Context
import android.content.SharedPreferences
import android.os.SystemClock
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/**
 * App lock (P7, screen 14): after Mesh has been in the background for the
 * chosen time, the UI is covered until the user unlocks with a fingerprint,
 * face or the device PIN, pattern or password.
 *
 * It locks the *screens*, not the database. Background wake-ups (§7.5) must
 * still decrypt and store messages while the phone sits in a pocket, so the
 * database key stays usable without the user (it is still bound to this
 * device's Keystore, PROTOCOL.md §9). Notifications follow the
 * hidden-preview setting; the lock does not change them.
 */
class AppLock internal constructor(
    private val prefs: SharedPreferences,
    /** Monotonic milliseconds (`SystemClock.elapsedRealtime`); a parameter so tests can move time. */
    private val now: () -> Long,
    /** The device has a PIN, pattern or password, so the lock can work. */
    val deviceSecure: () -> Boolean,
) {
    constructor(context: Context) : this(
        context.applicationContext.getSharedPreferences("lock", Context.MODE_PRIVATE),
        SystemClock::elapsedRealtime,
        { (context.applicationContext.getSystemService(Context.KEYGUARD_SERVICE) as KeyguardManager).isDeviceSecure },
    )

    private val _enabled = MutableStateFlow(prefs.getBoolean(ENABLED, false))
    val enabled: StateFlow<Boolean> = _enabled.asStateFlow()

    private val _timeout = MutableStateFlow(prefs.getLong(TIMEOUT, Timeout.ONE_MINUTE.ms))
    /** How long Mesh may be in the background before it locks. */
    val timeout: StateFlow<Long> = _timeout.asStateFlow()

    // Locked from the start when the lock is on: a cold start is a fresh open.
    private val _locked = MutableStateFlow(_enabled.value)
    val locked: StateFlow<Boolean> = _locked.asStateFlow()

    private var backgroundAt = 0L

    /**
     * Set while Mesh itself sends the user to another screen it expects back
     * from (the unlock prompt, a file picker). Leaving for those doesn't count.
     */
    @Volatile private var away = false

    fun setEnabled(on: Boolean) {
        if (on && !deviceSecure()) return
        prefs.edit().putBoolean(ENABLED, on).apply()
        _enabled.value = on
        if (!on) _locked.value = false
    }

    fun setTimeout(ms: Long) {
        prefs.edit().putLong(TIMEOUT, ms).apply()
        _timeout.value = ms
    }

    /** Called before Mesh opens a picker or prompt it will come back from. */
    fun leavingOnPurpose() {
        away = true
    }

    /** The whole app went to the background. Always timed, even on purpose. */
    fun onBackground() {
        backgroundAt = now()
    }

    /**
     * The app is visible again: lock if it was away long enough. A trip Mesh
     * started on purpose (a picker, the share sheet) is excused only for
     * [AWAY_GRACE_MS]: the user may go on to another app from there and
     * leave the phone, and that must not skip the lock for good.
     */
    fun onForeground() {
        val excused = away
        away = false
        val at = backgroundAt
        backgroundAt = 0L
        if (!_enabled.value || at <= 0) return
        val limit = if (excused) maxOf(_timeout.value, AWAY_GRACE_MS) else _timeout.value
        if (now() - at >= limit) _locked.value = true
    }

    /**
     * The activity is in front again. A trip marked with [leavingOnPurpose]
     * that never sent Mesh to the background (a translucent chooser or
     * dialog) must not excuse the next real departure.
     */
    fun resumed() {
        away = false
    }

    fun unlocked() {
        away = false
        _locked.value = false
    }

    /** The prompt closed without unlocking. */
    fun promptClosed() {
        away = false
    }

    /** Choices on screen 14. */
    enum class Timeout(val ms: Long, val label: String) {
        IMMEDIATELY(0L, "Immediately"),
        ONE_MINUTE(60_000L, "After 1 minute"),
        FIVE_MINUTES(5 * 60_000L, "After 5 minutes"),
        THIRTY_MINUTES(30 * 60_000L, "After 30 minutes"),
        ;

        companion object {
            fun of(ms: Long) = entries.firstOrNull { it.ms == ms } ?: ONE_MINUTE
        }
    }

    private companion object {
        const val ENABLED = "enabled"
        const val TIMEOUT = "timeout_ms"

        /** Long enough to pick a file or save a backup; short enough to matter. */
        const val AWAY_GRACE_MS = 2 * 60_000L
    }
}
