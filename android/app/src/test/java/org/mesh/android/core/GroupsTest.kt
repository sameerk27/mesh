package org.mesh.android.core

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.mesh.ffi.GroupMemberItem
import org.mesh.ffi.MemberRole

/** What group info says about how a member gets our messages. */
class GroupsTest {
    private fun member(isMe: Boolean = false, through: String? = null, cutOff: Boolean = false) = GroupMemberItem(
        contact = 2L, identityKey = "00", displayName = "Cleo", shortId = "x", role = MemberRole.MEMBER,
        isContact = false, isMe = isMe, through = through, cutOff = cutOff,
    )

    @Test
    fun saysWhoPassesMessagesOn() {
        assertNull(member().reachNote())
        assertNull(member(isMe = true, cutOff = true).reachNote())
        assertEquals("Gets your messages through Asha", member(through = "Asha").reachNote())
        assertEquals("Gets your messages through another member", member(through = "").reachNote())
    }

    @Test
    fun saysWhatHelpsWhenNobodyCan() {
        assertTrue(member(cutOff = true).reachNote()!!.contains("Add each other as contacts"))
    }
}
