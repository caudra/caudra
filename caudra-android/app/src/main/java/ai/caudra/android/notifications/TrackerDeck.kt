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

internal data class TrackedSession(
    val instance: String,
    val snapshot: LiveSnapshot,
    val computer: String? = null,
    val progress: TodoProgress? = null,
) {
    val waiting get() = snapshot.state == LiveState.BLOCKED
    val text get() = cardText(snapshot, countsOnly = true)
    val follow get() = Unfollow(instance, snapshot.node, snapshot.session, snapshot.generation)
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

    private fun active(context: Context, entries: JSONArray, now: Long): List<Pair<TrackedSession, JSONObject>> {
        val store = LiveStore(context)
        return (0 until entries.length()).mapNotNull { index ->
            val entry = entries.getJSONObject(index)
            val snapshot = parseLive(entry.getJSONObject(PAYLOAD)) ?: return@mapNotNull null
            val item = TrackedSession(entry.getString(INSTANCE), snapshot)
            if (current(store, item, now)) item to entry else null
        }.sortedByDescending { it.first.waiting }
    }

    @RequiresApi(36)
    @Synchronized fun present(context: Context, instance: String, payload: JSONObject?): Boolean {
        val cache = file(context)
        val entries = saved(cache)
        val previous = entries.length()
        if (previous == 0 && payload == null) return false
        if (payload != null) entries.put(JSONObject().put(INSTANCE, instance).put(PAYLOAD, payload))
        val now = System.currentTimeMillis()
        val active = active(context, entries, now)
        cache.write(JSONArray(active.map { it.second }))
        changes.value++
        val manager = context.getSystemService(NotificationManager::class.java)
        val sessions = active.map { it.first }
        val allowed = manager.canPostPromotedNotifications()
        if (allowed && sessions.size > 1) {
            if (!PushNotifications.permitted(context) || !combine(context, sessions, now)) return false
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
    private fun combine(context: Context, sessions: List<TrackedSession>, now: Long): Boolean {
        val waiting = sessions.count { it.waiting }
        val title = "${sessions.size} active sessions"
        val text = if (waiting > 0) "$waiting waiting for you" else "All working"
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
            .setStyle(LiveCards.progressStyle(context, null))
            .setRequestPromotedOngoing(true).setShortCriticalText(if (waiting > 0) "Review" else "${sessions.size} live")
            .setContentIntent(open)
            .setDeleteIntent(PendingIntent.getBroadcast(context, 0, swipe, PendingIntent.FLAG_IMMUTABLE))
            .setTimeoutAfter(timeoutMillis(earliest, now))
        return NotificationManagerCompat.from(context).post(ACTIVE_TAG, card)
    }

    fun sessions(context: Context): Flow<List<TrackedSession>> = flow {
        val servers = runCatching { EncryptedStore(context).read().map { it.server } }.getOrDefault(emptyList())
        val labels = servers.associate { it.id to it.label(servers) }
        val store = LiveStore(context)
        while (true) {
            val revision = changes.value
            val now = System.currentTimeMillis()
            val entries = synchronized(this@TrackerDeck) { active(context, saved(file(context)), now) }
            val countsOnly = store.countsOnly
            val items = entries.map { (item, entry) ->
                val progress = if (countsOnly) null else TodoProgress.fromSummary(entry.getJSONObject(PAYLOAD).optJSONObject("todos"))
                item.copy(computer = labels[item.instance], progress = progress?.active)
            }
            emit(items)
            val lifetime = items.minOfOrNull { timeoutMillis(it.snapshot, now) } ?: Long.MAX_VALUE
            withTimeoutOrNull(lifetime) { changes.first { it != revision } }
        }
    }.flowOn(Dispatchers.IO)

    fun review(context: Context, item: TrackedSession): Boolean {
        val snapshot = item.snapshot
        val target = notificationTarget(snapshot.url)
        if (target != NotificationTarget.Chat(snapshot.node, snapshot.session)) return false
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
