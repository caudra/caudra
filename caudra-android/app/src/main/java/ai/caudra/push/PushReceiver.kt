package ai.caudra.push

import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Bundle
import android.os.Build
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.biometric.BiometricManager
import androidx.biometric.BiometricManager.Authenticators.DEVICE_CREDENTIAL
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat
import androidx.core.os.bundleOf
import org.json.JSONObject
import org.unifiedpush.android.connector.FailedReason
import org.unifiedpush.android.connector.PushService
import org.unifiedpush.android.connector.data.PushEndpoint
import org.unifiedpush.android.connector.data.PushMessage

private const val TAG = "CaudraPush"
internal const val PREFERENCES = "ai.caudra.push"
private const val ENDPOINT = "endpoint"
private const val P256DH = "p256dh"
private const val AUTH = "auth"
private const val OPENED = "opened"
private const val OPENED_INSTANCE = "opened.instance"
private const val UNREGISTERED = "unregistered"
private const val ALLOWED = "allowed."
internal const val SESSIONS_CHANNEL = "caudra.sessions"
private const val CHANNEL_NAME = "Sessions"
private const val QUIET_CHANNEL = "caudra.quiet"
private const val QUIET_CHANNEL_NAME = "Quiet session updates"
private const val NOTIFICATION_ID = 0
private const val NOTIFICATION_PERMISSION_API = Build.VERSION_CODES.TIRAMISU
private const val TEST_ID = "push-test"
private const val DIGEST_ID = "digest"
private const val PROBE = "probe"
private const val FAILURE = "failure"
private const val SUMMARY = "summary"
private const val HOME_PATH = "/"
private const val MILLIS_PER_SECOND = 1000
private const val EXTRA_SEQ = "ai.caudra.push.SEQ"

/** Hands push events to the app while it runs; drops them otherwise. */
internal object PushEvents {
  @Volatile
  var sink: ((String, Bundle) -> Unit)? = null

  fun emit(type: String, body: Bundle) {
    sink?.invoke(type, body)
  }
}

/** The subscription the distributor gave this app, kept so a killed app can report it later. */
internal class PushStore(context: Context) {
  private val preferences = context.getSharedPreferences(PREFERENCES, Context.MODE_PRIVATE)

  fun saveOpened(path: String, instance: String) {
    preferences.edit().putString(OPENED, path).putString(OPENED_INSTANCE, instance).commit()
  }

  fun takeOpenedNotification(): Bundle? {
    val path = preferences.getString(OPENED, null) ?: return null
    val instance = preferences.getString(OPENED_INSTANCE, null)
    preferences.edit().remove(OPENED).remove(OPENED_INSTANCE).apply()
    return instance?.let { bundleOf("path" to path, "instance" to it) }
  }

  fun allow(instance: String, allowed: Boolean) {
    preferences.edit().putBoolean(ALLOWED + instance, allowed).apply()
  }

  fun allowed(instance: String): Boolean = preferences.getBoolean(ALLOWED + instance, false)

  fun hasChoice(instance: String): Boolean = preferences.contains(ALLOWED + instance)

  fun allowedInstances(): List<String> =
    preferences.all.filter { (key, value) -> key.startsWith(ALLOWED) && value == true }.keys.map { it.removePrefix(ALLOWED) }

  private fun key(field: String, instance: String): String = "$instance.$field"

  fun subscription(instance: String): Bundle? {
    val endpoint = preferences.getString(key(ENDPOINT, instance), null) ?: return null
    return bundleOf(
      ENDPOINT to endpoint,
      P256DH to preferences.getString(key(P256DH, instance), null),
      AUTH to preferences.getString(key(AUTH, instance), null),
      "instance" to instance,
    )
  }

  fun save(endpoint: PushEndpoint, instance: String) {
    preferences.edit()
      .putString(key(ENDPOINT, instance), endpoint.url)
      .putString(key(P256DH, instance), endpoint.pubKeySet?.pubKey)
      .putString(key(AUTH, instance), endpoint.pubKeySet?.auth)
      .apply()
  }

  fun clear(instance: String) {
    preferences.edit().remove(key(ENDPOINT, instance)).remove(key(P256DH, instance)).remove(key(AUTH, instance)).apply()
  }

  /** Drops every server's endpoint, which belonged to the distributor the phone no longer uses. */
  fun clearSubscriptions() {
    val fields = listOf(ENDPOINT, P256DH, AUTH).map { ".$it" }
    val editor = preferences.edit()
    preferences.all.keys.filter { key -> fields.any(key::endsWith) }.forEach(editor::remove)
    editor.apply()
  }

  fun unregistered(instance: String) {
    clear(instance)
    val pending = preferences.getStringSet(UNREGISTERED, emptySet()).orEmpty() + instance
    preferences.edit().putStringSet(UNREGISTERED, pending).apply()
  }

  /** Keeps the probe of a test push that arrived, so a check that resumes after the app paused still sees it. */
  fun saveProbe(instance: String, probe: String) {
    preferences.edit().putString(key(PROBE, instance), probe).apply()
  }

  fun takeProbe(instance: String): String? {
    val probe = preferences.getString(key(PROBE, instance), null) ?: return null
    preferences.edit().remove(key(PROBE, instance)).apply()
    return probe
  }

  /** Keeps why the push service refused to register, so a check that resumes after the app paused still sees it. */
  fun saveFailure(instance: String, reason: String) {
    preferences.edit().putString(key(FAILURE, instance), reason).apply()
  }

  fun takeFailure(instance: String): String? {
    val reason = preferences.getString(key(FAILURE, instance), null) ?: return null
    preferences.edit().remove(key(FAILURE, instance)).apply()
    return reason
  }

  fun takeUnregistered(): List<String> {
    val pending = preferences.getStringSet(UNREGISTERED, emptySet()).orEmpty().toList()
    preferences.edit().remove(UNREGISTERED).apply()
    return pending
  }
}

class PushReceiver : PushService() {
  override fun onNewEndpoint(endpoint: PushEndpoint, instance: String) {
    val store = PushStore(this)
    if (!store.allowed(instance)) return
    store.save(endpoint, instance)
    store.takeFailure(instance)
    PushEvents.emit("registered", store.subscription(instance) ?: Bundle())
  }

  override fun onRegistrationFailed(reason: FailedReason, instance: String) {
    PushEvents.emit("failed", bundleOf("reason" to reason.name, "instance" to instance))
  }

  override fun onUnregistered(instance: String) {
    PushStore(this).unregistered(instance)
    PushEvents.emit("unregistered", bundleOf("instance" to instance))
  }

  override fun onMessage(message: PushMessage, instance: String) {
    if (!PushStore(this).allowed(instance)) return
    if (!message.decrypted) {
      Log.w(TAG, "dropped a push the connector could not decrypt")
      return
    }
    runCatching {
      val payload = JSONObject(String(message.content))
      testProbe(payload)?.let { probe ->
        PushStore(this).saveProbe(instance, probe)
        PushEvents.emit(PROBE, bundleOf("instance" to instance, PROBE to probe))
      }
      val delivery = delivery(payload, AppVisibility.shows(instance))
      val alert = numberedAlert(payload)
      when {
        delivery == Delivery.LIVE_CARD -> LiveCards.receive(this, payload, instance)
        alert != null -> {
          PushNotifications.receive(this, instance, listOf(alert))
          CatchUpJob.soon(this)
        }
        delivery == Delivery.ALERT -> PushNotifications.notify(this, payload, instance, legacyTag(instance, payload.optString("id")))
        else -> Log.i(TAG, "left out an alert while the app is in the foreground")
      }
    }.onFailure { Log.e(TAG, "could not show a push", it) }
  }
}

internal enum class Delivery { LIVE_CARD, ALERT, SHOWN_IN_APP }

internal enum class Source(val wire: String) { PUSH("push"), CATCH_UP("catch-up") }

/**
 * Which server the app shows the user: `visible` follows the app's activity lifecycle, and `shown` is the server
 * the app has on screen. A process that a push started, or that a distributor raised while handing a push over,
 * shows none.
 */
internal object AppVisibility {
  @Volatile
  var visible = false

  @Volatile
  var shown: String? = null

  fun shows(instance: String): Boolean = visible && shown == instance
}

internal data class AlertChannel(val id: String, val name: String, val importance: Int)

/** A quiet alert, such as a routine finished turn, goes to a low-importance channel: no sound and no heads-up banner. */
internal fun alertChannel(payload: JSONObject): AlertChannel =
  if (payload.optBoolean("quiet")) AlertChannel(QUIET_CHANNEL, QUIET_CHANNEL_NAME, NotificationManager.IMPORTANCE_LOW)
  else AlertChannel(SESSIONS_CHANNEL, CHANNEL_NAME, NotificationManager.IMPORTANCE_HIGH)

internal data class AlertText(val title: String, val body: String)

internal data class AlertTexts(val shown: AlertText, val locked: AlertText)

/**
 * What an alert shows unlocked, and what the locked screen shows of it: the session's title and the fixed line of
 * what happened, never its detail or actions. A digest names sessions in its text, so the locked screen shows only
 * its count.
 */
internal fun alertTexts(payload: JSONObject, previews: Previews = Previews.Full): AlertTexts {
  if (previews != Previews.Full) {
    val hidden = AlertText("Caudra", "Open Caudra to review")
    val title = if (previews == Previews.Titles && payload.optString("id") != DIGEST_ID) {
      payload.optString("name", payload.optString("title")).ifBlank { hidden.title }
    } else hidden.title
    return AlertTexts(hidden.copy(title = title), hidden)
  }
  val title = payload.optString("title")
  val body = payload.optString("body")
  if (payload.optString("id") == DIGEST_ID) {
    return AlertTexts(AlertText(title, payload.optString("names", body)), AlertText(title, ""))
  }
  return AlertTexts(AlertText(payload.optString("name", title), body), AlertText(title, body))
}

/** The probe a test push carries, which tells the app's notification check that its own test arrived. */
internal fun testProbe(payload: JSONObject): String? =
  payload.optString(PROBE).takeIf { payload.optString("id") == TEST_ID && it.isNotEmpty() }

/** Where a push goes: a live card always updates, and an alert stays out of the shade while the app shows it already. */
internal fun delivery(payload: JSONObject, foreground: Boolean): Delivery = when {
  payload.optString("kind") == LIVE_KIND -> Delivery.LIVE_CARD
  foreground && payload.optString("id") != TEST_ID -> Delivery.SHOWN_IN_APP
  else -> Delivery.ALERT
}

internal fun NotificationCompat.Builder.caudraIcon(context: Context): NotificationCompat.Builder =
  setSmallIcon(R.drawable.ic_stat_caudra).setColor(ContextCompat.getColor(context, R.color.caudra_accent))

internal fun NotificationManagerCompat.post(tag: String, builder: NotificationCompat.Builder): Boolean = try {
  notify(tag, NOTIFICATION_ID, builder.build())
  true
} catch (_: SecurityException) {
  Log.w(TAG, "notification permission was revoked")
  false
}

internal object PushNotifications {
  fun cancel(context: Context, instance: String) {
    val manager = context.getSystemService(NotificationManager::class.java)
    manager.activeNotifications.filter { it.tag?.startsWith("$instance:") == true }.forEach { manager.cancel(it.tag, it.id) }
  }

  /** Forgets server `instance`'s alerts and clears them from the shade, under the lock every post and save takes. */
  @Synchronized fun forget(context: Context, instance: String) {
    AlertStore(context).forget(instance)
    cancel(context, instance)
  }

  /** Server `instance`'s tags in the shade, each with the seq of the alert it shows. */
  @Synchronized fun shown(context: Context, instance: String): Map<String, Long?> =
    context.getSystemService(NotificationManager::class.java).activeNotifications
      .filter { it.tag?.startsWith("$instance:") == true }
      .associate { it.tag to it.notification.extras.getLong(EXTRA_SEQ, -1).takeIf { seq -> seq >= 0 } }

  @Synchronized fun cancelAnswered(context: Context, instance: String, session: String, request: String) {
    val manager = context.getSystemService(NotificationManager::class.java)
    val tags = setOf(askTag(instance, session), legacyTag(instance, session))
    manager.activeNotifications.filter { it.tag in tags && it.notification.extras.getString(EXTRA_REQUEST) == request }
      .forEach { manager.cancel(it.tag, NOTIFICATION_ID) }
    tidyGroup(manager, instance)
  }

  /**
   * Takes pushed alerts through server `instance`'s ledger: posts each new one unless the app shows that server, and
   * logs what it decided. Does nothing once the server was turned off, even if the push arrived before.
   */
  @Synchronized fun receive(context: Context, instance: String, alerts: List<Alert>) {
    if (!PushStore(context).allowed(instance)) return
    val store = AlertStore(context)
    store.commit(instance, store.generation(instance)) { handle(context, instance, it, alerts, Source.PUSH).ledger }
  }

  /**
   * Clears the asks the server's log marks resolved, posts what this phone missed, collapsed, then moves the ledger to
   * the server's cursor, short of any alert it could not post. Does nothing if the server was forgotten since
   * `generation`; says whether it applied.
   */
  @Synchronized fun catchUp(context: Context, instance: String, generation: Long, missed: Missed): Boolean =
    AlertStore(context).commit(instance, generation) { ledger ->
      val manager = context.getSystemService(NotificationManager::class.java)
      val resolved = resolvedAsks(instance, missed.alerts, shown(context, instance))
      for (tag in resolved) manager.cancel(tag, NOTIFICATION_ID)
      if (resolved.isNotEmpty()) tidyGroup(manager, instance)
      val fresh = collapse(missed.alerts, ledger)
      val handled = handle(context, instance, ledger, fresh, Source.CATCH_UP)
      Log.i(TAG, "catch-up listed=${missed.alerts.size} resolved=${resolved.size} posting=${fresh.size} unposted=${handled.unposted.size} after=${ledger.floor} cursor=${missed.cursor}")
      handled.ledger.caughtUp(settledCursor(missed.cursor, handled.unposted))
    }

  /** Starts server `instance`'s ledger at `cursor` when it has none yet, so a later catch-up only looks past it. */
  @Synchronized fun seed(context: Context, instance: String, generation: Long, cursor: Long): Boolean =
    AlertStore(context).commit(instance, generation) { if (it.floor == null) it.caughtUp(cursor) else it }

  /** Moves server `instance`'s ledger past `cursor` without posting, only while the app shows that server's sessions. */
  @Synchronized fun seen(context: Context, instance: String, generation: Long, cursor: Long): Boolean =
    AppVisibility.shows(instance) && AlertStore(context).commit(instance, generation) { it.caughtUp(cursor) }

  private class Handled(val ledger: Ledger, val unposted: List<Long>)

  private fun handle(context: Context, instance: String, start: Ledger, alerts: List<Alert>, source: Source): Handled {
    val now = System.currentTimeMillis() / MILLIS_PER_SECOND
    var ledger = start
    val unposted = mutableListOf<Long>()
    for (alert in alerts) {
      val verdict = ledger.verdict(alert)
      val decision = when {
        verdict != Verdict.NEW -> verdict.name.lowercase()
        AppVisibility.shows(instance) -> "shown-in-app"
        place(context, instance, alert) -> "posted"
        else -> "unposted"
      }
      if (decision == "unposted") unposted += alert.seq
      else if (verdict == Verdict.NEW) ledger = ledger.handled(alert)
      Log.i(TAG, "alert seq=${alert.seq} age=${now - alert.at}s kind=${alert.payload.optString("alert")} decision=$decision source=${source.wire}")
    }
    return Handled(ledger, unposted)
  }

  /** Posts `alert` where [placement] puts it; false when the phone may not post notifications. */
  private fun place(context: Context, instance: String, alert: Alert): Boolean {
    if (!permitted(context)) return false
    val (post, cancel) = placement(instance, alert, shown(context, instance))
    val manager = context.getSystemService(NotificationManager::class.java)
    for (tag in cancel) manager.cancel(tag, NOTIFICATION_ID)
    return post == null || notify(context, alert.payload, instance, post, alert.seq)
  }

  /** Cancels server `instance`'s group summary once none of its alerts is left. */
  private fun tidyGroup(manager: NotificationManager, instance: String) {
    val grouped = manager.activeNotifications.filter { it.notification.group == instance }
    if (grouped.all { it.tag == summaryTag(instance) }) manager.cancel(summaryTag(instance), NOTIFICATION_ID)
  }

  private fun summaryTag(instance: String) = "$instance:$SUMMARY"

  /** The summary Android needs to show server `instance`'s alerts as one group, posted once and silent. */
  private fun summarize(context: Context, instance: String, channel: String, title: String) {
    val manager = context.getSystemService(NotificationManager::class.java)
    if (manager.activeNotifications.any { it.tag == summaryTag(instance) }) return
    val summary = NotificationCompat.Builder(context, channel)
      .caudraIcon(context)
      .setContentTitle(title)
      .setGroup(instance)
      .setGroupSummary(true)
      .setGroupAlertBehavior(NotificationCompat.GROUP_ALERT_CHILDREN)
      .setContentIntent(openIntent(context, HOME_PATH, instance))
      .setAutoCancel(true)
    NotificationManagerCompat.from(context).post(summaryTag(instance), summary)
  }

  fun permitted(context: Context): Boolean {
    val allowed = Build.VERSION.SDK_INT < NOTIFICATION_PERMISSION_API || ContextCompat.checkSelfPermission(context, android.Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED
    if (!allowed) Log.w(TAG, "notifications are not allowed")
    return allowed
  }

  /** Posts `payload` under `tag`, saying whether it could; a numbered alert keeps its `seq` and joins its server's group. */
  @Synchronized fun notify(context: Context, payload: JSONObject, instance: String, tag: String, seq: Long? = null): Boolean {
    if (!permitted(context)) return false
    val manager = NotificationManagerCompat.from(context)
    val channel = alertChannel(payload)
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
      manager.createNotificationChannel(NotificationChannel(channel.id, channel.name, channel.importance))
    }
    val previews = context.notificationPreviews
    val (shown, locked) = alertTexts(payload, previews)
    val path = payload.optString("url")
    val detail = if (previews == Previews.Full) runCatching { alertDetail(payload) }.getOrElse { AlertDetail(shown.body) }
      else AlertDetail(shown.body)
    val open = openIntent(context, path, instance)
    val notification = NotificationCompat.Builder(context, channel.id)
      .caudraIcon(context)
      .setContentTitle(notificationPreview(shown.title))
      .setContentText(notificationPreview(shown.body))
      .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
      .setStyle(NotificationCompat.BigTextStyle().bigText(detail.spans.notificationText()))
      .setContentIntent(open)
      .setAutoCancel(true)
    notification.setPublicVersion(NotificationCompat.Builder(context, channel.id)
      .caudraIcon(context).setContentTitle(locked.title).setContentText(locked.body).build())
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R && detail.actions.isNotEmpty()
      && BiometricManager.from(context).canAuthenticate(DEVICE_CREDENTIAL) == BiometricManager.BIOMETRIC_SUCCESS && AnswerKeys.read(context, instance) != null) {
      notification.addExtras(bundleOf(EXTRA_REQUEST to detail.actions.first().request))
      for (action in detail.actions) notification.addAction(0, action.label, action.intent(context, instance, payload.getString("id"), shown.title, detail.confirmation))
    }
    if (seq != null) {
      notification.addExtras(bundleOf(EXTRA_SEQ to seq)).setGroup(instance)
      summarize(context, instance, channel.id, locked.title)
    }
    return manager.post(tag, notification)
  }

  fun openIntent(context: Context, path: String, instance: String): PendingIntent {
    val intent = Intent(context, PushOpenActivity::class.java)
      .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
      .setData(Uri.Builder().scheme("caudra-push").authority(instance).appendPath(path).build())
      .putExtra(EXTRA_PATH, path)
      .putExtra(EXTRA_INSTANCE, instance)
    return PendingIntent.getActivity(context, NOTIFICATION_ID, intent, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
  }
}
