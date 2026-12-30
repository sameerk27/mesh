package org.mesh.android.core

import android.content.Context
import android.content.Intent
import org.mesh.ffi.ContactItem
import org.mesh.ffi.InviteStatus
import org.mesh.ffi.MessageItem
import org.mesh.ffi.MessageStatus
import org.mesh.ffi.contactCodeText
import org.mesh.ffi.contactCodeWorksOnce
import org.mesh.ffi.torSupported

/** The button a friend adds us with; the message with our code names it. */
const val PASTE_CODE = "Paste a code I was sent"

/**
 * What a friend gets: our [code] and what to do with it. They paste all of
 * it, and Mesh finds the code. [back]: we have added them, and theirs didn't
 * let us in. [once]: the code is good for one person, and not for long.
 */
internal fun inviteText(code: String, back: Boolean, once: Boolean): String {
    val how = "Open Mesh, tap +, then \u201c$PASTE_CODE\u201d, and paste this whole message."
    val words = if (back) "Here is my Mesh code, so we can chat. $how"
    else "Let\u2019s chat on Mesh, a messenger that needs no phone number or account. $how " +
        "I get your request, and once I accept it we can chat." +
        if (once) " The code works once, within 7 days." else ""
    return "$words\n\n$code"
}

/**
 * Let the user pick an app to send our code with. A new one each time, because
 * it lets one person in. Throws while there is no way to reach this phone.
 */
suspend fun MeshRepository.sendCode(context: Context, back: Boolean) {
    val code = io { myCard() }
    val text = inviteText(contactCodeText(code), back, contactCodeWorksOnce(code))
    lock.leavingOnPurpose()
    context.startActivity(
        Intent.createChooser(Intent(Intent.ACTION_SEND).setType("text/plain").putExtra(Intent.EXTRA_TEXT, text), null),
    )
}

/** Whether Mesh may use Tor, which is how a request gets to somebody without a node. */
internal enum class TorUse {
    ON, OFF, NOT_IN_APP;

    companion object {
        fun of(allowed: Boolean): TorUse = if (!torSupported()) NOT_IN_APP else if (allowed) ON else OFF
    }
}

/** That our request may need Tor. How else it gets there depends on the nodes and the Wi-Fi of both. */
private fun TorUse.warning(): String = when (this) {
    TorUse.ON -> ""
    TorUse.OFF -> "Without Tor the request may not get there. Turn on \u201cUse Tor when needed\u201d in Settings."
    TorUse.NOT_IN_APP -> "This version of Mesh has no Tor, so the request may not get there without a node."
}

private fun codeIsOver(name: String) = "$name\u2019s code no longer works: somebody has used it already, or it is too old."

/** Where our request to [name] stands, whom we added by a code they sent or showed us. */
internal fun InviteStatus.note(name: String, tor: TorUse): String {
    // What we write may wait with a helper of theirs, and then they see it with the request.
    val accept = "You can chat once they have accepted it. What you write here may reach them before that."
    return when (this) {
        InviteStatus.ON_ITS_WAY ->
            if (tor == TorUse.ON) "Your request is on its way to $name. It gets there once you are both online. $accept"
            else "Your request hasn\u2019t reached $name yet. ${tor.warning()}"
        InviteStatus.DELIVERED -> "$name has your request. $accept"
        InviteStatus.REFUSED -> "${codeIsOver(name)} Ask for a new one, or send them yours."
    }
}

/** What is left to do once we have added somebody. */
internal enum class NextStep {
    /** They have us too. */
    NOTHING,
    /** They get a request from us. */
    THEY_GET_IT,
    /** They have our request. */
    THEY_HAVE_IT,
    /** Their code let us ask them, but no longer. */
    CODE_IS_OVER,
    /** They have to add us as well. */
    THEY_NEED_OUR_CODE,
}

internal fun ContactItem.nextStep(): NextStep = when {
    hasUs -> NextStep.NOTHING
    invite == InviteStatus.ON_ITS_WAY -> NextStep.THEY_GET_IT
    invite == InviteStatus.DELIVERED -> NextStep.THEY_HAVE_IT
    invite == InviteStatus.REFUSED -> NextStep.CODE_IS_OVER
    else -> NextStep.THEY_NEED_OUR_CODE
}

/** The next step with [name], whose code came from somewhere else than their own screen. */
internal fun NextStep.afterAdding(name: String, tor: TorUse): String = when (this) {
    NextStep.NOTHING -> "$name has you as a contact too, so you can chat."
    NextStep.THEY_GET_IT -> "$name gets a request from you. You can chat once they accept it, and they don\u2019t need your code." +
        if (tor == TorUse.ON) "" else "\n\n${tor.warning()}"
    NextStep.THEY_HAVE_IT -> "$name has your request. You can chat once they accept it, and they don\u2019t need your code."
    NextStep.CODE_IS_OVER -> "${codeIsOver(name)} Ask for a new one, or send them yours."
    NextStep.THEY_NEED_OUR_CODE -> "You can chat once $name has added you too. If they don\u2019t have your code yet, send it now."
}

/** The same when we are together, and have scanned it from their phone. */
internal fun NextStep.afterVerifying(name: String, tor: TorUse): String = when (this) {
    NextStep.NOTHING -> "$name is marked as verified, and has you as a contact too. If they scan your code, you are verified on their phone as well."
    NextStep.THEY_GET_IT -> "$name is marked as verified and gets a request from you. You can chat once they accept it. " +
        "If they scan your code too, you are verified on their phone as well." +
        if (tor == TorUse.ON) "" else "\n\n${tor.warning()}"
    NextStep.THEY_HAVE_IT -> "$name is marked as verified and has your request. You can chat once they accept it. " +
        "If they scan your code too, you are verified on their phone as well."
    NextStep.CODE_IS_OVER -> "$name is marked as verified. ${codeIsOver(name)} Show them yours next so they can add you."
    NextStep.THEY_NEED_OUR_CODE -> "$name is marked as verified. Show them your code next so they can add you too."
}

/** They wrote to us, or their phone took a message of ours: so they have added us too. */
internal fun List<MessageItem>.showTheyAddedUs(): Boolean = any {
    !it.isSystem && (!it.outgoing || it.status == MessageStatus.DELIVERED || it.status == MessageStatus.READ)
}
