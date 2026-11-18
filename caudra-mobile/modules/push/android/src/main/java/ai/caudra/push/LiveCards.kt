package ai.caudra.push

import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.graphics.Color
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.graphics.drawable.IconCompat
import androidx.core.os.bundleOf
import org.json.JSONArray
import org.json.JSONObject

private const val TAG = "CaudraLive"
private const val CHANNEL = "caudra.live"
private const val CHANNEL_NAME = "Live progress"
private const val NOTIFICATION_ID = 0
private const val UNFOLLOWS = "live.unfollows"
private const val FOLLOW_TURNS = "live.followTurns"
private const val COUNTS_ONLY = "live.countsOnly"
private const val ACTION_UNPIN = "ai.caudra.push.live.UNPIN"
private const val ACTION_SWIPED = "ai.caudra.push.live.SWIPED"
private const val UNPIN_REQUEST = 1
private const val SWIPED_REQUEST = 2
private const val EXTRA_NODE = "ai.caudra.push.NODE"
private const val EXTRA_SESSION = "ai.caudra.push.SESSION"
private const val EXTRA_GENERATION = "ai.caudra.push.GENERATION"
private const val DISMISS_SCHEME = "caudra-live"
private const val REVIEW = "Review"
private const val UNPIN = "Unpin"
private const val MILLIS_PER_SECOND = 1000L
private val SEGMENT_COLORS = mapOf(
  TodoStatus.COMPLETED to Color.rgb(34, 197, 94),
  TodoStatus.CANCELLED to Color.rgb(180, 83, 9),
  TodoStatus.IN_PROGRESS to Color.rgb(59, 130, 246),
  TodoStatus.PENDING to Color.rgb(148, 163, 184),
)

/** Guards every read-modify-write of the live records: the push service, the dismiss receiver and JavaScript all write them. */
private val LOCK = Any()

/** Per (server, node, session): the follow generation, the last revision shown and the dismissal, in the push preferences that backups leave out. */
internal class LiveStore(context: Context) {
  private val preferences = context.getSharedPreferences(PREFERENCES, Context.MODE_PRIVATE)

  fun record(instance: String, node: String, session: String): FollowRecord? =
    FollowRecord.parse(preferences.getString(recordKey(instance, node, session), null))

  fun update(instance: String, node: String, session: String, change: (FollowRecord?) -> FollowRecord?): FollowRecord? = synchronized(LOCK) {
    val key = recordKey(instance, node, session)
    val next = change(FollowRecord.parse(preferences.getString(key, null)))
    preferences.edit().apply { if (next == null) remove(key) else putString(key, next.toJson()) }.commit()
    next
  }

  fun follows(instance: String): List<Bundle> = preferences.all.keys.mapNotNull { key ->
    val (owner, node, session) = parseRecordKey(key) ?: return@mapNotNull null
    val record = FollowRecord.parse(preferences.getString(key, null))?.takeIf { owner == instance && it.following } ?: return@mapNotNull null
    bundleOf("node" to node, "session" to session, "gen" to record.generation.toDouble())
  }

  fun queueUnfollow(instance: String, node: String, session: String, generation: Long) = synchronized(LOCK) {
    val pending = JSONArray(preferences.getString(UNFOLLOWS, null) ?: "[]")
      .put(JSONObject().put("instance", instance).put("node", node).put("session", session).put("gen", generation))
    preferences.edit().putString(UNFOLLOWS, pending.toString()).commit()
  }

  fun takeUnfollows(): List<Bundle> = synchronized(LOCK) {
    val pending = JSONArray(preferences.getString(UNFOLLOWS, null) ?: "[]")
    preferences.edit().remove(UNFOLLOWS).commit()
    (0 until pending.length()).map { index ->
      val item = pending.getJSONObject(index)
      bundleOf("instance" to item.getString("instance"), "node" to item.getString("node"), "session" to item.getString("session"), "gen" to item.getLong("gen").toDouble())
    }
  }

  fun forget(instance: String) = synchronized(LOCK) {
    val editor = preferences.edit()
    preferences.all.keys.filter { parseRecordKey(it)?.first == instance }.forEach(editor::remove)
    val pending = JSONArray(preferences.getString(UNFOLLOWS, null) ?: "[]")
    val kept = JSONArray((0 until pending.length()).map(pending::getJSONObject).filter { it.getString("instance") != instance })
    editor.putString(UNFOLLOWS, kept.toString()).commit()
  }

  var followTurns: Boolean
    get() = preferences.getBoolean(FOLLOW_TURNS, true)
    set(value) { preferences.edit().putBoolean(FOLLOW_TURNS, value).apply() }

  var countsOnly: Boolean
    get() = preferences.getBoolean(COUNTS_ONLY, false)
    set(value) { preferences.edit().putBoolean(COUNTS_ONLY, value).apply() }
}

internal object LiveCards {
  /** Shows, replaces or ends the card a live push describes, refusing replays, stale, expired and dismissed snapshots. */
  fun receive(context: Context, payload: JSONObject, instance: String) {
    val snapshot = parseLive(payload) ?: run {
      Log.w(TAG, "dropped a live push this version cannot read")
      return
    }
    val store = LiveStore(context)
    val now = System.currentTimeMillis()
    val tag = liveTag(instance, snapshot.node, snapshot.session)
    synchronized(LOCK) {
      val record = store.record(instance, snapshot.node, snapshot.session)
      when (val admission = admit(record, snapshot, now / MILLIS_PER_SECOND)) {
        is Admission.Show -> {
          store.update(instance, snapshot.node, snapshot.session) { admission.record }
          if (PushNotifications.permitted(context)) post(context, snapshot, instance, tag, now, store.countsOnly)
        }
        Admission.End -> {
          store.update(instance, snapshot.node, snapshot.session) { null }
          NotificationManagerCompat.from(context).cancel(tag, NOTIFICATION_ID)
          PushEvents.emit("followEnded", bundleOf("instance" to instance, "node" to snapshot.node, "session" to snapshot.session))
        }
        is Admission.Refuse -> Log.i(TAG, "refused a live push: ${admission.refusal}")
      }
    }
  }

  /** The card was unpinned or swiped away: never show this follow again, and leave JavaScript an unfollow to send. */
  fun dismiss(context: Context, instance: String, node: String, session: String, generation: Long) {
    val store = LiveStore(context)
    synchronized(LOCK) {
      NotificationManagerCompat.from(context).cancel(liveTag(instance, node, session), NOTIFICATION_ID)
      store.update(instance, node, session) { dismissed(it, generation) }
      store.queueUnfollow(instance, node, session, generation)
    }
    PushEvents.emit("unfollowed", bundleOf("instance" to instance, "node" to node, "session" to session))
  }

  /** Arms the follow of [generation], which a live push must match before it shows. */
  fun arm(context: Context, instance: String, node: String, session: String, generation: Long) {
    LiveStore(context).update(instance, node, session) { armed(it, generation) }
  }

  fun disarm(context: Context, instance: String, node: String, session: String) = synchronized(LOCK) {
    LiveStore(context).update(instance, node, session) { null }
    NotificationManagerCompat.from(context).cancel(liveTag(instance, node, session), NOTIFICATION_ID)
  }

  private fun post(context: Context, snapshot: LiveSnapshot, instance: String, tag: String, now: Long, countsOnly: Boolean) {
    val manager = NotificationManagerCompat.from(context)
    manager.createNotificationChannel(NotificationChannel(CHANNEL, CHANNEL_NAME, NotificationManager.IMPORTANCE_LOW))
    val text = cardText(snapshot, countsOnly)
    val open = PushNotifications.openIntent(context, snapshot.url, instance)
    val public = NotificationCompat.Builder(context, CHANNEL)
      .setSmallIcon(android.R.drawable.sym_action_chat)
      .setContentTitle(text.publicTitle)
      .setContentText(text.publicText)
      .build()
    val builder = NotificationCompat.Builder(context, CHANNEL)
      .setSmallIcon(android.R.drawable.sym_action_chat)
      .setContentTitle(text.title)
      .setContentText(text.text)
      .setSubText(text.subText)
      .setCategory(NotificationCompat.CATEGORY_PROGRESS)
      .setOngoing(true)
      .setOnlyAlertOnce(true)
      .setShowWhen(false)
      .setRequestPromotedOngoing(true)
      .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
      .setPublicVersion(public)
      .setContentIntent(open)
      .setDeleteIntent(dismissIntent(context, ACTION_SWIPED, SWIPED_REQUEST, instance, snapshot))
      .addAction(0, REVIEW, open)
      .addAction(0, UNPIN, dismissIntent(context, ACTION_UNPIN, UNPIN_REQUEST, instance, snapshot))
      .setTimeoutAfter(timeoutMillis(snapshot, now))
    if (usesProgressStyle(Build.VERSION.SDK_INT)) builder.setShortCriticalText(text.chip).setStyle(progressStyle(context, snapshot.todos))
    else builder.setStyle(NotificationCompat.BigTextStyle().bigText(text.text ?: text.subText)).setProgress(snapshot.todos?.total ?: 0, snapshot.todos?.done ?: 0, snapshot.todos == null)
    runCatching { manager.notify(tag, NOTIFICATION_ID, builder.build()) }.onFailure { Log.e(TAG, "could not post the live card", it) }
  }

  private fun progressStyle(context: Context, todos: LiveTodos?): NotificationCompat.ProgressStyle {
    val style = NotificationCompat.ProgressStyle()
      .setProgressTrackerIcon(IconCompat.createWithResource(context, android.R.drawable.sym_action_chat))
    val parts = todos?.let(::segments).orEmpty()
    if (todos == null || parts.isEmpty()) return style.setProgressIndeterminate(true)
    return style
      .setProgressSegments(parts.map { NotificationCompat.ProgressStyle.Segment(it.length).setColor(SEGMENT_COLORS.getValue(it.status)) })
      .setProgress(todos.done)
  }

  private fun dismissIntent(context: Context, action: String, request: Int, instance: String, snapshot: LiveSnapshot): PendingIntent {
    val intent = Intent(context, LiveDismissReceiver::class.java)
      .setAction(action)
      .setData(Uri.Builder().scheme(DISMISS_SCHEME).authority(instance).appendPath(snapshot.node).appendPath(snapshot.session).build())
      .putExtra(EXTRA_INSTANCE, instance)
      .putExtra(EXTRA_NODE, snapshot.node)
      .putExtra(EXTRA_SESSION, snapshot.session)
      .putExtra(EXTRA_GENERATION, snapshot.generation)
    return PendingIntent.getBroadcast(context, request, intent, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
  }
}

/** Takes Unpin and a swipe, which Android sends only as explicit broadcasts from this app's own cards. */
class LiveDismissReceiver : BroadcastReceiver() {
  override fun onReceive(context: Context, intent: Intent) {
    val instance = intent.getStringExtra(EXTRA_INSTANCE) ?: return
    val node = intent.getStringExtra(EXTRA_NODE) ?: return
    val session = intent.getStringExtra(EXTRA_SESSION) ?: return
    val generation = intent.getLongExtra(EXTRA_GENERATION, 0)
    if (generation > 0) LiveCards.dismiss(context, instance, node, session, generation)
  }
}

/** Whether this phone can show the card as a promoted, chip-bearing notification. */
internal fun promotionStatus(context: Context): String = when {
  !usesProgressStyle(Build.VERSION.SDK_INT) -> "unsupported"
  NotificationManagerCompat.from(context).canPostPromotedNotifications() -> "allowed"
  else -> "blocked"
}
