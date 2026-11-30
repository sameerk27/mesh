package org.mesh.android.core

import android.content.SharedPreferences
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** App lock timing (P7, screen 14; tightened in the first Android review). */
class AppLockTest {
    private var clock = 1_000L
    private var secure = true

    private fun lock(enabled: Boolean, timeout: AppLock.Timeout): AppLock {
        val prefs = FakePrefs()
        prefs.edit().putBoolean("enabled", enabled).putLong("timeout_ms", timeout.ms).apply()
        return AppLock(prefs, now = { clock }, deviceSecure = { secure })
    }

    private fun AppLock.away(ms: Long) {
        onBackground()
        clock += ms
        onForeground()
    }

    @Test
    fun offNeverLocks() {
        val l = lock(enabled = false, timeout = AppLock.Timeout.IMMEDIATELY)
        assertFalse(l.locked.value)
        l.away(60 * 60_000L)
        assertFalse(l.locked.value)
    }

    @Test
    fun aColdStartIsLockedAndUnlocks() {
        val l = lock(enabled = true, timeout = AppLock.Timeout.ONE_MINUTE)
        assertTrue("a cold start is a fresh open", l.locked.value)
        l.unlocked()
        assertFalse(l.locked.value)
    }

    @Test
    fun locksOnlyAfterTheTimeout() {
        val l = lock(enabled = true, timeout = AppLock.Timeout.ONE_MINUTE).apply { unlocked() }
        l.away(30_000)
        assertFalse("30 s is under a minute", l.locked.value)
        l.away(60_000)
        assertTrue(l.locked.value)
    }

    @Test
    fun immediatelyLocksOnAnyTripAway() {
        val l = lock(enabled = true, timeout = AppLock.Timeout.IMMEDIATELY).apply { unlocked() }
        l.away(0)
        assertTrue(l.locked.value)
    }

    @Test
    fun aTripMeshStartedIsExcusedForTwoMinutesOnly() {
        val l = lock(enabled = true, timeout = AppLock.Timeout.IMMEDIATELY).apply { unlocked() }
        l.leavingOnPurpose()
        l.away(90_000)
        assertFalse("a picker for 90 s is excused", l.locked.value)
        l.leavingOnPurpose()
        l.away(121_000)
        assertTrue("past 2 minutes the user may have walked away", l.locked.value)
    }

    @Test
    fun anExcuseIsUsedOnce() {
        val l = lock(enabled = true, timeout = AppLock.Timeout.IMMEDIATELY).apply { unlocked() }
        l.leavingOnPurpose()
        l.away(1_000)
        assertFalse(l.locked.value)
        l.away(1_000)
        assertTrue("the next trip isn't excused", l.locked.value)
    }

    @Test
    fun aDialogThatNeverLeftTheAppDoesNotExcuseTheNextTrip() {
        val l = lock(enabled = true, timeout = AppLock.Timeout.IMMEDIATELY).apply { unlocked() }
        l.leavingOnPurpose()
        l.resumed() // a translucent chooser closed; Mesh never went to the background
        l.away(1_000)
        assertTrue(l.locked.value)
    }

    @Test
    fun turningItOnNeedsAScreenLockAndTurningItOffUnlocks() {
        secure = false
        val l = lock(enabled = false, timeout = AppLock.Timeout.ONE_MINUTE)
        l.setEnabled(true)
        assertFalse("no screen lock: nothing to check against", l.enabled.value)
        secure = true
        l.setEnabled(true)
        assertTrue(l.enabled.value)
        l.away(5 * 60_000L)
        assertTrue(l.locked.value)
        l.setEnabled(false)
        assertFalse(l.locked.value)
    }
}

/** In-memory [SharedPreferences] for JVM tests. */
class FakePrefs : SharedPreferences {
    private val values = mutableMapOf<String, Any?>()

    override fun getAll(): MutableMap<String, *> = values.toMutableMap()
    override fun getString(key: String, defValue: String?) = values[key] as String? ?: defValue
    @Suppress("UNCHECKED_CAST")
    override fun getStringSet(key: String, defValues: MutableSet<String>?) = values[key] as MutableSet<String>? ?: defValues
    override fun getInt(key: String, defValue: Int) = values[key] as Int? ?: defValue
    override fun getLong(key: String, defValue: Long) = values[key] as Long? ?: defValue
    override fun getFloat(key: String, defValue: Float) = values[key] as Float? ?: defValue
    override fun getBoolean(key: String, defValue: Boolean) = values[key] as Boolean? ?: defValue
    override fun contains(key: String) = key in values
    override fun registerOnSharedPreferenceChangeListener(l: SharedPreferences.OnSharedPreferenceChangeListener?) = Unit
    override fun unregisterOnSharedPreferenceChangeListener(l: SharedPreferences.OnSharedPreferenceChangeListener?) = Unit

    override fun edit(): SharedPreferences.Editor = object : SharedPreferences.Editor {
        private val pending = mutableMapOf<String, Any?>()
        private val removed = mutableSetOf<String>()
        private var clear = false
        override fun putString(key: String, value: String?) = apply { pending[key] = value }
        override fun putStringSet(key: String, values: MutableSet<String>?) = apply { pending[key] = values }
        override fun putInt(key: String, value: Int) = apply { pending[key] = value }
        override fun putLong(key: String, value: Long) = apply { pending[key] = value }
        override fun putFloat(key: String, value: Float) = apply { pending[key] = value }
        override fun putBoolean(key: String, value: Boolean) = apply { pending[key] = value }
        override fun remove(key: String) = apply { removed += key }
        override fun clear() = apply { clear = true }
        override fun commit(): Boolean {
            apply()
            return true
        }
        override fun apply() {
            if (clear) values.clear()
            removed.forEach { values.remove(it) }
            values.putAll(pending)
        }
    }
}
