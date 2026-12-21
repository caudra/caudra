package ai.caudra.android.notifications

import ai.caudra.android.TodoProgress
import ai.caudra.android.label
import ai.caudra.android.network.EncryptedFile
import ai.caudra.android.network.EncryptedStore
import ai.caudra.push.EXTRA_INSTANCE
import ai.caudra.push.EXTRA_PATH
import ai.caudra.push.LIVE_CHANNEL
import ai.caudra.push.LiveCards
import ai.caudra.push.LivePresentation
import ai.caudra.push.LiveSnapshot
import ai.caudra.push.LiveState
import ai.caudra.push.LiveStore
import ai.caudra.push.PushNotifications
import ai.caudra.push.PushOpenActivity
import ai.caudra.push.Unfollow
import ai.caudra.push.cardText
import ai.caudra.push.caudraIcon
import ai.caudra.push.encodeUnfollows
import ai.caudra.push.liveTag
import ai.caudra.push.parseLive
import ai.caudra.push.parseUnfollows
import ai.caudra.push.post
import ai.caudra.push.timedOut
import ai.caudra.push.timeoutMillis
import android.app.Application
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.os.Build
import android.util.Log
import androidx.annotation.RequiresApi
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.text.bold
import androidx.core.text.buildSpannedString
import java.util.UUID
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.flow.flowOn
import kotlinx.coroutines.withTimeoutOrNull
import org.json.JSONArray
import org.json.JSONObject

internal const val ACTIVE_TAG = "caudra.live.active"
private const val MEMBERS = "members"
private const val EXPIRES = "expires"
private const val INSTANCE = "instance"
private const val PAYLOAD = "payload"
private const val LOG = "CaudraLive"
private const val SHADE_SESSIONS = 2
private const val TITLE_CHARS = 24
private const val STEP_CHARS = 29
private val whitespace = Regex("[\\s\\p{Z}]+")

internal data class TrackedSession(
    val instance: String,
    val snapshot: LiveSnapshot,
    val computer: String? = null,
    val progress: TodoProgress? = null,
) {
    val waiting get() = snapshot.state == LiveState.BLOCKED
    val text get() = cardText(snapshot, countsOnly = true)
    val follow get() = Unfollow(instance, snapshot.node, snapshot.session, snapshot.generation)
    val routeMatches get() = notificationTarget(snapshot.url) == NotificationTarget.Chat(snapshot.node, snapshot.session)
}

private fun String.compact(limit: Int): String {
    val line = replace(whitespace, " ").trim()
    if (line.codePointCount(0, line.length) <= limit) return line
    val end = line.offsetByCodePoints(0, limit - 1)
    val boundary = line.lastIndexOf(' ', end).takeIf { it >= end / 2 } ?: end
    return line.substring(0, boundary) + "…"
}

private fun shadeText(shown: List<TrackedSession>, countsOnly: Boolean) = buildSpannedString {
    shown.forEachIndexed { index, item ->
        if (index > 0) append('\n')
        val text = item.text
        bold {
            append("${index + 1}. ")
            append(if (countsOnly) text.publicTitle else text.title.compact(TITLE_CHARS))
        }
        if (item.waiting && !countsOnly) append(" · Review")
        val todos = item.snapshot.todos
        if (todos != null) {
            append("\n${todos.done}/${todos.total} done")
            val step = item.progress?.current
            if (step != null) append(" · ${step.text.compact(STEP_CHARS)}")
            else todos.focus?.let { append(" · Step ${it + 1}") }
        } else {
            val activity = text.subText ?: text.publicTitle.takeUnless { countsOnly }
            if (activity != null) append("\n$activity")
        }
    }
}

class TrackerApplication : Application(), LivePresentation {
    override fun presentLive(instance: String, payload: JSONObject?): Boolean {
        if (Build.VERSION.SDK_INT < 36) return false
        return try {
            TrackerDeck.present(this, instance, payload)
        } catch (_: Exception) {
            Log.w(LOG, "Could not combine live updates")
            false
        }
    }
}

internal object TrackerDeck {
    private val changes = MutableStateFlow(0L)
    private fun file(context: Context) = EncryptedFile(context, "trackers.v1")

    private fun saved(cache: EncryptedFile): JSONArray = try {
        cache.read()
    } catch (_: Exception) {
        Log.w(LOG, "Could not read saved live updates")
        JSONArray()
    }

    private fun current(store: LiveStore, item: TrackedSession, now: Long): Boolean {
        val snapshot = item.snapshot
        val record = store.record(item.instance, snapshot.node, snapshot.session) ?: return false
        return record.following && record.generation == snapshot.generation && record.rev == snapshot.rev &&
            timeoutMillis(snapshot, now) > 0
    }

    private fun active(store: LiveStore, entries: JSONArray, now: Long, countsOnly: Boolean): List<Pair<TrackedSession, JSONObject>> {
        return (0 until entries.length()).mapNotNull { index ->
            val entry = entries.getJSONObject(index)
            val payload = entry.getJSONObject(PAYLOAD)
            val snapshot = parseLive(payload) ?: return@mapNotNull null
            val progress = if (countsOnly) null else TodoProgress.fromSummary(payload.optJSONObject("todos"))?.active
            val item = TrackedSession(entry.getString(INSTANCE), snapshot, progress = progress)
            if (current(store, item, now)) item to entry else null
        }.sortedByDescending { it.first.waiting }
    }

    @RequiresApi(36)
    @Synchronized fun present(context: Context, instance: String, payload: JSONObject?): Boolean {
        val cache = file(context)
        val entries = saved(cache)
        val previous = entries.length()
        if (previous == 0 && payload == null) return false
        if (payload != null) {
            val position = (0 until previous).firstOrNull { index ->
                val entry = entries.getJSONObject(index)
                val old = entry.getJSONObject(PAYLOAD)
                entry.getString(INSTANCE) == instance && old.getString("node") == payload.getString("node") &&
                    old.getString("session") == payload.getString("session")
            }
            entries.put(position ?: previous, JSONObject().put(INSTANCE, instance).put(PAYLOAD, payload))
        }
        val now = System.currentTimeMillis()
        val store = LiveStore(context)
        val countsOnly = store.countsOnly
        val active = active(store, entries, now, countsOnly)
        cache.write(JSONArray(active.map { it.second }))
        changes.value++
        val manager = context.getSystemService(NotificationManager::class.java)
        val sessions = active.map { it.first }
        val allowed = manager.canPostPromotedNotifications()
        if (allowed && sessions.size > 1) {
            if (!PushNotifications.permitted(context) || !combine(context, sessions, now, countsOnly)) return false
            for ((owner, snapshot) in sessions) {
                manager.cancel(liveTag(owner, snapshot.node, snapshot.session), 0)
            }
            for (owner in sessions.map { it.instance }.distinct()) manager.cancel("$owner:live:summary", 0)
            return true
        }
        val restoring = previous > 1 && (allowed || manager.activeNotifications.any { it.tag == ACTIVE_TAG })
        if (!restoring) return false
        manager.cancel(ACTIVE_TAG, 0)
        if (PushNotifications.permitted(context)) {
            for ((owner, snapshots) in sessions.groupBy({ it.instance }, { it.snapshot })) {
                LiveCards.postDetails(context, owner, snapshots)
            }
        }
        return true
    }

    @RequiresApi(36)
    private fun combine(context: Context, sessions: List<TrackedSession>, now: Long, countsOnly: Boolean): Boolean {
        val waiting = sessions.count { it.waiting }
        val title = "${sessions.size} active sessions"
        val text = if (waiting > 0) "$waiting waiting for you" else "All working"
        val shown = sessions.take(SHADE_SESSIONS)
        val more = sessions.size - shown.size
        val summary = shadeText(shown, countsOnly)
        val header = listOfNotNull(text.takeIf { waiting > 0 }, "+$more more".takeIf { more > 0 }).joinToString(" · ")
        val earliest = sessions.minBy { it.snapshot.expires }.snapshot
        val open = PendingIntent.getActivity(context, 0, Intent(context, ActiveSessionsActivity::class.java), PendingIntent.FLAG_IMMUTABLE)
        val swipe = Intent(context, TrackerDismissReceiver::class.java)
            .setIdentifier(UUID.randomUUID().toString())
            .putExtra(MEMBERS, encodeUnfollows(sessions.map { it.follow }))
            .putExtra(EXPIRES, earliest.expires)
        val public = NotificationCompat.Builder(context, LIVE_CHANNEL).caudraIcon(context)
            .setContentTitle(title).setContentText(text).build()
        val card = NotificationCompat.Builder(context, LIVE_CHANNEL).caudraIcon(context)
            .setContentTitle(title).setContentText(text)
            .setCategory(NotificationCompat.CATEGORY_PROGRESS)
            .setOngoing(true).setOnlyAlertOnce(true).setShowWhen(false)
            .setVisibility(NotificationCompat.VISIBILITY_PRIVATE).setPublicVersion(public)
            .setStyle(NotificationCompat.BigTextStyle().bigText(summary))
            .setSubText(header.ifEmpty { null })
            .setRequestPromotedOngoing(true).setShortCriticalText(if (waiting > 0) "Review" else "${sessions.size} live")
            .setContentIntent(open)
            .setDeleteIntent(PendingIntent.getBroadcast(context, 0, swipe, PendingIntent.FLAG_IMMUTABLE))
            .setTimeoutAfter(timeoutMillis(earliest, now))
        shown.forEachIndexed { index, item ->
            if (item.routeMatches) {
                card.addAction(0, "Open ${index + 1}", PushNotifications.openIntent(context, item.snapshot.url, item.instance))
            }
        }
        return NotificationManagerCompat.from(context).post(ACTIVE_TAG, card)
    }

    fun sessions(context: Context): Flow<List<TrackedSession>> = flow {
        val servers = runCatching { EncryptedStore(context).read().map { it.server } }.getOrDefault(emptyList())
        val labels = servers.associate { it.id to it.label(servers) }
        val store = LiveStore(context)
        while (true) {
            val revision = changes.value
            val now = System.currentTimeMillis()
            val items = synchronized(this@TrackerDeck) {
                active(store, saved(file(context)), now, store.countsOnly).map { (item, _) -> item.copy(computer = labels[item.instance]) }
            }
            emit(items)
            val lifetime = items.minOfOrNull { timeoutMillis(it.snapshot, now) } ?: Long.MAX_VALUE
            withTimeoutOrNull(lifetime) { changes.first { it != revision } }
        }
    }.flowOn(Dispatchers.IO)

    fun review(context: Context, item: TrackedSession): Boolean {
        val snapshot = item.snapshot
        if (!item.routeMatches) return false
        if (!current(LiveStore(context), item, System.currentTimeMillis())) return false
        val open = Intent(context, PushOpenActivity::class.java)
            .putExtra(EXTRA_PATH, snapshot.url)
            .putExtra(EXTRA_INSTANCE, item.instance)
        context.startActivity(open)
        return true
    }

    fun unpin(context: Context, item: TrackedSession) {
        LiveCards.dismiss(context, listOf(item.follow))
    }
}

class TrackerDismissReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val members = parseUnfollows(intent.getStringExtra(MEMBERS))
        if (members.isEmpty()) return
        if (timedOut(intent.getLongExtra(EXPIRES, 0), System.currentTimeMillis())) {
            LiveCards.expired(context, members.first().instance)
        } else {
            LiveCards.dismiss(context, members)
        }
    }
}
