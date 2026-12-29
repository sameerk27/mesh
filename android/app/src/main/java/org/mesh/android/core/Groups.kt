package org.mesh.android.core

import org.mesh.ffi.GroupMemberItem

/**
 * How our messages get to a member, if not straight to them (§5.5.7): a phone
 * lets in only its owner's contacts. Null when there is nothing to say.
 */
fun GroupMemberItem.reachNote(): String? = when {
    isMe -> null
    cutOff -> "They don't get your messages. Add each other as contacts to change that."
    through != null -> "Gets your messages through ${through.orEmpty().ifEmpty { "another member" }}"
    else -> null
}
