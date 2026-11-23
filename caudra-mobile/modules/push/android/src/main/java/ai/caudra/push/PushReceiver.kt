package ai.caudra.push

import android.app.ActivityManager
import android.app.ActivityManager.RunningAppProcessInfo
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

/** Hands push events to the module while JavaScript runs; drops them otherwise. */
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

  /** Keeps the probe of a test push that arrived, so a check that resumes after JavaScript paused still sees it. */
  fun saveProbe(instance: String, probe: String) {
    preferences.edit().putString(key(PROBE, instance), probe).apply()
  }

  fun takeProbe(instance: String): String? {
    val probe = preferences.getString(key(PROBE, instance), null) ?: return null
    preferences.edit().remove(key(PROBE, instance)).apply()
    return probe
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
      when (delivery(payload, inForeground())) {
        Delivery.LIVE_CARD -> LiveCards.receive(this, payload, instance)
        Delivery.ALERT -> PushNotifications.notify(this, payload, instance)
        Delivery.SHOWN_IN_APP -> Log.i(TAG, "left out an alert while the app is in the foreground")
      }
    }.onFailure { Log.e(TAG, "could not show a push", it) }
  }
}

internal enum class Delivery { LIVE_CARD, ALERT, SHOWN_IN_APP }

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
internal fun alertTexts(payload: JSONObject): AlertTexts {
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

/** Whether one of the app's activities is in front of the user, unlocked. */
private fun inForeground(): Boolean =
  RunningAppProcessInfo().also(ActivityManager::getMyMemoryState).importance == RunningAppProcessInfo.IMPORTANCE_FOREGROUND

/** Caudra's status bar glyph and accent, which `plugins/with-notification-icon.js` writes from the favicon at prebuild. */
internal fun NotificationCompat.Builder.caudraIcon(context: Context): NotificationCompat.Builder =
  setSmallIcon(R.drawable.ic_stat_caudra).setColor(ContextCompat.getColor(context, R.color.caudra_accent))

internal object PushNotifications {
  fun cancel(context: Context, instance: String) {
    val manager = context.getSystemService(NotificationManager::class.java)
    manager.activeNotifications.filter { it.tag?.startsWith("$instance:") == true }.forEach { manager.cancel(it.tag, it.id) }
  }

  @Synchronized fun cancelAnswered(context: Context, instance: String, session: String, request: String) {
    val manager = context.getSystemService(NotificationManager::class.java)
    val tag = "$instance:$session"
    if (manager.activeNotifications.any { it.tag == tag && it.notification.extras.getString(EXTRA_REQUEST) == request }) manager.cancel(tag, NOTIFICATION_ID)
  }

  fun permitted(context: Context): Boolean {
    val allowed = Build.VERSION.SDK_INT < NOTIFICATION_PERMISSION_API || ContextCompat.checkSelfPermission(context, android.Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED
    if (!allowed) Log.w(TAG, "notifications are not allowed")
    return allowed
  }

  @Synchronized fun notify(context: Context, payload: JSONObject, instance: String) {
    if (!permitted(context)) return
    val manager = NotificationManagerCompat.from(context)
    val channel = alertChannel(payload)
    manager.createNotificationChannel(NotificationChannel(channel.id, channel.name, channel.importance))
    val (shown, locked) = alertTexts(payload)
    val tag = "$instance:${payload.optString("id")}"
    val path = payload.optString("url")
    val detail = runCatching { alertDetail(payload) }.getOrElse { AlertDetail(shown.body) }
    val open = openIntent(context, path, instance)
    val notification = NotificationCompat.Builder(context, channel.id)
      .caudraIcon(context)
      .setContentTitle(shown.title)
      .setContentText(shown.body)
      .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
      .setStyle(NotificationCompat.BigTextStyle().bigText(detail.text))
      .setContentIntent(open)
      .setAutoCancel(true)
    notification.setPublicVersion(NotificationCompat.Builder(context, channel.id)
      .caudraIcon(context).setContentTitle(locked.title).setContentText(locked.body).build())
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R && detail.actions.isNotEmpty()
      && BiometricManager.from(context).canAuthenticate(DEVICE_CREDENTIAL) == BiometricManager.BIOMETRIC_SUCCESS && AnswerKeys.read(context, instance) != null) {
      notification.addExtras(bundleOf(EXTRA_REQUEST to detail.actions.first().request))
      for (action in detail.actions) notification.addAction(0, action.label, action.intent(context, instance, payload.getString("id"), shown.title, detail.text))
    }
    manager.notify(tag, NOTIFICATION_ID, notification.build())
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
