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
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.windowInsetsPadding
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
import androidx.compose.runtime.setValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.key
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
import org.mesh.android.core.canAskNotifications
import org.mesh.android.core.groupKey
import org.mesh.android.ui.screens.AddContactScreen
import org.mesh.android.ui.screens.AddGroupMembersScreen
import org.mesh.android.ui.screens.ArchivedScreen
import org.mesh.android.ui.screens.GroupConversationScreen
import org.mesh.android.ui.screens.GroupInfoScreen
import org.mesh.android.ui.screens.GroupInviteScreen
import org.mesh.android.ui.screens.NewGroupScreen
import org.mesh.ffi.GroupStatus
import org.mesh.android.ui.screens.ChatsScreen
import org.mesh.android.ui.screens.ContactInfoScreen
import org.mesh.android.ui.screens.ContactsScreen
import org.mesh.android.ui.screens.NodeSetupScreen
import org.mesh.android.ui.screens.NodeStatusScreen
import org.mesh.android.ui.screens.ConversationScreen
import org.mesh.android.ui.screens.MediaViewerScreen
import org.mesh.android.ui.screens.NetworkScreen
import org.mesh.android.ui.screens.OnboardingScreen
import org.mesh.android.ui.screens.RequestScreen
import org.mesh.android.ui.screens.SafetyNumberScreen
import org.mesh.android.ui.screens.SearchScreen
import org.mesh.android.ui.screens.SendToScreen
import org.mesh.android.ui.screens.SettingsScreen
import org.mesh.android.ui.screens.BackupScreen
import org.mesh.android.ui.screens.UseNodeScreen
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
import androidx.navigation.NamedNavArgument
import androidx.navigation.NavBackStackEntry
import androidx.navigation.NavGraphBuilder

object Routes {
    const val ONBOARDING = "onboarding"
    const val CHATS = "chats"
    const val CONTACTS = "contacts"
    const val NETWORK = "network"
    const val ADD = "add"
    const val SETTINGS = "settings"
    const val BACKUP = "backup"
    const val USE_NODE = "use-node"
    const val NODE_SETUP = "node-setup"
    const val NODE_STATUS = "node-status"
    const val SEND_TO = "send-to"
    const val ARCHIVED = "archived"
    /** [at]: a message to show first. */
    fun chat(id: Long, at: String? = null) = "chat/$id" + if (at == null) "" else "?at=$at"
    /** In one chat (a contact, or [groupKey] for a group), or in all of them. */
    fun search(chat: Long? = null) = "search?chat=${chat ?: 0L}"
    fun request(id: Long) = "request/$id"
    fun contact(id: Long) = "contact/$id"
    fun safety(id: Long) = "safety/$id"
    fun scan(mode: ScanMode, contact: Long = 0) = "scan/${mode.name}/$contact"
    fun media(contact: Long, message: String) = "media/$contact/$message"
    const val NEW_GROUP = "new-group"
    fun group(id: Long, at: String? = null) = "group/$id" + if (at == null) "" else "?at=$at"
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
    // Opening a photo or turning the phone starts the screen over: go as far
    // back as before, so that it can find its place again (KeepPlace).
    var oldest by rememberSaveable(key) { mutableStateOf<String?>(null) }
    val window = remember(key) {
        ChatWindow(
            loadPage = { before, limit -> repo.io { this.page(before, limit.toUInt()) } },
            loadFrom = { fromId, limit -> repo.io { this.from(fromId, limit.toUInt()) } },
            start = oldest,
        )
    }
    LaunchedEffect(window) {
        snapshotFlow { window.messages.firstOrNull()?.id }.collect { if (it != null) oldest = it }
    }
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
    val chatArgs = idArg + navArgument("at") { type = NavType.StringType; nullable = true; defaultValue = null }

    // A tapped notification names a chat (or a contact request) to open.
    val pending by repo.pendingChat.collectAsState()
    LaunchedEffect(pending) {
        val id = pending ?: return@LaunchedEffect
        val route = if (repo.me.value == null) null else attempt {
            if (id < 0) {
                // A group (negative key, see groupKey).
                val g = repo.io { group(-id) }
                if (g.status == GroupStatus.INVITED) Routes.groupInvite(g.id) else Routes.group(g.id)
            } else {
                val c = repo.io { contact(id) }
                if (c.status == ContactStatus.REQUEST) Routes.request(id) else Routes.chat(id)
            }
        }.getOrNull()
        if (route != null) nav.navigate(route) { launchSingleTop = true }
        // Last: this changes `pending`, which cancels what still runs here.
        repo.chatShown(id)
    }

    // A message to forward, or something shared from another app: pick the chats.
    val toSend by repo.toSend.collectAsState()
    LaunchedEffect(toSend) {
        if (toSend == null) return@LaunchedEffect
        // Nobody to send to before there is an identity, or on a dedicated node.
        if (repo.me.value == null) repo.sendDone() else nav.navigate(Routes.SEND_TO) { launchSingleTop = true }
    }

    NavHost(nav, startDestination = start, modifier = Modifier.fillMaxSize().background(Mesh.Ground)) {
        screen(Routes.ONBOARDING) {
            OnboardingScreen(repo, onDone = {
                nav.navigate(Routes.CHATS) { popUpTo(Routes.ONBOARDING) { inclusive = true } }
            }, onUseAsNode = { nav.navigate(Routes.NODE_SETUP) })
        }
        screen(Routes.CHATS) { TopLevel(nav, Routes.CHATS) { ChatsScreen(repo, nav) } }
        screen(Routes.CONTACTS) { TopLevel(nav, Routes.CONTACTS) { ContactsScreen(repo, nav) } }
        screen(Routes.NETWORK) { TopLevel(nav, Routes.NETWORK) { NetworkScreen(repo, nav) } }
        screen(Routes.ADD) { AddContactScreen(repo, nav) }
        screen("chat/{id}?at={at}", chatArgs) {
            val id = it.arguments!!.getLong("id")
            DisposableEffect(id) {
                repo.chatOpened(id)
                onDispose { repo.chatClosed(id) }
            }
            // A tapped notification swaps the id in place: without the key,
            // a draft for one person would stay in the box and go to the next.
            key(id) { ConversationScreen(repo, nav, id, it.arguments!!.getString("at")) }
            AskNotificationsOnce(repo)
        }
        screen(Routes.ARCHIVED) { ArchivedScreen(repo, nav) }
        screen("search?chat={chat}", listOf(navArgument("chat") { type = NavType.LongType; defaultValue = 0L })) {
            SearchScreen(repo, nav, it.arguments!!.getLong("chat").takeIf { c -> c != 0L })
        }
        screen(Routes.SEND_TO) { SendToScreen(repo, nav) }
        screen(Routes.NEW_GROUP) { NewGroupScreen(repo, nav) }
        screen("group/{id}?at={at}", chatArgs) {
            val id = it.arguments!!.getLong("id")
            DisposableEffect(id) {
                repo.chatOpened(groupKey(id))
                onDispose { repo.chatClosed(groupKey(id)) }
            }
            key(id) { GroupConversationScreen(repo, nav, id, it.arguments!!.getString("at")) }
            AskNotificationsOnce(repo)
        }
        screen("group-info/{id}", idArg) { GroupInfoScreen(repo, nav, it.arguments!!.getLong("id")) }
        screen("group-invite/{id}", idArg) {
            val id = it.arguments!!.getLong("id")
            key(id) { GroupInviteScreen(repo, nav, id) }
        }
        screen("group-add/{id}", idArg) { AddGroupMembersScreen(repo, nav, it.arguments!!.getLong("id")) }
        screen(Routes.SETTINGS) { SettingsScreen(repo, nav) }
        screen(Routes.BACKUP) { BackupScreen(repo, nav) }
        screen(Routes.USE_NODE) { UseNodeScreen(repo, nav) }
        screen(Routes.NODE_SETUP) { NodeSetupScreen(repo, nav) }
        screen(Routes.NODE_STATUS) { NodeStatusScreen(repo, nav) }
        screen("request/{id}", idArg) {
            val id = it.arguments!!.getLong("id")
            key(id) { RequestScreen(repo, nav, id) }
        }
        screen("contact/{id}", idArg) { ContactInfoScreen(repo, nav, it.arguments!!.getLong("id")) }
        screen("safety/{id}", idArg) { SafetyNumberScreen(repo, nav, it.arguments!!.getLong("id")) }
        // Full-screen pictures reach under the bars; their buttons keep clear by themselves.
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
 * A screen that keeps clear of what lies beside it when the phone is turned:
 * the navigation buttons and the camera's cutout.
 */
private fun NavGraphBuilder.screen(
    route: String,
    arguments: List<NamedNavArgument> = emptyList(),
    content: @Composable (NavBackStackEntry) -> Unit,
) = composable(route, arguments) { entry ->
    Box(Modifier.fillMaxSize().windowInsetsPadding(WindowInsets.safeDrawing.only(WindowInsetsSides.Horizontal))) { content(entry) }
}

/**
 * Ask once for notifications (API 33+), in the first chat somebody opens:
 * without them the answer to what they write there would come silently. The
 * card in Chats asks too, for who comes there first: after an answer to that,
 * "Not now" included, it isn't asked here. Screen 14 offers it again.
 */
@Composable
private fun AskNotificationsOnce(repo: MeshRepository) {
    val ask = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { }
    val canSee = rememberUserCanSee(repo)
    LaunchedEffect(canSee) {
        if (!canSee || Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU || !repo.canAskNotifications()) return@LaunchedEffect
        if (repo.settings.backgroundPutOff.value != 0L) return@LaunchedEffect
        // The chat opens together with the share sheet for our code: stay out of its way until it is gone.
        delay(1_000)
        repo.settings.askedNotifications = true
        ask.launch(Manifest.permission.POST_NOTIFICATIONS)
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

/**
 * Switch to a tab. Links to a tab from inside another one (the connection
 * strip, say) must use this too, not a plain navigate.
 *
 * Chats is the bottom of the back stack, so going there is going back.
 * Navigating to it with `restoreState` would restore whatever was opened on
 * top of it last: after the strip opened Network, the Chats tab led straight
 * back to Network.
 */
internal fun go(nav: NavHostController, route: String) {
    if (route == Routes.CHATS) {
        val back = nav.popBackStack(Routes.CHATS, inclusive = false, saveState = true)
        // False also when Chats is already showing: then there is nothing to do.
        if (!back && nav.currentDestination?.route != Routes.CHATS) {
            nav.navigate(Routes.CHATS) { launchSingleTop = true }
        }
        return
    }
    nav.navigate(route) {
        popUpTo(Routes.CHATS) { saveState = true }
        launchSingleTop = true
        restoreState = true
    }
}

@Composable
private fun Tab(icon: ImageVector, label: String, selected: Boolean, onClick: () -> Unit) {
    val color = if (selected) Mesh.TealDark else Mesh.Muted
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
