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

    private val _alwaysOn = MutableStateFlow(prefs.getBoolean(ALWAYS_ON, true))
    /**
     * Keep the connection open all the time (`specialUse` service, §10.2).
     * On unless the owner turns it off: with no server in between, a phone
     * that isn't connected gets no messages.
     */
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

    private val _nodeRole = MutableStateFlow(
        runCatching { NodeRole.valueOf(prefs.getString(NODE_ROLE, null) ?: "OFF") }.getOrDefault(NodeRole.OFF),
    )
    /** Whether this phone runs a node, and how (§7.6.1). */
    val nodeRole: StateFlow<NodeRole> = _nodeRole.asStateFlow()

    fun setNodeRole(role: NodeRole) {
        prefs.edit().putString(NODE_ROLE, role.name).apply()
        _nodeRole.value = role
    }

    /** Storage a dedicated node offers others, in MiB (§7.6.2: 4 GiB by default). */
    var dedicatedStorageMib: Long
        get() = prefs.getLong(DEDICATED_STORAGE, 4096L)
        set(v) = prefs.edit().putLong(DEDICATED_STORAGE, v).apply()

    private val _helperMobileData = MutableStateFlow(prefs.getBoolean(HELPER_MOBILE_DATA, false))
    /**
     * The helper may also run on mobile data, not only unmetered Wi-Fi. Off
     * unless the owner agrees: it spends their data plan, but on many mobile
     * networks it is the only way the phone gets a public IPv6 address.
     */
    val helperMobileData: StateFlow<Boolean> = _helperMobileData.asStateFlow()

    fun setHelperMobileData(on: Boolean) {
        prefs.edit().putBoolean(HELPER_MOBILE_DATA, on).apply()
        _helperMobileData.value = on
    }

    private val _helperTor = MutableStateFlow(prefs.getBoolean(HELPER_TOR, false))
    /**
     * The helper can also be reached through Tor (docs/TOR_PLAN.md). Off
     * unless the owner agrees: it takes mail from people who write to our
     * contacts, so unlike our own address it can't be for contacts only.
     */
    val helperTor: StateFlow<Boolean> = _helperTor.asStateFlow()

    fun setHelperTor(on: Boolean) {
        prefs.edit().putBoolean(HELPER_TOR, on).apply()
        _helperTor.value = on
    }

    private val _torDialing = MutableStateFlow(prefs.getBoolean(TOR_DIALING, true))
    /** Reach contacts, and let only them reach this phone, through Tor when no direct address works. */
    val torDialing: StateFlow<Boolean> = _torDialing.asStateFlow()

    fun setTorDialing(on: Boolean) {
        prefs.edit().putBoolean(TOR_DIALING, on).apply()
        _torDialing.value = on
    }

    /** Helper mode was suggested once (decision D5, [Suggestion.HOLD_MESSAGES]). */
    var helperOffered: Boolean
        get() = prefs.getBoolean(HELPER_OFFERED, false)
        set(v) = prefs.edit().putBoolean(HELPER_OFFERED, v).apply()

    /** The user answered a contact's offer to hold messages (P13-d): don't ask in the chat again. */
    fun holdOfferAnswered(contact: Long): Boolean = prefs.getBoolean(HOLD_OFFER + contact, false)

    fun setHoldOfferAnswered(contact: Long) = prefs.edit().putBoolean(HOLD_OFFER + contact, true).apply()

    /** The contact was removed; one added again may keep the same id. */
    fun forgetContact(contact: Long) = prefs.edit().remove(HOLD_OFFER + contact).apply()

    fun setAlwaysOn(on: Boolean) {
        prefs.edit().putBoolean(ALWAYS_ON, on).apply()
        _alwaysOn.value = on
    }

    /** The user was told that Android stopped "Always connected" ([Notifier.connectionStopped]). */
    var toldStopped: Boolean
        get() = prefs.getBoolean(TOLD_STOPPED, false)
        set(v) = prefs.edit().putBoolean(TOLD_STOPPED, v).apply()

    fun setHidePreviews(hide: Boolean) {
        prefs.edit().putBoolean(HIDE_PREVIEWS, hide).apply()
        _hidePreviews.value = hide
    }

    fun setLastWake(ms: Long) {
        prefs.edit().putLong(LAST_WAKE, ms).apply()
        _lastWake.value = ms
    }

    private val _lastBackup = MutableStateFlow(prefs.getLong(LAST_BACKUP, 0L))
    /** When a backup was last written, or this phone restored from one; 0 if never. */
    val lastBackup: StateFlow<Long> = _lastBackup.asStateFlow()

    fun backedUp(ms: Long = System.currentTimeMillis()) {
        prefs.edit().putLong(LAST_BACKUP, ms).apply()
        _lastBackup.value = ms
    }

    private val _backupPutOff = MutableStateFlow(prefs.getLong(BACKUP_PUT_OFF, 0L))
    /** When the user said "Not now" to the backup reminder; 0 if never. */
    val backupPutOff: StateFlow<Long> = _backupPutOff.asStateFlow()

    private val _backgroundPutOff = MutableStateFlow(prefs.getLong(BACKGROUND_PUT_OFF, 0L))
    /** When the user last answered [Suggestion.BACKGROUND], whatever they said; 0 if never. */
    val backgroundPutOff: StateFlow<Long> = _backgroundPutOff.asStateFlow()

    private val _suggestionAnswered = MutableStateFlow(prefs.getLong(SUGGESTION_ANSWERED, 0L))
    /** When the user last answered any suggestion in Chats; 0 if never. */
    val suggestionAnswered: StateFlow<Long> = _suggestionAnswered.asStateFlow()

    /** [s] was answered: it rests, and so do the others for a while ([nextSuggestion]). */
    internal fun answered(s: Suggestion, ms: Long = System.currentTimeMillis()) {
        when (s) {
            Suggestion.BACKGROUND -> {
                prefs.edit().putLong(BACKGROUND_PUT_OFF, ms).apply()
                _backgroundPutOff.value = ms
            }
            Suggestion.BACKUP -> {
                prefs.edit().putLong(BACKUP_PUT_OFF, ms).apply()
                _backupPutOff.value = ms
            }
            Suggestion.HOLD_MESSAGES -> helperOffered = true
        }
        restSuggestions(ms)
    }

    /** Nothing more is suggested for a day. Alone, for a backup they went to make: without one, the reminder comes back. */
    fun restSuggestions(ms: Long = System.currentTimeMillis()) {
        prefs.edit().putLong(SUGGESTION_ANSWERED, ms).apply()
        _suggestionAnswered.value = ms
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
        const val TOLD_STOPPED = "told_stopped"
        const val HIDE_PREVIEWS = "hide_previews"
        const val LAST_WAKE = "last_wake"
        const val PUSH_ERROR = "push_error"
        const val ASKED_NOTIFICATIONS = "asked_notifications"
        const val LAST_BACKUP = "last_backup"
        const val BACKUP_PUT_OFF = "backup_put_off"
        const val BACKGROUND_PUT_OFF = "background_put_off"
        const val SUGGESTION_ANSWERED = "suggestion_answered"
        const val NODE_ROLE = "node_role"
        const val DEDICATED_STORAGE = "dedicated_storage_mib"
        const val HELPER_OFFERED = "helper_offered"
        const val HOLD_OFFER = "hold_offer_answered_"
        const val HELPER_MOBILE_DATA = "helper_mobile_data"
        const val HELPER_TOR = "helper_tor"
        const val TOR_DIALING = "tor_dialing"
    }
}
