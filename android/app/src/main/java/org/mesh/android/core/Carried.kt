package org.mesh.android.core

/**
 * A choice made in the app that a backup takes along (P7). The app keeps it
 * in plain preferences; a copy goes into the database, encrypted with the
 * rest, right before a backup is made.
 *
 * Left out is what hangs on this phone: the app lock, automatic backups and
 * push, and the node, about which a new phone asks again. The theme too:
 * changing it starts the screen anew in the middle of a restore.
 */
internal class Carried(val key: String, private val get: () -> String, private val set: (String) -> Unit) {
    fun save(to: (key: String, value: String) -> Unit) = to(key, get())

    /** Nothing saved, or by a Mesh that knew other choices: what is set here stays. */
    fun load(from: (key: String) -> String?) {
        from(key)?.let(set)
    }
}

internal fun carried(key: String, get: () -> Boolean, set: (Boolean) -> Unit) =
    Carried(key, { get().toString() }) { it.toBooleanStrictOrNull()?.let(set) }

internal fun <E : Enum<E>> carried(key: String, all: List<E>, get: () -> E, set: (E) -> Unit) =
    Carried(key, { get().name }) { name -> all.firstOrNull { it.name == name }?.let(set) }
