package ai.caudra.android.notifications

import ai.caudra.android.HubProfiles
import ai.caudra.android.LockLifecycle
import ai.caudra.android.PhonePreferences
import ai.caudra.android.TodoProgress
import ai.caudra.android.chat.TodoState
import ai.caudra.android.label
import ai.caudra.android.network.EncryptedFile
import ai.caudra.android.network.PairingVault
import ai.caudra.android.network.vault
import ai.caudra.push.EXTRA_INSTANCE
import ai.caudra.push.EXTRA_PATH
import ai.caudra.push.LIVE_CHANNEL
import ai.caudra.push.LiveCards
import ai.caudra.push.LivePresentation
import ai.caudra.push.LiveSnapshot
import ai.caudra.push.LiveState
import ai.caudra.push.LiveStore
import ai.caudra.push.Previews
import ai.caudra.push.PushNotifications
import ai.caudra.push.PushOpenActivity
import ai.caudra.push.Unfollow
import ai.caudra.push.cardText
import ai.caudra.push.caudraIcon
import ai.caudra.push.encodeUnfollows
import ai.caudra.push.liveTag
import ai.caudra.push.notificationPreview
import ai.caudra.push.notificationPreviews
import ai.caudra.push.parseLive
import ai.caudra.push.parseUnfollows
import ai.caudra.push.post
import ai.caudra.push.registerCategories
import ai.caudra.push.timedOut
import ai.caudra.push.timeoutMillis
import android.app.Application
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.graphics.Typeface
import android.os.Build
import android.text.TextPaint
import android.text.TextUtils
import android.text.style.TtsSpan
import android.util.Log
import android.util.TypedValue
import androidx.annotation.RequiresApi
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.text.bold
import androidx.core.text.buildSpannedString
import androidx.core.text.inSpans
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
private const val STEP_SLOTS = 8
private const val SHADE_TEXT_SP = 14f
private const val SHADE_INSETS_DP = 136
private const val MAX_LINE_DP = 300
private const val ACTION_DP = 112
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

private fun TodoProgress.markers() = buildString {
    val visible = window(STEP_SLOTS)
    if (first + visible.first > 0) append('…')
    for (index in visible) append(when (items[index].state) {
        TodoState.Done -> '●'
        TodoState.Active -> '▶'
        TodoState.Pending -> '○'
        TodoState.Cancelled -> '×'
    })
    if (first + visible.last + 1 < total) append('…')
}

private fun TextPaint.fit(text: String, width: Float, action: Boolean = false): String {
    val line = text.replace(whitespace, " ").trim()
    val clipped = TextUtils.ellipsize(line, this, width, TextUtils.TruncateAt.END).toString()
    if (clipped == line) return line
    val boundary = clipped.lastIndexOf(' ')
    if (action && boundary > 0) return clipped.take(boundary)
    return if (boundary > clipped.length / 2) clipped.take(boundary) + "…" else clipped
}

private class Shade(context: Context, shown: List<TrackedSession>, hideTitles: Boolean) {
    private val metrics = context.resources.displayMetrics
    private val width = minOf(metrics.widthPixels - SHADE_INSETS_DP * metrics.density, MAX_LINE_DP * metrics.density)
    private val paint = TextPaint().apply { textSize = TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_SP, SHADE_TEXT_SP, metrics) }
    private val heading = TextPaint(paint).apply { typeface = Typeface.DEFAULT_BOLD }
    private val names = shown.map { if (hideTitles) it.text.publicTitle else notificationPreview(it.text.title).toString() }
    private val labels = names.map { heading.fit(it, minOf(ACTION_DP * metrics.density, width / 2), action = true) }
    private val numbered = hideTitles || labels.any { it.isBlank() } || labels.first().equals(labels.last(), ignoreCase = true)

    fun action(index: Int) = if (numbered) "Open ${index + 1}" else labels[index]

    val summary = buildSpannedString {
        shown.forEachIndexed { index, item ->
            if (index > 0) append('\n')
            val name = if (numbered) "${index + 1}. ${names[index]}" else names[index]
            val review = if (item.waiting && !hideTitles) " · Review" else ""
            val todos = item.snapshot.todos
            val progress = item.progress
            val step = progress?.current
            val focus = progress?.focus ?: todos?.focus?.takeIf { it in 0 until todos.total }
            val position = if (todos != null && focus != null) {
                val count = "${focus + 1}/${todos.total}"
                val label = if (step?.state == TodoState.Pending) "Next" else "Step"
                val full = " · $label $count"
                if (heading.measureText(name) + paint.measureText(review + full) <= width) full else " · $count"
            } else ""
            val suffix = review + position
            bold { append(heading.fit(name, width - paint.measureText(suffix))) }
            append(suffix)
            if (progress != null && step != null) {
                val marks = progress.markers()
                append('\n')
                val spoken = TtsSpan.TextBuilder("${progress.done} of ${progress.total} done").build()
                inSpans(spoken) { append(marks) }
                val available = width - paint.measureText("$marks  ")
                val line = notificationPreview(step.text)
                append("  ").append(if (line is String) paint.fit(line, available) else TextUtils.ellipsize(line, paint, available, TextUtils.TruncateAt.END))
            } else if (todos != null) {
                append("\n${todos.done} of ${todos.total} done")
            } else {
                val activity = item.text.subText ?: item.text.publicTitle.takeUnless { hideTitles }
                if (activity != null) append('\n').append(paint.fit(activity, width))
            }
        }
    }
}

class TrackerApplication : Application(), LivePresentation {
    internal val phone by lazy { PhonePreferences(this) }
    internal val vault by lazy { PairingVault(this) }
    internal val protection by lazy { LockLifecycle(vault) }

    override fun onCreate() {
        super.onCreate()
        if (Build.VERSION.SDK_INT >= 26) getSystemService(NotificationManager::class.java).registerCategories()
    }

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
        val previews = context.notificationPreviews
        val active = active(store, entries, now, countsOnly = previews != Previews.Full)
        cache.write(JSONArray(active.map { it.second }))
        changes.value++
        val manager = context.getSystemService(NotificationManager::class.java)
        val sessions = active.map { it.first }
        val allowed = manager.canPostPromotedNotifications()
        if (allowed && sessions.size > 1) {
            if (!PushNotifications.permitted(context) || !combine(context, sessions, now, hideTitles = previews == Previews.Hidden)) return false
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
    private fun combine(context: Context, sessions: List<TrackedSession>, now: Long, hideTitles: Boolean): Boolean {
        val waiting = sessions.count { it.waiting }
        val title = "${sessions.size} active sessions"
        val text = if (waiting > 0) "$waiting waiting for you" else "All working"
        val shown = sessions.take(SHADE_SESSIONS)
        val more = sessions.size - shown.size
        val shade = Shade(context, shown, hideTitles)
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
            .setStyle(NotificationCompat.BigTextStyle().bigText(shade.summary))
            .setSubText(header.ifEmpty { null })
            .setRequestPromotedOngoing(true).setShortCriticalText(if (waiting > 0) "Review" else "${sessions.size} live")
            .setContentIntent(open)
            .setDeleteIntent(PendingIntent.getBroadcast(context, 0, swipe, PendingIntent.FLAG_IMMUTABLE))
            .setTimeoutAfter(timeoutMillis(earliest, now))
        shown.forEachIndexed { index, item ->
            if (item.routeMatches) {
                card.addAction(0, shade.action(index), PushNotifications.openIntent(context, item.snapshot.url, item.instance))
            }
        }
        return NotificationManagerCompat.from(context).post(ACTIVE_TAG, card)
    }

    fun sessions(context: Context): Flow<List<TrackedSession>> = flow {
        val profiles = HubProfiles(context)
        val servers = runCatching { context.vault.read().map { profiles.display(it.server) } }.getOrDefault(emptyList())
        val labels = servers.associate { it.id to it.label(servers) }
        val store = LiveStore(context)
        while (true) {
            val revision = changes.value
            val now = System.currentTimeMillis()
            val items = synchronized(this@TrackerDeck) {
                active(store, saved(file(context)), now, store.previews != Previews.Full).map { (item, _) -> item.copy(computer = labels[item.instance]) }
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
