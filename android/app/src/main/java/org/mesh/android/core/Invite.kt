package org.mesh.android.core

import android.content.Context
import android.content.Intent
import org.mesh.ffi.MessageItem
import org.mesh.ffi.MessageStatus
import org.mesh.ffi.contactCodeText

/** The button a friend adds us with; the message with our code names it. */
const val PASTE_CODE = "Paste a code I was sent"

/**
 * What a friend gets: our [code] and what to do with it. They paste all of
 * it, and Mesh finds the code. [back]: it answers theirs, so it doesn't ask
 * for one.
 */
internal fun inviteText(code: String, back: Boolean): String {
    val how = "Open Mesh, tap +, then \u201c$PASTE_CODE\u201d, and paste this whole message."
    val words = if (back) "Here is my Mesh code, so we can chat. $how"
    else "Let\u2019s chat on Mesh, a messenger that needs no phone number or account. $how " +
        "Then send me your code the same way: we can chat once we have added each other."
    return "$words\n\n$code"
}

/** Let the user pick an app to send [card] with, our code as the QR shows it. */
fun MeshRepository.sendCode(context: Context, card: String, back: Boolean) {
    val text = inviteText(contactCodeText(card), back)
    lock.leavingOnPurpose()
    context.startActivity(
        Intent.createChooser(Intent(Intent.ACTION_SEND).setType("text/plain").putExtra(Intent.EXTRA_TEXT, text), null),
    )
}

/** The same with a new card, to someone we have added. Throws while there is no way to reach this phone. */
suspend fun MeshRepository.sendCodeBack(context: Context) = sendCode(context, io { myCard() }, back = true)

/** They wrote to us, or their phone took a message of ours: so they have added us too. */
internal fun List<MessageItem>.showTheyAddedUs(): Boolean = any {
    !it.isSystem && (!it.outgoing || it.status == MessageStatus.DELIVERED || it.status == MessageStatus.READ)
}
