package org.mesh.android.ui

import kotlinx.coroutines.flow.StateFlow
import kotlin.coroutines.cancellation.CancellationException
import androidx.lifecycle.repeatOnLifecycle
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.drop
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.withTimeoutOrNull
import kotlinx.coroutines.delay
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.outlined.Chat
import androidx.compose.material.icons.outlined.Hub
import androidx.compose.material.icons.outlined.PersonAdd
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import android.Manifest
import android.os.Build
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.State
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.semantics.Role
import androidx.compose.foundation.selection.selectable
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.currentStateAsState
import androidx.navigation.NavHostController
import androidx.navigation.NavType
import androidx.navigation.compose.NavHost
import androidx.navigation.compose.composable
import androidx.navigation.compose.rememberNavController
import androidx.navigation.navArgument
import org.mesh.android.core.MeshRepository
import org.mesh.android.core.NodeRole
import org.mesh.android.core.groupKey
import org.mesh.android.ui.screens.AddContactScreen
import org.mesh.android.ui.screens.AddGroupMembersScreen
import org.mesh.android.ui.screens.GroupConversationScreen
import org.mesh.android.ui.screens.GroupInfoScreen
import org.mesh.android.ui.screens.GroupInviteScreen
import org.mesh.android.ui.screens.NewGroupScreen
import org.mesh.ffi.GroupStatus
import org.mesh.android.ui.screens.ChatsScreen
import org.mesh.android.ui.screens.ContactInfoScreen
import org.mesh.android.ui.screens.ContactsScreen
import org.mesh.android.ui.screens.HelperOfferDialog
import org.mesh.android.ui.screens.NodeSetupScreen
import org.mesh.android.ui.screens.NodeStatusScreen
import org.mesh.android.ui.screens.ConversationScreen
import org.mesh.android.ui.screens.MediaViewerScreen
import org.mesh.android.ui.screens.NetworkScreen
import org.mesh.android.ui.screens.OnboardingScreen
import org.mesh.android.ui.screens.RequestScreen
import org.mesh.android.ui.screens.SafetyNumberScreen
import org.mesh.android.ui.screens.SettingsScreen
import org.mesh.android.ui.screens.ScanMode
import org.mesh.android.ui.screens.ScanScreen
import org.mesh.android.ui.theme.Mesh
import org.mesh.ffi.ContactStatus
import org.mesh.ffi.MeshClient
import android.util.Log
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import org.mesh.ffi.MeshException
import org.mesh.ffi.MessageItem

object Routes {
    const val ONBOARDING = "onboarding"
    const val CHATS = "chats"
    const val CONTACTS = "contacts"
    const val NETWORK = "network"
    const val ADD = "add"
    const val SETTINGS = "settings"
    const val NODE_SETUP = "node-setup"
    const val NODE_STATUS = "node-status"
    fun chat(id: Long) = "chat/$id"
    fun request(id: Long) = "request/$id"
    fun contact(id: Long) = "contact/$id"
    fun safety(id: Long) = "safety/$id"
    fun scan(mode: ScanMode, contact: Long = 0) = "scan/${mode.name}/$contact"
    fun media(contact: Long, message: String) = "media/$contact/$message"
    const val NEW_GROUP = "new-group"
    fun group(id: Long) = "group/$id"
    fun groupInfo(id: Long) = "group-info/$id"
    fun groupInvite(id: Long) = "group-invite/$id"
    fun groupAdd(id: Long) = "group-add/$id"
    /** The media viewer for a group message: groups use negative ids there. */
    fun groupMedia(group: Long, message: String) = "media/${-group}/$message"
}

/**
 * Load something from the core and reload it after core events (R11).
 * Bursts are coalesced (`version` is a StateFlow, so a busy collector only
 * sees the latest value): at most one load runs at a time, the latest change
 * is always loaded after it, and loads are spaced [RELOAD_GAP_MS] apart.
 * Before, every event cancelled and restarted the load; the cancelled FFI
 * calls kept running and queued on the core's lock, so a burst of receipts
 * stalled the screen.
 */
@Composable
fun <T> rememberLoad(repo: MeshRepository, vararg keys: Any?, block: suspend MeshClient.() -> T): State<Result<T>?> {
    val current by rememberUpdatedState(block)
    return produceState<Result<T>?>(null, *keys) {
        // A StateFlow is conflated already: while a load runs, newer
        // versions collapse into the latest, which is loaded next.
        repo.version.collect {
            value = runCatching { repo.io(current) }
            delay(RELOAD_GAP_MS)
        }
    }
}

private const val RELOAD_GAP_MS = 100L

/**
 * The messages of one conversation that are on hand (P11-a). It starts
 * with the newest [PAGE] and grows as the user scrolls up ([loadOlder]).
 * After a core event it reloads only what it holds, from its oldest message
 * to the newest, so the cost follows what's loaded, not the chat's history.
 * Before, every event copied the whole conversation, thumbnails included,
 * across the FFI.
 */
class ChatWindow internal constructor(
    private val repo: MeshRepository,
    private val page: MeshClient.(before: String?, limit: UInt) -> List<MessageItem>,
    private val from: MeshClient.(fromId: String, limit: UInt) -> List<MessageItem>,
) {
    /** Display order, oldest first. */
    var messages by mutableStateOf<List<MessageItem>>(emptyList())
        private set

    /** Older messages exist that aren't loaded yet. */
    var hasOlder by mutableStateOf(false)
        private set

    /** The first load finished (an empty list then means an empty chat). */
    var loaded by mutableStateOf(false)
        private set

    private val lock = Mutex()

    /** Reload what's held; after a core event. */
    internal suspend fun reload() = lock.withLock {
        val held = messages
        val oldest = held.firstOrNull()
        val next = attempt {
            if (oldest == null) {
                repo.io { this.page(null, PAGE.toUInt()) }.also { hasOlder = it.size >= PAGE }
            } else {
                try {
                    repo.io { this.from(oldest.id, WINDOW.toUInt()) }.also { if (it.size >= WINDOW) hasOlder = true }
                } catch (e: MeshException.NotFound) {
                    // The oldest message we held is gone (deleted): start again from the newest.
                    val size = maxOf(PAGE, held.size)
                    repo.io { this.page(null, size.toUInt()) }.also { hasOlder = it.size >= size }
                }
            }
        }
        next.onSuccess { messages = it }.onFailure { Log.w("ChatWindow", "reload failed", it) }
        loaded = true
    }

    /** The user scrolled near the top: load the page before the oldest held. */
    suspend fun loadOlder() = lock.withLock {
        val oldest = messages.firstOrNull() ?: return@withLock
        if (!hasOlder) return@withLock
        attempt { repo.io { this.page(oldest.id, PAGE.toUInt()) } }
            .onSuccess { older ->
                hasOlder = older.size >= PAGE
                messages = older + messages
            }
            .onFailure { Log.w("ChatWindow", "older page failed", it) }
    }

    companion object {
        const val PAGE = 50
        /** The most a window holds; a reload past it keeps the newest. */
        const val WINDOW = 5_000
    }
}

/**
 * A [ChatWindow] for one conversation, reloaded after core events like
 * [rememberLoad] (one load at a time, the latest change next, spaced
 * [RELOAD_GAP_MS] apart).
 */
@Composable
fun rememberChatWindow(
    repo: MeshRepository,
    key: Any?,
    page: MeshClient.(before: String?, limit: UInt) -> List<MessageItem>,
    from: MeshClient.(fromId: String, limit: UInt) -> List<MessageItem>,
): ChatWindow {
    val window = remember(key) { ChatWindow(repo, page, from) }
    LaunchedEffect(window) {
        repo.version.collect {
            window.reload()
            delay(RELOAD_GAP_MS)
        }
    }
    return window
}

/**
 * Load older pages as the user nears the top of a reversed chat list
 * (the oldest loaded message is the last item).
 */
@Composable
fun LoadOlderNearTop(window: ChatWindow, listState: androidx.compose.foundation.lazy.LazyListState) {
    LaunchedEffect(window, listState) {
        // With the count, a page that leaves the user still near the top
        // is followed by the next one (a bare Boolean wouldn't change).
        snapshotFlow {
            val info = listState.layoutInfo
            ((info.visibleItemsInfo.lastOrNull()?.index ?: 0) >= info.totalItemsCount - 10) to info.totalItemsCount
        }.collect { (near, _) -> if (near && window.hasOlder) window.loadOlder() }
    }
}

/**
 * Poll [block] every [periodMs] while this screen is started (visible), and
 * not at all in the background. [wake] (core events, say) runs it early,
 * without cancelling a call in flight: a cancelled FFI call keeps running
 * in the core and queues on its lock (R11), so the keys never restart it.
 */
/**
 * Like runCatching, but a cancellation (the screen stopped) is passed on,
 * not reported as an error: polls are cancelled whenever the app leaves.
 */
suspend inline fun <T> attempt(crossinline block: suspend () -> T): Result<T> =
    try {
        Result.success(block())
    } catch (e: CancellationException) {
        throw e
    } catch (e: Exception) {
        Result.failure(e)
    }

@Composable
fun PollWhileVisible(vararg keys: Any?, periodMs: Long, wake: Flow<*>? = null, block: suspend () -> Unit) {
    val current by rememberUpdatedState(block)
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    LaunchedEffect(lifecycle, *keys) {
        lifecycle.repeatOnLifecycle(Lifecycle.State.STARTED) {
            while (true) {
                // A StateFlow replays its latest value: remember it, so an event
                // during the call still wakes the next one early.
                val seen = (wake as? StateFlow<*>)?.value
                current()
                when {
                    wake == null -> delay(periodMs)
                    wake is StateFlow<*> -> withTimeoutOrNull(periodMs) { wake.first { it != seen } }
                    else -> withTimeoutOrNull(periodMs) { wake.drop(1).first() }
                }
            }
        }
    }
}

/**
 * Whether the user can actually see this screen: it is resumed and the app
 * lock isn't covering it. The navigation stays composed under the lock
 * screen and in the background, so read receipts must check this first.
 */
@Composable
fun rememberUserCanSee(repo: MeshRepository): Boolean {
    val locked by repo.lock.locked.collectAsState()
    val state by LocalLifecycleOwner.current.lifecycle.currentStateAsState()
    return !locked && state.isAtLeast(Lifecycle.State.RESUMED)
}

/**
 * Ask for the fingerprint, face or screen lock before a sensitive action
 * (A10, D16): `confirm(reason) { action() }`. The action runs only once the
 * user confirms, at once if the phone has no screen lock. Provided by
 * MainActivity; the default does nothing, so a screen outside it can't
 * skip the check.
 */
val LocalConfirmUser = staticCompositionLocalOf<(reason: String, onConfirmed: () -> Unit) -> Unit> { { _, _ -> } }

@Composable
fun MeshNav(repo: MeshRepository) {
    val nav = rememberNavController()
    // Read once: the graph must not be rebuilt when the identity appears.
    val start = remember {
        when {
            repo.me.value != null -> Routes.CHATS
            // A spare phone set up as a dedicated node (§7.6.5) has no identity.
            repo.settings.nodeRole.value == NodeRole.DEDICATED -> Routes.NODE_STATUS
            else -> Routes.ONBOARDING
        }
    }
    val idArg = listOf(navArgument("id") { type = NavType.LongType })

    // A tapped notification names a chat (or a contact request) to open.
    val pending by repo.pendingChat.collectAsState()
    LaunchedEffect(pending) {
        val id = pending ?: return@LaunchedEffect
        repo.chatShown()
        if (repo.me.value == null) return@LaunchedEffect
        if (id < 0) {
            // A group (negative key, see groupKey).
            val g = runCatching { repo.io { group(-id) } }.getOrNull() ?: return@LaunchedEffect
            nav.navigate(if (g.status == GroupStatus.INVITED) Routes.groupInvite(g.id) else Routes.group(g.id)) {
                launchSingleTop = true
            }
            return@LaunchedEffect
        }
        val c = runCatching { repo.io { contact(id) } }.getOrNull() ?: return@LaunchedEffect
        nav.navigate(if (c.status == ContactStatus.REQUEST) Routes.request(id) else Routes.chat(id)) {
            launchSingleTop = true
        }
    }

    AskNotificationsOnce(repo)
    HelperOfferDialog(repo)
    NavHost(nav, startDestination = start, modifier = Modifier.fillMaxSize().background(Mesh.Ground)) {
        composable(Routes.ONBOARDING) {
            OnboardingScreen(repo, onDone = {
                nav.navigate(Routes.CHATS) { popUpTo(Routes.ONBOARDING) { inclusive = true } }
            }, onUseAsNode = { nav.navigate(Routes.NODE_SETUP) })
        }
        composable(Routes.CHATS) { TopLevel(nav, Routes.CHATS) { ChatsScreen(repo, nav) } }
        composable(Routes.CONTACTS) { TopLevel(nav, Routes.CONTACTS) { ContactsScreen(repo, nav) } }
        composable(Routes.NETWORK) { TopLevel(nav, Routes.NETWORK) { NetworkScreen(repo, nav) } }
        composable(Routes.ADD) { AddContactScreen(repo, nav) }
        composable("chat/{id}", idArg) {
            val id = it.arguments!!.getLong("id")
            DisposableEffect(id) {
                repo.chatOpened(id)
                onDispose { repo.chatClosed(id) }
            }
            ConversationScreen(repo, nav, id)
        }
        composable(Routes.NEW_GROUP) { NewGroupScreen(repo, nav) }
        composable("group/{id}", idArg) {
            val id = it.arguments!!.getLong("id")
            DisposableEffect(id) {
                repo.chatOpened(groupKey(id))
                onDispose { repo.chatClosed(groupKey(id)) }
            }
            GroupConversationScreen(repo, nav, id)
        }
        composable("group-info/{id}", idArg) { GroupInfoScreen(repo, nav, it.arguments!!.getLong("id")) }
        composable("group-invite/{id}", idArg) { GroupInviteScreen(repo, nav, it.arguments!!.getLong("id")) }
        composable("group-add/{id}", idArg) { AddGroupMembersScreen(repo, nav, it.arguments!!.getLong("id")) }
        composable(Routes.SETTINGS) { SettingsScreen(repo, nav) }
        composable(Routes.NODE_SETUP) { NodeSetupScreen(repo, nav) }
        composable(Routes.NODE_STATUS) { NodeStatusScreen(repo, nav) }
        composable("request/{id}", idArg) { RequestScreen(repo, nav, it.arguments!!.getLong("id")) }
        composable("contact/{id}", idArg) { ContactInfoScreen(repo, nav, it.arguments!!.getLong("id")) }
        composable("safety/{id}", idArg) { SafetyNumberScreen(repo, nav, it.arguments!!.getLong("id")) }
        composable(
            "media/{id}/{msg}",
            listOf(navArgument("id") { type = NavType.LongType }, navArgument("msg") { type = NavType.StringType }),
        ) {
            MediaViewerScreen(repo, nav, it.arguments!!.getLong("id"), it.arguments!!.getString("msg")!!)
        }
        composable(
            "scan/{mode}/{id}",
            listOf(navArgument("mode") { type = NavType.StringType }, navArgument("id") { type = NavType.LongType }),
        ) {
            ScanScreen(repo, nav, ScanMode.valueOf(it.arguments!!.getString("mode")!!), it.arguments!!.getLong("id"))
        }
    }
}

/**
 * Ask once for notifications (API 33+) after onboarding; screen 14 offers it
 * again. Its own composable so the identity appearing doesn't recompose the
 * NavHost (that would drop the onboarding screen mid-call).
 */
@Composable
private fun AskNotificationsOnce(repo: MeshRepository) {
    val ask = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { }
    val me by repo.me.collectAsState()
    LaunchedEffect(me) {
        if (me != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            !repo.notifier.allowed() && !repo.settings.askedNotifications
        ) {
            repo.settings.askedNotifications = true
            ask.launch(Manifest.permission.POST_NOTIFICATIONS)
        }
    }
}

/** Chats / Contacts / Network with the bottom navigation bar. */
@Composable
private fun TopLevel(nav: NavHostController, current: String, content: @Composable () -> Unit) {
    Column(Modifier.fillMaxSize()) {
        Box(Modifier.weight(1f)) { content() }
        HorizontalDivider(color = Mesh.Line)
        Row(
            Modifier.fillMaxWidth().background(Mesh.Surface).navigationBarsPadding().padding(top = 10.dp, bottom = 12.dp),
            horizontalArrangement = Arrangement.SpaceAround,
        ) {
            Tab(Icons.AutoMirrored.Outlined.Chat, "Chats", current == Routes.CHATS) { go(nav, Routes.CHATS) }
            Tab(Icons.Outlined.PersonAdd, "Contacts", current == Routes.CONTACTS) { go(nav, Routes.CONTACTS) }
            Tab(Icons.Outlined.Hub, "Network", current == Routes.NETWORK) { go(nav, Routes.NETWORK) }
        }
    }
}

private fun go(nav: NavHostController, route: String) {
    nav.navigate(route) {
        popUpTo(Routes.CHATS) { saveState = true }
        launchSingleTop = true
        restoreState = true
    }
}

@Composable
private fun Tab(icon: ImageVector, label: String, selected: Boolean, onClick: () -> Unit) {
    val color = if (selected) Mesh.Teal else Mesh.Muted
    Column(
        Modifier.widthIn(min = 64.dp).clip(RoundedCornerShape(14.dp))
            .selectable(selected = selected, role = Role.Tab, onClick = onClick),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Box(
            Modifier.clip(RoundedCornerShape(14.dp)).background(if (selected) Mesh.TealTint else Mesh.Surface)
                .padding(horizontal = 18.dp, vertical = 4.dp),
        ) { Icon(icon, contentDescription = null, tint = color, modifier = Modifier.size(22.dp)) }
        Text(
            label, color = color, fontSize = 12.sp,
            fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
            modifier = Modifier.padding(top = 4.dp),
        )
    }
}
