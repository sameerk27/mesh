package org.mesh.android.core

import org.mesh.ffi.MeshException
import org.mesh.ffi.NodeItem
import org.mesh.ffi.NodeKind

/**
 * Whether a group can reach us (§5.5.2): members leave their messages on a
 * node, and any we use will do, this phone's own helper included. The core
 * refuses to start or join a group without one.
 */
fun List<NodeItem>.canHoldMail(): Boolean = any { it.enabled }

/**
 * Whether one of these could wake this phone by push (§7.5). Phones never do:
 * only a server run with `--push` sends it. A server tells us only once it has
 * our push address, so until then this means "maybe", and false means "no".
 */
fun List<NodeItem>.canSendPush(): Boolean =
    any { it.enabled && it.alwaysOn && it.kind != NodeKind.OWN && it.kind != NodeKind.PAIRED }

/** [userMessage] for starting or joining a group, where a missing node is what stops it. */
fun Throwable.groupMessage(): String =
    if (this is MeshException.NoNode) "Groups need a node to hold their messages, and this phone doesn't use one yet." else userMessage()
