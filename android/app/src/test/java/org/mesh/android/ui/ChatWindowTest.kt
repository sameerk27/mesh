package org.mesh.android.ui

import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.mesh.ffi.MeshException
import org.mesh.ffi.MessageItem
import org.mesh.ffi.MessageStatus

/**
 * The paged conversation window (P11-a). A fake store stands in for the
 * core: [Store.page] and [Store.from] behave like `messages_page` and
 * `messages_from`, including NotFound for a message that is gone.
 */
class ChatWindowTest {
    private class Store(count: Int) {
        val all = (0 until count).map(::message).toMutableList()
        var fail = false
        var pageCalls = 0
        var fromCalls = 0

        fun page(before: String?, limit: Int): List<MessageItem> {
            pageCalls++
            if (fail) error("core unavailable")
            val end = before?.let { id -> all.indexOfFirst { it.id == id } } ?: all.size
            return all.subList(maxOf(0, end - limit), end).toList()
        }

        fun from(fromId: String, limit: Int): List<MessageItem> {
            fromCalls++
            if (fail) error("core unavailable")
            val start = all.indexOfFirst { it.id == fromId }
            if (start < 0) throw MeshException.NotFound("no such message")
            return all.subList(start, all.size).takeLast(limit)
        }

        fun window(start: String? = null) = ChatWindow(loadPage = { b, l -> page(b, l) }, loadFrom = { f, l -> from(f, l) }, start = start)
    }

    private fun ids(w: ChatWindow) = w.messages.map { it.sentAtMs.toInt() }

    @Test
    fun theFirstLoadIsTheNewestPage() = runTest {
        val store = Store(120)
        val w = store.window()
        assertFalse(w.loaded)
        w.reload()
        assertTrue(w.loaded)
        assertEquals((70 until 120).toList(), ids(w))
        assertTrue("older messages exist", w.hasOlder)
    }

    @Test
    fun aShortChatHasNothingOlder() = runTest {
        val w = Store(10).window()
        w.reload()
        assertEquals((0 until 10).toList(), ids(w))
        assertFalse(w.hasOlder)
    }

    @Test
    fun olderPagesArePrependedUntilTheStart() = runTest {
        val store = Store(120)
        val w = store.window()
        w.reload()
        w.loadOlder()
        assertEquals((20 until 120).toList(), ids(w))
        assertTrue(w.hasOlder)
        w.loadOlder()
        assertEquals((0 until 120).toList(), ids(w))
        assertFalse("a short page means the start was reached", w.hasOlder)
        val calls = store.pageCalls
        w.loadOlder()
        assertEquals("nothing older: no call", calls, store.pageCalls)
    }

    @Test
    fun aReloadKeepsWhatIsHeldAndAddsNewMessages() = runTest {
        val store = Store(120)
        val w = store.window()
        w.reload()
        w.loadOlder()
        repeat(3) { store.all += message(120 + it) }
        w.reload()
        assertEquals("from the oldest held to the newest", (20 until 123).toList(), ids(w))
        assertEquals(1, store.fromCalls)
        assertTrue(w.hasOlder)
    }

    @Test
    fun aDeletedOldestMessageStartsAFreshWindow() = runTest {
        val store = Store(120)
        val w = store.window()
        w.reload() // holds 70..119
        store.all.removeAll { it.sentAtMs.toInt() == 70 }
        w.reload()
        assertEquals((69 until 120).filter { it != 70 }.takeLast(50), ids(w))
        assertTrue(w.hasOlder)
    }

    @Test
    fun aChatOpenedAgainGoesAsFarBackAsBefore() = runTest {
        val store = Store(180)
        val w = store.window(start = message(60).id)
        w.reload()
        assertEquals((60 until 180).toList(), ids(w))
        assertTrue("there may be older ones", w.hasOlder)
        w.loadOlder()
        assertEquals((10 until 180).toList(), ids(w))

        val gone = store.window(start = message(999).id)
        gone.reload()
        assertEquals("deleted meanwhile: the newest page", (130 until 180).toList(), ids(gone))
    }

    @Test
    fun aQuotedMessageIsLoadedIfTheChatHasIt() = runTest {
        val store = Store(180)
        val w = store.window()
        w.reload()
        assertTrue(w.loadUntil(message(100).id))
        assertEquals("only as far as needed", (80 until 180).toList(), ids(w))
        val calls = store.pageCalls
        assertTrue(w.loadUntil(message(150).id))
        assertEquals("already held", calls, store.pageCalls)
        assertFalse(w.loadUntil(message(999).id))
        assertEquals((0 until 180).toList(), ids(w))
    }

    @Test
    fun aFailedLoadEndsTheSearch() = runTest {
        val store = Store(180)
        val w = store.window()
        w.reload()
        store.fail = true
        assertFalse(w.loadUntil(message(1).id))
    }

    @Test
    fun aFailedLoadKeepsWhatIsShown() = runTest {
        val store = Store(60)
        val w = store.window()
        w.reload()
        val before = ids(w)
        store.fail = true
        w.reload()
        w.loadOlder()
        assertEquals(before, ids(w))
        assertTrue(w.loaded)
    }

    private companion object {
        /** Message `n`: id and send time both follow n, so ids sort in display order. */
        fun message(n: Int) = MessageItem(
            id = "%032x".format(n),
            contact = 1L,
            outgoing = n % 2 == 0,
            text = "m$n",
            group = null,
            senderName = null,
            isSystem = false,
            isMedia = false,
            media = null,
            replyTo = null,
            sentAtMs = n.toULong(),
            receivedAtMs = null,
            status = MessageStatus.DELIVERED,
        )
    }
}
