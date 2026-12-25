package ai.caudra.android

import ai.caudra.android.network.Server
import ai.caudra.android.network.Session
import ai.caudra.android.network.vault
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.ShortcutInfo
import android.content.pm.ShortcutManager
import android.graphics.drawable.Icon
import android.os.Build
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.filter

internal const val NEW_SESSION = "new-session"
internal const val REPEAT = "repeat"
internal const val INCOGNITO = "incognito"
internal const val SHORTCUT_ID = "shortcutId"
private const val SHARE_CATEGORY = "ai.caudra.android.category.SHARE_TO_CHAT"
private const val RECENT_CHATS = 3
private const val LABEL_LIMIT = 48
private val spacing = Regex("[\\s\\p{Cc}\\p{Z}\\u202A-\\u202E\\u2066-\\u2069]+")
private val sessionId = Regex("[a-zA-Z0-9_-]{1,128}")

internal val Context.shortcutAction get() = "$packageName.SHORTCUT"

/** What a new session does as soon as it shows. */
internal enum class Begin {
    Typing, Repeat, Incognito;

    companion object {
        fun of(shortcut: String): Begin? = when (shortcut) {
            NEW_SESSION -> Typing
            REPEAT -> Repeat
            INCOGNITO -> Incognito
            else -> null
        }
    }
}

internal data class ChatShortcut(val id: String, val label: String)

internal fun Context.shortcutIntent(id: String): Intent =
    Intent(this, MainActivity::class.java).setAction(shortcutAction).putExtra(SHORTCUT_ID, id)

/** Opens a shortcut from the home screen or the notification shade. */
internal fun Context.pendingShortcut(id: String): PendingIntent =
    PendingIntent.getActivity(this, id.hashCode(), shortcutIntent(id), PendingIntent.FLAG_IMMUTABLE)

private fun Session.shortcutId(server: Server) = "${server.id}/$key"

internal fun HubState.recentShortcuts(): List<ChatShortcut> {
    val server = active ?: return emptyList()
    val recent = sessions.orEmpty().sortedByDescending { it.updated }.asSequence()
        .filter { sessionId.matches(it.id) }.distinctBy { it.key }
        .take(RECENT_CHATS).map { row ->
            val label = row.title.take(LABEL_LIMIT).trimEnd { it.isHighSurrogate() }.replace(spacing, " ").trim()
            ChatShortcut(row.shortcutId(server), label.ifBlank { row.id.take(LABEL_LIMIT) })
        }.toList()
    return recent.mapIndexed { index, chat ->
        if (recent.count { it.label == chat.label } == 1) chat else chat.copy(label = "${index + 1}. ${chat.label}")
    }
}

internal fun HubState.shortcutSession(id: String): Session? {
    val server = active ?: return null
    return sessions?.find { it.shortcutId(server) == id && sessionId.matches(it.id) }
}

internal suspend fun Context.publishShortcuts(state: Flow<HubState>) {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.N_MR1) return
    val manager = getSystemService(ShortcutManager::class.java) ?: return
    val start = ChatShortcut(NEW_SESSION, getString(R.string.new_session))
    state.filter { it.ready }.distinctUntilChanged { previous, current ->
        previous.active == current.active && previous.sessions == current.sessions
    }.combine(vault.access) { hub, access -> if (access.enabled) emptyList() else hub.recentShortcuts() }.distinctUntilChanged().collect { chats ->
        try {
            val entries = (listOf(start) + chats).take(manager.maxShortcutCountPerActivity)
            val stale = manager.dynamicShortcuts.map { it.id } - entries.map { it.id }.toSet()
            if (stale.isNotEmpty()) manager.removeDynamicShortcuts(stale)
            manager.dynamicShortcuts = entries.mapIndexed { rank, entry ->
                val icon = if (entry == start) R.drawable.shortcut_new else R.drawable.shortcut_chat
                val builder = ShortcutInfo.Builder(this, entry.id).setIntent(shortcutIntent(entry.id)).setShortLabel(entry.label).setRank(rank)
                    .setIcon(Icon.createWithResource(this, icon))
                if (entry != start) builder.setCategories(setOf(SHARE_CATEGORY))
                builder.build()
            }
        } catch (_: RuntimeException) {
            return@collect
        }
    }
}
