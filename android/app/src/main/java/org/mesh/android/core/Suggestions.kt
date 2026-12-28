package org.mesh.android.core

import android.os.Build

/** What Chats suggests once there is a contact, the most important first. */
internal enum class Suggestion {
    /** Let Mesh stay connected in the background, and show notifications. */
    BACKGROUND,
    BACKUP,

    /** Hold messages for contacts while this phone charges (decision D5). Suggested once. */
    HOLD_MESSAGES,
}

/** What staying connected takes, the helper included: docs/P8_DEMO.md §5, one phone for 32 hours. */
internal const val DATA_COST = "about 200 MB a day in an early test"

/**
 * The one thing to suggest now, if any. Nothing before the first contact:
 * until then there are no messages to miss and nobody to lose. One thing at a
 * time: after an answer ([answeredMs]) the next waits a day. "Not now" holds a
 * month ([backgroundPutOffMs], [backupPutOffMs]). Times are 0 for never.
 */
internal fun nextSuggestion(
    hasContacts: Boolean,
    needsPermission: Boolean,
    backgroundPutOffMs: Long,
    lastBackupMs: Long,
    autoBackup: Boolean,
    backupPutOffMs: Long,
    canHold: Boolean,
    answeredMs: Long,
    nowMs: Long,
): Suggestion? = when {
    !hasContacts || recent(answeredMs, DAY_MS, nowMs) -> null
    needsPermission && !recent(backgroundPutOffMs, MONTH_MS, nowMs) -> Suggestion.BACKGROUND
    // Automatic backups that fail say so themselves.
    lastBackupMs == 0L && !autoBackup && !recent(backupPutOffMs, MONTH_MS, nowMs) -> Suggestion.BACKUP
    // Making the backup was an answer, too.
    canHold && !recent(lastBackupMs, DAY_MS, nowMs) -> Suggestion.HOLD_MESSAGES
    else -> null
}

/** Android 13+ asks at runtime, and we ask once; after that Settings has the way. */
internal fun MeshRepository.canAskNotifications(): Boolean =
    Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU && !settings.askedNotifications && !notifier.allowed()

/** Not if it lies ahead: then the clock was set back. */
private fun recent(atMs: Long, withinMs: Long, nowMs: Long) = atMs != 0L && nowMs - atMs in 0L until withinMs

private const val DAY_MS = 24L * 60 * 60 * 1000
private const val MONTH_MS = 30 * DAY_MS
