package ai.caudra.push

import android.app.NotificationManager
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.PowerManager
import android.provider.Settings
import androidx.core.os.bundleOf
import androidx.core.app.NotificationManagerCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleOwner
import expo.modules.kotlin.exception.CodedException
import expo.modules.kotlin.modules.Module
import expo.modules.kotlin.modules.ModuleDefinition
import org.unifiedpush.android.connector.UnifiedPush

private const val EVENT = "onPushEvent"
private const val REGISTRATION_NOTE = "Caudra notifies you when a session needs you"
private const val PROMOTION_SETTINGS_API = 36

class PushModule : Module() {
  private val context: Context
    get() = appContext.reactContext ?: throw CodedException("The app context is not ready")

  override fun definition() = ModuleDefinition {
    Name("CaudraPush")
    Events(EVENT)

    Function("bindAnswers") { instance: String, binding: String? -> AnswerKeys.bind(context, instance, binding) }

    OnCreate {
      PushEvents.sink = { type, body ->
        body.putString("type", type)
        sendEvent(EVENT, body)
      }
      AppVisibility.visible = (appContext.currentActivity as? LifecycleOwner)?.lifecycle?.currentState?.isAtLeast(Lifecycle.State.RESUMED) == true
      appContext.reactContext?.let(CatchUpJob::periodic)
    }

    OnActivityEntersForeground { AppVisibility.visible = true }
    OnActivityEntersBackground { AppVisibility.visible = false }

    OnDestroy {
      PushEvents.sink = null
      AppVisibility.visible = false
      AppVisibility.shown = null
    }

    Function("channels") {
      val channels = pushChannels(UnifiedPush.getDistributors(context), context.packageName, UnifiedPush.getSavedDistributor(context), playServicesEnabled())
      channels.map { channel ->
        bundleOf(
          "id" to channel.id,
          "name" to if (channel.kind == ChannelKind.GOOGLE) GOOGLE_CHANNEL_NAME else label(channel.id),
          "kind" to channel.kind.wire,
          "saved" to channel.saved,
        )
      }
    }

    Function("useChannel") { id: String? ->
      if (id != UnifiedPush.getSavedDistributor(context)) PushStore(context).clearSubscriptions()
      if (id == null) UnifiedPush.removeDistributor(context) else UnifiedPush.saveDistributor(context, id)
    }

    Function("channelBackground") { id: String ->
      if (id == context.packageName) null else context.getSystemService(PowerManager::class.java).isIgnoringBatteryOptimizations(id)
    }
    Function("openAppInfo") { id: String ->
      open(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.fromParts("package", id, null)))
    }
    Function("sessionsChannelBlocked") {
      NotificationManagerCompat.from(context).getNotificationChannel(SESSIONS_CHANNEL)?.importance == NotificationManager.IMPORTANCE_NONE
    }
    Function("openSessionsChannelSettings") {
      open(Intent(Settings.ACTION_CHANNEL_NOTIFICATION_SETTINGS).putExtra(Settings.EXTRA_APP_PACKAGE, context.packageName).putExtra(Settings.EXTRA_CHANNEL_ID, SESSIONS_CHANNEL))
    }

    Function("registerInstance") { vapid: String, instance: String ->
      PushStore(context).allow(instance, true)
      UnifiedPush.register(context, instance, REGISTRATION_NOTE, vapid)
      CatchUpJob.periodic(context)
    }

    Function("unregisterInstance") { instance: String ->
      PushStore(context).allow(instance, false)
      AnswerKeys.bind(context, instance, null)
      UnifiedPush.unregister(context, instance)
      PushStore(context).clear(instance)
      PushNotifications.forget(context, instance)
      LiveStore(context).forget(instance)
      CatchUpJob.periodic(context)
    }

    Function("showServer") { instance: String? -> AppVisibility.shown = instance }
    Function("alertLedger") { instance: String ->
      val store = AlertStore(context)
      bundleOf("generation" to store.generation(instance).toDouble(), "seeded" to (store.ledger(instance).floor != null))
    }
    Function("seedAlerts") { instance: String, generation: Double, cursor: Double ->
      PushNotifications.seed(context, instance, generation.toLong(), cursor.toLong())
    }
    Function("seenAlerts") { instance: String, generation: Double, cursor: Double ->
      PushNotifications.seen(context, instance, generation.toLong(), cursor.toLong())
    }
    Function("catchUpInBackground") { instance: String -> AnswerKeys.read(context, instance) != null }

    Function("subscriptionFor") { instance: String -> PushStore(context).subscription(instance) }
    Function("takeUnregistered") { PushStore(context).takeUnregistered() }
    Function("takeOpenedNotification") { PushStore(context).takeOpenedNotification() }
    Function("takeProbe") { instance: String -> PushStore(context).takeProbe(instance) }
    Function("takeFailure") { instance: String -> PushStore(context).takeFailure(instance) }
    Function("notificationsAllowed") { NotificationManagerCompat.from(context).areNotificationsEnabled() }

    Function("armFollow") { instance: String, node: String, session: String, generation: Double ->
      LiveCards.arm(context, instance, node, session, generation.toLong())
    }
    Function("disarmFollow") { instance: String, node: String, session: String -> LiveCards.disarm(context, instance, node, session) }
    Function("follows") { instance: String -> LiveStore(context).follows(instance) }
    Function("pendingUnfollows") {
      LiveStore(context).pendingUnfollows().map {
        bundleOf("instance" to it.instance, "node" to it.node, "session" to it.session, "gen" to it.generation.toDouble())
      }
    }
    Function("acknowledgeUnfollow") { instance: String, node: String, session: String, generation: Double ->
      LiveStore(context).acknowledgeUnfollow(Unfollow(instance, node, session, generation.toLong()))
    }
    Function("liveSettings") {
      val store = LiveStore(context)
      bundleOf("followTurns" to store.followTurns, "countsOnly" to store.countsOnly)
    }
    Function("setLiveSettings") { followTurns: Boolean, countsOnly: Boolean ->
      val store = LiveStore(context)
      store.followTurns = followTurns
      store.countsOnly = countsOnly
    }
    Function("promotionStatus") { promotionStatus(context) }
    Function("openPromotionSettings") { openPromotionSettings() }
  }

  private fun open(intent: Intent) {
    val target = appContext.currentActivity ?: context
    if (target == context) intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
    target.startActivity(intent)
  }

  /** Android's page for this app's live updates, else its notification settings. */
  private fun openPromotionSettings() {
    val target = appContext.currentActivity ?: context
    val pages = listOfNotNull(
      Settings.ACTION_APP_NOTIFICATION_PROMOTION_SETTINGS.takeIf { Build.VERSION.SDK_INT >= PROMOTION_SETTINGS_API },
      Settings.ACTION_APP_NOTIFICATION_SETTINGS,
    )
    for (page in pages) {
      val intent = Intent(page).putExtra(Settings.EXTRA_APP_PACKAGE, context.packageName)
      if (target == context) intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
      if (runCatching { target.startActivity(intent) }.isSuccess) return
    }
  }

  private fun playServicesEnabled(): Boolean =
    runCatching { context.packageManager.getApplicationInfo(PLAY_SERVICES, 0).enabled }.getOrDefault(false)

  private fun label(id: String): String = runCatching {
    val manager = context.packageManager
    manager.getApplicationLabel(manager.getApplicationInfo(id, PackageManager.GET_META_DATA)).toString()
  }.getOrDefault(id)
}
