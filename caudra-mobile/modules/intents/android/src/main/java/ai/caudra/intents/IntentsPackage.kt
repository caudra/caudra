package ai.caudra.intents

import android.app.Activity
import android.content.Context
import android.content.Intent
import android.os.Bundle
import expo.modules.core.interfaces.Package
import expo.modules.core.interfaces.ReactActivityLifecycleListener

/** Hands shares the main activity receives to the inbox, at launch and while it runs. */
class IntentsPackage : Package {
  override fun createReactActivityLifecycleListeners(activityContext: Context): List<ReactActivityLifecycleListener> = listOf(ShareListener)
}

private object ShareListener : ReactActivityLifecycleListener {
  override fun onCreate(activity: Activity, savedInstanceState: Bundle?) {
    val relaunched = savedInstanceState != null || activity.intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY != 0
    if (!relaunched) SharedInbox.receive(activity.intent)
  }

  override fun onNewIntent(intent: Intent): Boolean {
    SharedInbox.receive(intent)
    return false
  }
}
