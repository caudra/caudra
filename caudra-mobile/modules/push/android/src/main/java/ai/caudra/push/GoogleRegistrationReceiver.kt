package ai.caudra.push

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.util.Log
import androidx.core.os.bundleOf

private const val TAG = "CaudraPush"
private const val ERROR = "error"
private const val GOOGLE_PREFIX = "GOOGLE:"

/** The registration failure a Play services error names, as the app reports it. */
internal fun googleFailure(error: String?): String? = error?.takeIf(String::isNotBlank)?.let { "$GOOGLE_PREFIX$it" }

/**
 * Hears Play services refuse a registration, which the embedded FCM distributor only logs, and fails every server
 * still waiting for an endpoint. Declared only in builds with Google push; the distributor's own receiver still
 * takes the answers that carry a token.
 */
class GoogleRegistrationReceiver : BroadcastReceiver() {
  override fun onReceive(context: Context, intent: Intent) {
    val reason = googleFailure(intent.getStringExtra(ERROR)) ?: return
    Log.w(TAG, "Google Play services refused the registration reason=$reason")
    val store = PushStore(context)
    for (instance in store.allowedInstances().filter { store.subscription(it) == null }) {
      store.saveFailure(instance, reason)
      PushEvents.emit("failed", bundleOf("reason" to reason, "instance" to instance))
    }
  }
}
