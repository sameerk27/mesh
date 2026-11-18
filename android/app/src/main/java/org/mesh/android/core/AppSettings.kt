package org.mesh.android.core

import android.content.Context
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/**
 * App settings for wake-up and notifications (screens 13 and 14). Plain
 * preferences: none of this is secret. The push endpoint itself lives in
 * the encrypted core store, since it identifies this phone to the nodes.
 */
class AppSettings(context: Context) {
    private val prefs = context.getSharedPreferences("settings", Context.MODE_PRIVATE)

    private val _alwaysOn = MutableStateFlow(prefs.getBoolean(ALWAYS_ON, false))
    /** Keep the connection open all the time (`specialUse` service, §10.2). */
    val alwaysOn: StateFlow<Boolean> = _alwaysOn.asStateFlow()

    private val _hidePreviews = MutableStateFlow(prefs.getBoolean(HIDE_PREVIEWS, false))
    /** Notifications say only "New message", without sender or text. */
    val hidePreviews: StateFlow<Boolean> = _hidePreviews.asStateFlow()

    private val _lastWake = MutableStateFlow(prefs.getLong(LAST_WAKE, 0L))
    /** When a push or the periodic job last checked the mailboxes. */
    val lastWake: StateFlow<Long> = _lastWake.asStateFlow()

    private val _pushError = MutableStateFlow(prefs.getString(PUSH_ERROR, null))
    /** Why the distributor refused us, until the next successful registration. */
    val pushError: StateFlow<String?> = _pushError.asStateFlow()

    fun setAlwaysOn(on: Boolean) {
        prefs.edit().putBoolean(ALWAYS_ON, on).apply()
        _alwaysOn.value = on
    }

    fun setHidePreviews(hide: Boolean) {
        prefs.edit().putBoolean(HIDE_PREVIEWS, hide).apply()
        _hidePreviews.value = hide
    }

    fun setLastWake(ms: Long) {
        prefs.edit().putLong(LAST_WAKE, ms).apply()
        _lastWake.value = ms
    }

    /** Whether we already asked for the notification permission (API 33+). */
    var askedNotifications: Boolean
        get() = prefs.getBoolean(ASKED_NOTIFICATIONS, false)
        set(v) = prefs.edit().putBoolean(ASKED_NOTIFICATIONS, v).apply()

    fun setPushError(error: String?) {
        prefs.edit().putString(PUSH_ERROR, error).apply()
        _pushError.value = error
    }

    private companion object {
        const val ALWAYS_ON = "always_on"
        const val HIDE_PREVIEWS = "hide_previews"
        const val LAST_WAKE = "last_wake"
        const val PUSH_ERROR = "push_error"
        const val ASKED_NOTIFICATIONS = "asked_notifications"
    }
}
