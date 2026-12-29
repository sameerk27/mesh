package org.mesh.android.core

import android.content.Context
import android.content.Intent
import org.mesh.ffi.InviteStatus
import org.mesh.ffi.MessageItem
import org.mesh.ffi.MessageStatus
import org.mesh.ffi.contactCodeText

/** The button a friend adds us with; the message with our code names it. */
const val PASTE_CODE = "Paste a code I was sent"

/**
 * What a friend gets: our [code] and what to do with it. They paste all of
 * it, and Mesh finds the code. [back]: we have added them, and theirs didn't
 * let us in.
 */
internal fun inviteText(code: String, back: Boolean): String {
    val how = "Open Mesh, tap +, then \u201c$PASTE_CODE\u201d, and paste this whole message."
    val words = if (back) "Here is my Mesh code, so we can chat. $how"
    else "Let\u2019s chat on Mesh, a messenger that needs no phone number or account. $how " +
        "I get your request, and once I accept it we can chat. The code works once, within 7 days."
    return "$words\n\n$code"
}

/**
 * Let the user pick an app to send our code with. A new one each time, because
 * it lets one person in. Throws while there is no way to reach this phone.
 */
suspend fun MeshRepository.sendCode(context: Context, back: Boolean) {
    val text = inviteText(contactCodeText(io { myCard() }), back)
    lock.leavingOnPurpose()
    context.startActivity(
        Intent.createChooser(Intent(Intent.ACTION_SEND).setType("text/plain").putExtra(Intent.EXTRA_TEXT, text), null),
    )
}

/** Where our request to [name] stands, whom we added by a code they sent or showed us. */
internal fun InviteStatus.note(name: String): String = when (this) {
    InviteStatus.ON_ITS_WAY -> "Your request is on its way to $name. It gets there once you are both online. " +
        "What you write here is sent when they have accepted it."
    InviteStatus.DELIVERED -> "$name has your request. What you write here is sent when they have accepted it."
    InviteStatus.REFUSED -> "$name\u2019s code no longer works: somebody has used it already, or it is too old. " +
        "Ask for a new one, or send them yours."
}

/** They wrote to us, or their phone took a message of ours: so they have added us too. */
internal fun List<MessageItem>.showTheyAddedUs(): Boolean = any {
    !it.isSystem && (!it.outgoing || it.status == MessageStatus.DELIVERED || it.status == MessageStatus.READ)
}
