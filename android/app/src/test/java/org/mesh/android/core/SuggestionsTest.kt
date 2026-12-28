package org.mesh.android.core

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test
import org.mesh.android.core.Suggestion.BACKGROUND
import org.mesh.android.core.Suggestion.BACKUP
import org.mesh.android.core.Suggestion.HOLD_MESSAGES

/** Chats asks for one thing at a time, and only once there is somebody to chat with. */
class SuggestionsTest {
    private val now = 1_798_000_000_000L
    private val day = 24L * 60 * 60 * 1000

    /** By default: a first contact, and nothing asked or granted yet. */
    private fun next(
        hasContacts: Boolean = true,
        needsPermission: Boolean = true,
        backgroundPutOff: Long = 0L,
        backedUp: Boolean = false,
        backupPutOff: Long = 0L,
        canHold: Boolean = true,
        answered: Long = 0L,
    ) = nextSuggestion(hasContacts, needsPermission, backgroundPutOff, backedUp, backupPutOff, canHold, answered, now)

    @Test
    fun nothingIsAskedBeforeTheFirstContact() {
        assertNull(next(hasContacts = false))
    }

    @Test
    fun theMostImportantComesFirst() {
        assertEquals(BACKGROUND, next())
        assertEquals(BACKUP, next(needsPermission = false))
        assertEquals(HOLD_MESSAGES, next(needsPermission = false, backedUp = true))
        assertNull(next(needsPermission = false, backedUp = true, canHold = false))
    }

    @Test
    fun theNextOneWaitsADay() {
        assertNull(next(backgroundPutOff = now, answered = now))
        assertNull(next(backgroundPutOff = now - day + 1, answered = now - day + 1))
        assertEquals(BACKUP, next(backgroundPutOff = now - day, answered = now - day))
    }

    @Test
    fun goingToMakeABackupRestsTheOthersToo() {
        assertNull(next(needsPermission = false, backedUp = true, answered = now))
        assertEquals(HOLD_MESSAGES, next(needsPermission = false, backedUp = true, answered = now - day))
        assertEquals("they made none after all", BACKUP, next(needsPermission = false, answered = now - day))
    }

    /** Restoring counts as a backup, but this phone still has to be allowed to stay connected. */
    @Test
    fun aRestoredPhoneIsAskedAtOnce() {
        assertEquals(BACKGROUND, next(backedUp = true))
    }

    @Test
    fun notNowHoldsAMonth() {
        assertEquals(BACKUP, next(backgroundPutOff = now - 29 * day, answered = now - 29 * day))
        assertEquals(BACKGROUND, next(backgroundPutOff = now - 30 * day, answered = now - 30 * day))
        fun backup(putOff: Long) = next(needsPermission = false, backupPutOff = putOff, canHold = false)
        assertNull(backup(now - 29 * day))
        assertEquals(BACKUP, backup(now - 30 * day))
        assertEquals("the clock was set back", BACKUP, backup(now + day))
    }
}
