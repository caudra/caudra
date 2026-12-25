package ai.caudra.push

import android.app.Notification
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
private const val NOTIFICATION_ID = 0
private const val REVIEW_FIRST = "0"
private const val WORKING_NEXT = "1"
internal const val LIVE_GROUP = "caudra.live.summary"
private const val MAX_PINNED = 3
private const val UNFOLLOWS = "live.unfollows"
private const val FOLLOW_TURNS = "live.followTurns"
private const val COUNTS_ONLY = "live.countsOnly"
private const val PREVIEWS = "notification.previews"
private const val ACTION_UNPIN = "ai.caudra.push.live.UNPIN"
private const val ACTION_SWIPED = "ai.caudra.push.live.SWIPED"
private const val UNPIN_REQUEST = 1
private const val SWIPED_REQUEST = 2
private const val EXTRA_NODE = "ai.caudra.push.NODE"
private const val EXTRA_SESSION = "ai.caudra.push.SESSION"
private const val EXTRA_GENERATION = "ai.caudra.push.GENERATION"
private const val EXTRA_REVISION = "ai.caudra.push.REVISION"
private const val EXTRA_WAITING = "ai.caudra.push.WAITING"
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

/** Guards every read-modify-write of the live records: the push service, the dismiss receiver and the app all write them. */
private val LOCK = Any()

internal enum class Previews(val label: String) {
  Full("Titles and details"), Titles("Session titles only"), Hidden("Hide titles and details")
}

internal val Context.notificationPreviews: Previews
  get() = LiveStore(this).previews

/** Per (server, node, session): the follow generation, the last revision shown and the dismissal, in the push preferences that backups leave out. */
internal class LiveStore(private val context: Context) {
  private val preferences = context.getSharedPreferences(PREFERENCES, Context.MODE_PRIVATE)

  fun record(instance: String, node: String, session: String): FollowRecord? =
    FollowRecord.parse(preferences.getString(recordKey(instance, node, session), null))

  fun update(instance: String, node: String, session: String, change: (FollowRecord?) -> FollowRecord?): FollowRecord? = synchronized(LOCK) {
    val key = recordKey(instance, node, session)
    val next = change(FollowRecord.parse(preferences.getString(key, null)))
    preferences.edit().apply { if (next == null) remove(key) else putString(key, next.toJson()) }.commit()
    next
  }

  private fun <T : Any> following(map: (String, String, String, FollowRecord) -> T?): List<T> = preferences.all.mapNotNull { (key, value) ->
    val (owner, node, session) = parseRecordKey(key) ?: return@mapNotNull null
    val record = FollowRecord.parse(value as? String)?.takeIf { it.following } ?: return@mapNotNull null
    map(owner, node, session, record)
  }

  fun follows(instance: String): List<Bundle> = following { owner, node, session, record ->
    if (owner == instance) bundleOf("node" to node, "session" to session, "gen" to record.generation.toDouble()) else null
  }

  fun recordsByTag(): Map<String, FollowRecord> = following { owner, node, session, record ->
    liveTag(owner, node, session) to record
  }.toMap()

  /** The unfollows still to send, each kept until the app acknowledges that its server took it. */
  fun pendingUnfollows(): List<Unfollow> = parseUnfollows(preferences.getString(UNFOLLOWS, null))

  fun dismiss(items: List<Unfollow>): List<Unfollow> = synchronized(LOCK) {
    val removed = items.distinct().filter { (instance, node, session, generation) ->
      val current = record(instance, node, session) ?: return@filter false
      dismissalApplies(current, generation)
    }
    if (removed.isEmpty()) return@synchronized emptyList()
    val editor = preferences.edit()
    for ((instance, node, session, generation) in removed) {
      val next = dismissed(record(instance, node, session), generation)
      editor.putString(recordKey(instance, node, session), next.toJson())
    }
    editor.putString(UNFOLLOWS, encodeUnfollows(removed.fold(pendingUnfollows(), ::queued))).commit()
    removed
  }

  fun acknowledgeUnfollow(item: Unfollow) = synchronized(LOCK) { saveUnfollows(pendingUnfollows() - item) }

  fun forget(instance: String) = synchronized(LOCK) {
    val editor = preferences.edit()
    preferences.all.keys.filter { parseRecordKey(it)?.first == instance }.forEach(editor::remove)
    editor.putString(UNFOLLOWS, encodeUnfollows(pendingUnfollows().filter { it.instance != instance })).commit()
    LiveCards.reconcile(context)
  }

  private fun saveUnfollows(items: List<Unfollow>) {
    preferences.edit().putString(UNFOLLOWS, encodeUnfollows(items)).commit()
  }

  var followTurns: Boolean
    get() = preferences.getBoolean(FOLLOW_TURNS, true)
    set(value) { preferences.edit().putBoolean(FOLLOW_TURNS, value).apply() }

  var previews: Previews
    get() {
      val saved = preferences.getString(PREVIEWS, null)
        ?: return if (preferences.getBoolean(COUNTS_ONLY, false)) Previews.Hidden else Previews.Full
      return Previews.entries.find { it.name == saved } ?: Previews.Hidden
    }
    set(value) {
      preferences.edit().putString(PREVIEWS, value.name).putBoolean(COUNTS_ONLY, value != Previews.Full).apply()
    }
}

internal object LiveCards {
  fun clearPreviews(context: Context) = synchronized(LOCK) {
    synchronized(PushNotifications) { context.getSystemService(NotificationManager::class.java).cancelAll() }
  }

  /** Shows, replaces or ends the card a live push describes, refusing replays, stale, expired and dismissed snapshots. */
  fun receive(context: Context, payload: JSONObject, instance: String) {
    val snapshot = parseLive(payload) ?: run {
      Log.w(TAG, "dropped a live push this version cannot read")
      return
    }
    val store = LiveStore(context)
    val tag = liveTag(instance, snapshot.node, snapshot.session)
    synchronized(LOCK) {
      val now = System.currentTimeMillis()
      val record = store.record(instance, snapshot.node, snapshot.session)
      when (val admission = admit(record, snapshot, now / MILLIS_PER_SECOND)) {
        is Admission.Show -> {
          store.update(instance, snapshot.node, snapshot.session) { admission.record }
          if (PushNotifications.permitted(context)) reconcile(context, tag to card(context, snapshot, instance, now, store.previews))
        }
        Admission.End -> {
          store.update(instance, snapshot.node, snapshot.session) { dismissed(it, snapshot.generation) }
          remove(context, tag)
          PushEvents.emit("followEnded", followEvent(instance, snapshot.node, snapshot.session, snapshot.generation))
        }
        is Admission.Refuse -> Log.i(TAG, "refused a live push: ${admission.refusal}")
      }
    }
  }

  /**
   * The card of [generation] was unpinned or swiped away: never show this follow again, and leave the app an
   * unfollow to send. A dismissal that reaches the phone after a newer follow replaced the card changes nothing.
   */
  fun dismiss(context: Context, instance: String, node: String, session: String, generation: Long) {
    dismiss(context, listOf(Unfollow(instance, node, session, generation)))
  }

  fun dismiss(context: Context, items: List<Unfollow>) {
    val store = LiveStore(context)
    val removed = synchronized(LOCK) {
      val removed = store.dismiss(items)
      val manager = NotificationManagerCompat.from(context)
      for ((instance, node, session) in removed) {
        manager.cancel(liveTag(instance, node, session), NOTIFICATION_ID)
      }
      if (removed.isNotEmpty()) reconcile(context)
      removed
    }
    for ((instance, node, session, generation) in removed) {
      PushEvents.emit("unfollowed", followEvent(instance, node, session, generation))
    }
  }

  /** Arms the follow of [generation], which a live push must match before it shows. */
  fun arm(context: Context, instance: String, node: String, session: String, generation: Long) = synchronized(LOCK) {
    val store = LiveStore(context)
    val previous = store.record(instance, node, session)
    store.update(instance, node, session) { armed(it, generation) }
    if (previous != null && previous.following && previous.generation < generation) remove(context, liveTag(instance, node, session))
  }

  fun disarm(context: Context, instance: String, node: String, session: String) = synchronized(LOCK) {
    LiveStore(context).update(instance, node, session, ::disarmed)
    remove(context, liveTag(instance, node, session))
  }

  private fun followEvent(instance: String, node: String, session: String, generation: Long): Bundle =
    bundleOf("instance" to instance, "node" to node, "session" to session, "gen" to generation.toDouble())

  private fun card(context: Context, snapshot: LiveSnapshot, instance: String, now: Long, previews: Previews): Notification {
    val text = cardText(snapshot, countsOnly = previews != Previews.Full)
    val content = notificationPreview(text.text)
    val open = PushNotifications.openIntent(context, snapshot.url, instance)
    val public = NotificationCompat.Builder(context, LIVE_CHANNEL)
      .caudraIcon(context)
      .setContentTitle(text.publicTitle)
      .setContentText(text.publicText)
      .build()
    val builder = NotificationCompat.Builder(context, LIVE_CHANNEL)
      .caudraIcon(context)
      .setContentTitle(if (previews == Previews.Hidden) text.publicTitle else notificationPreview(text.title))
      .setContentText(content)
      .setSubText(text.subText)
      .setCategory(NotificationCompat.CATEGORY_PROGRESS)
      .addExtras(bundleOf(
        EXTRA_GENERATION to snapshot.generation,
        EXTRA_REVISION to snapshot.rev,
        EXTRA_EXPIRES to snapshot.expires,
        EXTRA_WAITING to (snapshot.state == LiveState.BLOCKED),
      ))
      .setOngoing(true)
      .setOnlyAlertOnce(true)
      .setShowWhen(false)
      .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
      .setPublicVersion(public)
      .setContentIntent(open)
      .setDeleteIntent(dismissIntent(context, ACTION_SWIPED, SWIPED_REQUEST, instance, snapshot))
      .addAction(0, REVIEW, open)
      .addAction(0, UNPIN, dismissIntent(context, ACTION_UNPIN, UNPIN_REQUEST, instance, snapshot))
      .setTimeoutAfter(timeoutMillis(snapshot, now))
    if (usesProgressStyle(Build.VERSION.SDK_INT)) builder.setShortCriticalText(text.chip).setStyle(progressStyle(context, snapshot.todos))
    else builder.setStyle(NotificationCompat.BigTextStyle().bigText(content)).setProgress(snapshot.todos?.total ?: 0, snapshot.todos?.done ?: 0, snapshot.todos == null)
    return builder.build()
  }

  private fun remove(context: Context, tag: String) {
    NotificationManagerCompat.from(context).cancel(tag, NOTIFICATION_ID)
    reconcile(context)
  }

  /**
   * Shows [fresh] and sorts every live card of every server: Live Updates for up to [MAX_PINNED] sessions, the waiting
   * ones first, and one group for the others, since Android takes a Live Update out of its group. A single other card
   * has the group too, which Android shows as a plain card: every change of group is an update of its own, and Android
   * drops an app's updates past five a second.
   */
  fun reconcile(context: Context, fresh: Pair<String, Notification>? = null) = synchronized(LOCK) {
    val manager = context.getSystemService(NotificationManager::class.java)
    val active = try {
      manager.activeNotifications
    } catch (_: RuntimeException) {
      Log.w(TAG, "Could not read active notifications")
      fresh?.let { (tag, card) ->
        runCatching { manager.notify(tag, NOTIFICATION_ID, card) }.onFailure { Log.w(TAG, "Could not show live progress") }
      }
      return@synchronized
    }
    val records = LiveStore(context).recordsByTag()
    val now = System.currentTimeMillis()
    val cards = mutableMapOf<String, Notification>()
    for (posted in active) {
      val tag = posted.tag ?: continue
      val record = records[tag] ?: continue
      val card = posted.notification
      if (record.generation != card.extras.getLong(EXTRA_GENERATION) || record.rev != card.extras.getLong(EXTRA_REVISION) && tag != fresh?.first) continue
      if (card.expiresAt > now) cards[tag] = card
    }
    val pinned = cards.filterValues { it.pinned }.keys
    if (fresh != null) cards += fresh
    val promotes = Build.VERSION.SDK_INT >= 36 && manager.canPostPromotedNotifications()
    val pins = if (!promotes) emptySet() else cards.entries
      .sortedWith(compareBy({ !it.value.waiting }, { it.key !in pinned })).take(MAX_PINNED).map { it.key }.toSet()
    val others = cards - pins
    val summary = active.firstOrNull { it.tag == LIVE_GROUP }?.notification
    if (others.isEmpty() && summary != null) manager.cancel(LIVE_GROUP, NOTIFICATION_ID)
    if (!PushNotifications.permitted(context)) return@synchronized
    runCatching {
      for ((tag, card) in cards) {
        val pin = tag in pins
        val target = LIVE_GROUP.takeUnless { pin }
        if (tag != fresh?.first && card.group == target && card.pinned == pin) continue
        val builder = Notification.Builder.recoverBuilder(context, card).setGroup(target)
          .setSortKey(if (card.waiting) REVIEW_FIRST else WORKING_NEXT)
          .addExtras(bundleOf(NotificationCompat.EXTRA_REQUEST_PROMOTED_ONGOING to pin))
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) builder.setTimeoutAfter(card.expiresAt - now)
        manager.notify(tag, NOTIFICATION_ID, builder.build())
      }
      if (others.isNotEmpty()) summarize(context, others.values, summary, now)
    }.onFailure { Log.w(TAG, "Could not update live progress") }
  }

  private val Notification.expiresAt: Long get() = extras.getLong(EXTRA_EXPIRES) * MILLIS_PER_SECOND
  private val Notification.waiting: Boolean get() = extras.getBoolean(EXTRA_WAITING)
  private val Notification.pinned: Boolean get() = extras.getBoolean(NotificationCompat.EXTRA_REQUEST_PROMOTED_ONGOING)

  private fun summarize(context: Context, cards: Collection<Notification>, posted: Notification?, now: Long) {
    val waiting = cards.count { it.waiting }
    val title = if (cards.size == 1) "1 live session" else "${cards.size} live sessions"
    val text = if (waiting == 0) "Working" else "$waiting waiting for you"
    val expires = cards.maxOf { it.extras.getLong(EXTRA_EXPIRES) }
    val open = (cards.firstOrNull { it.waiting } ?: cards.first()).contentIntent
    if (posted != null && posted.extras.getString(Notification.EXTRA_TITLE) == title && posted.extras.getString(Notification.EXTRA_TEXT) == text &&
      posted.extras.getLong(EXTRA_EXPIRES) == expires && posted.contentIntent == open) return
    val public = NotificationCompat.Builder(context, LIVE_CHANNEL).caudraIcon(context).setContentTitle(title).setContentText(text).build()
    val summary = NotificationCompat.Builder(context, LIVE_CHANNEL)
      .caudraIcon(context)
      .setGroup(LIVE_GROUP)
      .setGroupSummary(true)
      .setGroupAlertBehavior(NotificationCompat.GROUP_ALERT_CHILDREN)
      .setOnlyAlertOnce(true)
      .setShowWhen(false)
      .setOngoing(true)
      .setContentTitle(title)
      .setContentText(text)
      .setSubText(text.takeIf { waiting > 0 })
      .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
      .setPublicVersion(public)
      .setContentIntent(open)
      .addExtras(bundleOf(EXTRA_EXPIRES to expires))
      .setTimeoutAfter(expires * MILLIS_PER_SECOND - now)
    NotificationManagerCompat.from(context).post(LIVE_GROUP, summary)
  }

  fun progressStyle(context: Context, todos: LiveTodos?): NotificationCompat.ProgressStyle {
    val style = NotificationCompat.ProgressStyle()
      .setProgressTrackerIcon(IconCompat.createWithResource(context, R.drawable.ic_progress_caudra))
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
      LiveCards.reconcile(context)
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
