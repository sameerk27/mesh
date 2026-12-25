package org.mesh.android.core

import android.content.Context
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import org.mesh.ffi.MediaItem

/** When to download a kind of media without being asked (§8.3 step 4). */
enum class AutoDownload(val label: String) {
    NEVER("Never"),
    WIFI("Wi-Fi only"),
    ALWAYS("Wi-Fi and mobile data");

    fun allows(net: NetKind): Boolean = when (this) {
        NEVER -> false
        WIFI -> net == NetKind.WIFI
        ALWAYS -> net != NetKind.NONE
    }
}

data class MediaRules(
    /** Voice messages, too: they are small, and nobody wants to wait for one. */
    val images: AutoDownload = AutoDownload.ALWAYS,
    val videos: AutoDownload = AutoDownload.WIFI,
    val files: AutoDownload = AutoDownload.NEVER,
) {
    fun allows(m: MediaItem, net: NetKind): Boolean {
        val rule = when {
            m.mime.startsWith("image/") || m.isVoice -> images
            m.mime.startsWith("video/") -> videos
            else -> files
        }
        return rule.allows(net)
    }
}

/** The user's auto-download rules, kept in plain preferences (they hold no secrets). */
class MediaRulesStore(context: Context) {
    private val prefs = context.getSharedPreferences("media_rules", Context.MODE_PRIVATE)
    private val _rules = MutableStateFlow(load())
    val rules: StateFlow<MediaRules> = _rules.asStateFlow()

    private fun read(key: String, default: AutoDownload) =
        runCatching { AutoDownload.valueOf(prefs.getString(key, null) ?: default.name) }.getOrDefault(default)

    private fun load() = MediaRules().let {
        MediaRules(read("images", it.images), read("videos", it.videos), read("files", it.files))
    }

    fun set(rules: MediaRules) {
        prefs.edit()
            .putString("images", rules.images.name)
            .putString("videos", rules.videos.name)
            .putString("files", rules.files.name)
            .apply()
        _rules.value = rules
    }
}
