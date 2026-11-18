package ai.caudra.push

import android.app.AlertDialog
import android.content.Context
import android.content.pm.PackageManager
import androidx.core.os.bundleOf
import androidx.core.app.NotificationManagerCompat
import expo.modules.kotlin.Promise
import expo.modules.kotlin.exception.CodedException
import expo.modules.kotlin.modules.Module
import expo.modules.kotlin.modules.ModuleDefinition
import org.unifiedpush.android.connector.UnifiedPush

private const val EVENT = "onPushEvent"
private const val REGISTRATION_NOTE = "Caudra notifies you when a session needs you"
private const val DISTRIBUTOR_TITLE = "Choose a push service"

class PushModule : Module() {
  private val context: Context
    get() = appContext.reactContext ?: throw CodedException("The app context is not ready")

  override fun definition() = ModuleDefinition {
    Name("CaudraPush")
    Events(EVENT)

    OnCreate {
      PushEvents.sink = { type, body ->
        body.putString("type", type)
        sendEvent(EVENT, body)
      }
    }

    OnDestroy {
      PushEvents.sink = null
    }

    Function("distributors") {
      val saved = UnifiedPush.getSavedDistributor(context)
      UnifiedPush.getDistributors(context).map { id ->
        bundleOf(
          "id" to id,
          "name" to label(id),
          "embedded" to (id == context.packageName),
          "saved" to (id == saved),
        )
      }
    }

    Function("useDistributor") { id: String? ->
      if (id == null) UnifiedPush.removeDistributor(context) else UnifiedPush.saveDistributor(context, id)
    }

    AsyncFunction("useCurrentOrDefaultDistributor") { promise: Promise ->
      val activity = appContext.currentActivity ?: return@AsyncFunction promise.reject(CodedException("No activity to ask from"))
      UnifiedPush.tryUseCurrentOrDefaultDistributor(activity) { chosen ->
        promise.resolve(if (chosen) UnifiedPush.getSavedDistributor(activity) else null)
      }
    }

    Function("registerInstance") { vapid: String, instance: String ->
      PushStore(context).allow(instance, true)
      UnifiedPush.register(context, instance, REGISTRATION_NOTE, vapid)
    }

    Function("unregisterInstance") { instance: String ->
      PushStore(context).allow(instance, false)
      UnifiedPush.unregister(context, instance)
      PushStore(context).clear(instance)
      PushNotifications.cancel(context, instance)
    }

    Function("subscriptionFor") { instance: String -> PushStore(context).subscription(instance) }
    Function("takeUnregistered") { PushStore(context).takeUnregistered() }
    Function("takeOpenedNotification") { PushStore(context).takeOpenedNotification() }
    Function("notificationsAllowed") { NotificationManagerCompat.from(context).areNotificationsEnabled() }
    Function("testNotification") { instance: String -> PushNotifications.test(context, instance) }

    AsyncFunction("pickDistributor") { promise: Promise ->
      val activity = appContext.currentActivity ?: return@AsyncFunction promise.reject(CodedException("No activity to ask from"))
      activity.runOnUiThread {
        val distributors = UnifiedPush.getDistributors(activity)
        AlertDialog.Builder(activity)
          .setTitle(DISTRIBUTOR_TITLE)
          .setItems(distributors.map { label(it) }.toTypedArray()) { _, index -> promise.resolve(distributors[index]) }
          .setNegativeButton(android.R.string.cancel) { _, _ -> promise.resolve(null) }
          .setOnCancelListener { promise.resolve(null) }
          .show()
      }
    }
  }

  private fun label(id: String): String = runCatching {
    val manager = context.packageManager
    manager.getApplicationLabel(manager.getApplicationInfo(id, PackageManager.GET_META_DATA)).toString()
  }.getOrDefault(id)
}
