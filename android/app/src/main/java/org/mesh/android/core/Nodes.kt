package org.mesh.android.core

import org.mesh.ffi.NodeItem
import org.mesh.ffi.NodeKind

/**
 * Whether one of these could wake this phone by push (§7.5). Phones never do:
 * only a server run with `--push` sends it. A server tells us only once it has
 * our push address, so until then this means "maybe", and false means "no".
 */
fun List<NodeItem>.canSendPush(): Boolean =
    any { it.enabled && it.alwaysOn && it.kind != NodeKind.OWN && it.kind != NodeKind.PAIRED }
