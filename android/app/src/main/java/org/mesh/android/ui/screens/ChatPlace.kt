package org.mesh.android.ui.screens

import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import kotlinx.coroutines.launch
import org.mesh.android.ui.ChatWindow

/**
 * Keep a chat where the user reads it. A new message scrolls it down only
 * from the bottom (the list is reversed: item 0), or if it is our own.
 * Someone reading older history stays there, also when they come back from
 * a photo or turn the phone, which starts the screen over. [before] is how
 * many items the list shows below the messages.
 */
@Composable
internal fun KeepPlace(window: ChatWindow, listState: LazyListState, before: Int) {
    val skip by rememberUpdatedState(before)
    // The lowest message on screen, unless that is at the bottom, and how far it is scrolled.
    var place by rememberSaveable { mutableStateOf<String?>(null) }
    var offset by rememberSaveable { mutableIntStateOf(0) }
    /** The newest message the chat had when we last looked. */
    var newest by rememberSaveable { mutableStateOf<String?>(null) }
    var found by remember(window) { mutableStateOf(false) }
    LaunchedEffect(window, window.loaded) {
        if (!window.loaded) return@LaunchedEffect
        val i = window.messages.asReversed().indexOfFirst { it.id == place }
        // A job of its own, since the user ends it by scrolling meanwhile.
        if (i >= 0) launch { listState.scrollToItem(i + skip, offset) }.join()
        found = true
        snapshotFlow {
            val lowest = listState.layoutInfo.visibleItemsInfo.firstOrNull()?.key as? String
            lowest.takeIf { listState.firstVisibleItemIndex > 1 } to listState.firstVisibleItemScrollOffset
        }.collect { (id, by) ->
            place = id
            offset = by
        }
    }
    // Keyed on the newest message alone: loading older pages must not scroll.
    val last = window.messages.lastOrNull()
    LaunchedEffect(found, last?.id) {
        if (!found || last == null) return@LaunchedEffect
        val was = newest
        newest = last.id
        // Nothing came: the chat is as it was, or its newest message went away.
        if (was == null || was == last.id || window.messages.none { it.id == was }) return@LaunchedEffect
        if (listState.firstVisibleItemIndex <= 1 || last.outgoing) listState.animateScrollToItem(0)
    }
}
