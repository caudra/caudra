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
private const val EXTRA_EXPIRES = "ai.caudra.push.EXPIRES"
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

  /** The unfollows still to send, each kept until JavaScript acknowledges that its server took it. */
  fun pendingUnfollows(): List<Unfollow> = parseUnfollows(preferences.getString(UNFOLLOWS, null))

  fun queueUnfollow(item: Unfollow) = synchronized(LOCK) { saveUnfollows(queued(pendingUnfollows(), item)) }

  fun acknowledgeUnfollow(item: Unfollow) = synchronized(LOCK) { saveUnfollows(pendingUnfollows() - item) }

  fun forget(instance: String) = synchronized(LOCK) {
    val editor = preferences.edit()
    preferences.all.keys.filter { parseRecordKey(it)?.first == instance }.forEach(editor::remove)
    editor.putString(UNFOLLOWS, encodeUnfollows(pendingUnfollows().filter { it.instance != instance })).commit()
  }

  private fun saveUnfollows(items: List<Unfollow>) {
    preferences.edit().putString(UNFOLLOWS, encodeUnfollows(items)).commit()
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
          store.update(instance, snapshot.node, snapshot.session) { dismissed(it, snapshot.generation) }
          NotificationManagerCompat.from(context).cancel(tag, NOTIFICATION_ID)
          PushEvents.emit("followEnded", followEvent(instance, snapshot.node, snapshot.session, snapshot.generation))
        }
        is Admission.Refuse -> Log.i(TAG, "refused a live push: ${admission.refusal}")
      }
    }
  }

  /**
   * The card of [generation] was unpinned or swiped away: never show this follow again, and leave JavaScript an
   * unfollow to send. A dismissal that reaches the phone after a newer follow replaced the card changes nothing.
   */
  fun dismiss(context: Context, instance: String, node: String, session: String, generation: Long) {
    val store = LiveStore(context)
    synchronized(LOCK) {
      if (!dismissalApplies(store.record(instance, node, session), generation)) {
        Log.i(TAG, "ignored the dismissal of a replaced live card")
        return
      }
      NotificationManagerCompat.from(context).cancel(liveTag(instance, node, session), NOTIFICATION_ID)
      store.update(instance, node, session) { dismissed(it, generation) }
      store.queueUnfollow(Unfollow(instance, node, session, generation))
    }
    PushEvents.emit("unfollowed", followEvent(instance, node, session, generation))
  }

  /** Arms the follow of [generation], which a live push must match before it shows. */
  fun arm(context: Context, instance: String, node: String, session: String, generation: Long) {
    LiveStore(context).update(instance, node, session) { armed(it, generation) }
  }

  fun disarm(context: Context, instance: String, node: String, session: String) = synchronized(LOCK) {
    LiveStore(context).update(instance, node, session, ::disarmed)
    NotificationManagerCompat.from(context).cancel(liveTag(instance, node, session), NOTIFICATION_ID)
  }

  private fun followEvent(instance: String, node: String, session: String, generation: Long): Bundle =
    bundleOf("instance" to instance, "node" to node, "session" to session, "gen" to generation.toDouble())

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
    else builder.setStyle(NotificationCompat.BigTextStyle().bigText(text.text)).setProgress(snapshot.todos?.total ?: 0, snapshot.todos?.done ?: 0, snapshot.todos == null)
    runCatching { manager.notify(tag, NOTIFICATION_ID, builder.build()) }.onFailure { Log.e(TAG, "could not post the live card", it) }
  }

  private fun progressStyle(context: Context, todos: LiveTodos?): NotificationCompat.ProgressStyle {
    val style = NotificationCompat.ProgressStyle()
      .setProgressTrackerIcon(IconCompat.createWithResource(context, android.R.drawable.sym_action_chat))
    val spec = todos?.let(::progressSpec)?.takeIf { it.segments.isNotEmpty() } ?: return style.setProgressIndeterminate(true)
    return style
      .setProgressSegments(spec.segments.map { NotificationCompat.ProgressStyle.Segment(it.length).setColor(SEGMENT_COLORS.getValue(it.status)) })
      .setProgressPoints(spec.points.map { NotificationCompat.ProgressStyle.Point(it) })
      .setProgress(spec.progress)
  }

  /** One pending intent per follow generation, so a newer card's update never rewrites what an older card sends. */
  private fun dismissIntent(context: Context, action: String, request: Int, instance: String, snapshot: LiveSnapshot): PendingIntent {
    val intent = Intent(context, LiveDismissReceiver::class.java)
      .setAction(action)
      .setData(
        Uri.Builder().scheme(DISMISS_SCHEME).authority(instance)
          .appendPath(snapshot.node).appendPath(snapshot.session).appendPath(snapshot.generation.toString()).build(),
      )
      .putExtra(EXTRA_INSTANCE, instance)
      .putExtra(EXTRA_NODE, snapshot.node)
      .putExtra(EXTRA_SESSION, snapshot.session)
      .putExtra(EXTRA_GENERATION, snapshot.generation)
      .putExtra(EXTRA_EXPIRES, snapshot.expires)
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
    if (generation <= 0) return
    if (intent.action == ACTION_SWIPED && timedOut(intent.getLongExtra(EXTRA_EXPIRES, 0), System.currentTimeMillis())) {
      Log.i(TAG, "a live card timed out")
      return
    }
    LiveCards.dismiss(context, instance, node, session, generation)
  }
}

/** Whether this phone can show the card as a promoted, chip-bearing notification. */
internal fun promotionStatus(context: Context): String = when {
  !usesProgressStyle(Build.VERSION.SDK_INT) -> "unsupported"
  NotificationManagerCompat.from(context).canPostPromotedNotifications() -> "allowed"
  else -> "blocked"
}
