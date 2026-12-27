package ai.caudra.push

import android.app.NotificationChannel
import android.app.NotificationChannelGroup
import android.app.NotificationManager
import android.app.NotificationManager.IMPORTANCE_HIGH
import android.app.NotificationManager.IMPORTANCE_LOW
import android.os.Build
import androidx.annotation.RequiresApi
import org.json.JSONObject

internal const val LIVE_CHANNEL = "caudra.live"
internal const val TEST_ID = "push-test"
internal const val DIGEST_ID = "digest"

internal enum class CategoryGroup(val id: String, val label: String) {
  Chats("caudra.chats", "Chats"),
  Other("caudra.other", "Other"),
}

internal enum class AlertChannel(
  val id: String,
  val label: String,
  val group: CategoryGroup = CategoryGroup.Chats,
  val importance: Int = IMPORTANCE_HIGH,
) {
  Questions("caudra.sessions", "Questions"),
  Permissions("caudra.permissions", "Permission requests"),
  Secrets("caudra.secrets", "Secret requests"),
  Plans("caudra.plans", "Plan reviews"),
  Handoffs("caudra.handoffs", "Browser and computer handoffs"),
  Finished("caudra.finished", "Finished turns"),
  Failed("caudra.failed", "Failed turns"),
  Providers("caudra.providers", "Model provider problems"),
  Summaries("caudra.summaries", "Turn summaries"),
  Quiet("caudra.quiet", "Quiet session updates", importance = IMPORTANCE_LOW),
  Live(LIVE_CHANNEL, "Live progress", importance = IMPORTANCE_LOW),
  Inbox("caudra.inbox", "Inbox reviews", CategoryGroup.Other),
  Apps("caudra.apps", "App alerts", CategoryGroup.Other),
  QuietApps("caudra.apps.quiet", "Quiet app alerts", CategoryGroup.Other, IMPORTANCE_LOW),
  Tests("caudra.tests", "Test notifications", CategoryGroup.Other);

  @RequiresApi(26)
  fun channel(existing: Map<String, NotificationChannel>): NotificationChannel {
    val previous = existing[id] ?: when (this) {
      Live, Quiet -> null
      QuietApps -> existing[Quiet.id]
      else -> existing[Questions.id]
    }
    return NotificationChannel(id, label, previous?.importance ?: importance).apply {
      group = this@AlertChannel.group.id
      if (previous != null && previous.id != id) {
        setSound(previous.sound, previous.audioAttributes)
        if (Build.VERSION.SDK_INT >= 35) vibrationEffect = previous.vibrationEffect
        else vibrationPattern = previous.vibrationPattern
        enableVibration(previous.shouldVibrate())
        lightColor = previous.lightColor
        enableLights(previous.shouldShowLights())
        setShowBadge(previous.canShowBadge())
      }
    }
  }
}

internal fun alertChannel(payload: JSONObject): AlertChannel {
  val alert = payload.optString("alert")
  if (payload.optBoolean("quiet")) return if (alert == "app") AlertChannel.QuietApps else AlertChannel.Quiet
  return when (alert) {
    "question" -> AlertChannel.Questions
    "permission" -> AlertChannel.Permissions
    "secret" -> AlertChannel.Secrets
    "plan" -> AlertChannel.Plans
    "browser" -> AlertChannel.Handoffs
    "provider" -> AlertChannel.Providers
    "finished" -> AlertChannel.Finished
    "failed" -> AlertChannel.Failed
    "digest" -> AlertChannel.Summaries
    "review" -> AlertChannel.Inbox
    "app" -> AlertChannel.Apps
    else -> when {
      payload.optString("id") == TEST_ID -> AlertChannel.Tests
      payload.optString("id") == DIGEST_ID -> AlertChannel.Summaries
      payload.has("permission") -> AlertChannel.Permissions
      payload.has("finished") -> AlertChannel.Finished
      else -> AlertChannel.Questions
    }
  }
}

@RequiresApi(26)
internal fun NotificationManager.registerCategories() {
  val existing = notificationChannels.associateBy { it.id }
  val changes = AlertChannel.entries.filter { existing[it.id]?.group == null || existing[it.id]?.name != it.label }
  if (changes.isEmpty()) return
  createNotificationChannelGroups(CategoryGroup.entries.map { NotificationChannelGroup(it.id, it.label) })
  createNotificationChannels(changes.map { it.channel(existing) })
}

internal fun NotificationManager.blocked(channel: AlertChannel): Boolean {
  if (Build.VERSION.SDK_INT < 26) return false
  return getNotificationChannel(channel.id)?.importance == NotificationManager.IMPORTANCE_NONE ||
    (Build.VERSION.SDK_INT >= 28 && getNotificationChannelGroup(channel.group.id)?.isBlocked == true)
}
