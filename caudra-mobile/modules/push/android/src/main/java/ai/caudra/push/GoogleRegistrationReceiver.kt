package ai.caudra.push

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.util.Log
import androidx.core.os.bundleOf
import org.unifiedpush.android.connector.UnifiedPush

private const val TAG = "CaudraPush"
private const val ERROR = "error"
private const val GOOGLE_PREFIX = "GOOGLE:"

/**
 * The registration failure a Play services error names, as the app reports it. None once the phone pushes through
 * another distributor than the embedded Google one (`own`), as an answer that arrives late belongs to the old channel.
 */
internal fun googleFailure(error: String?, distributor: String?, own: String): String? =
  error?.takeIf { it.isNotBlank() && distributor == own }?.let { "$GOOGLE_PREFIX$it" }

/**
 * Hears Play services refuse a registration, which the embedded FCM distributor only logs, and fails every server
 * still waiting for an endpoint. Declared only in builds with Google push; the distributor's own receiver still
 * takes the answers that carry a token. Play services names no server in its refusal, so it cannot be matched to one.
 */
class GoogleRegistrationReceiver : BroadcastReceiver() {
  override fun onReceive(context: Context, intent: Intent) {
    val reason = googleFailure(intent.getStringExtra(ERROR), UnifiedPush.getSavedDistributor(context), context.packageName) ?: return
    Log.w(TAG, "Google Play services refused the registration reason=$reason")
    val store = PushStore(context)
    for (instance in store.allowedInstances().filter { store.subscription(it) == null }) {
      store.saveFailure(instance, reason)
      PushEvents.emit("failed", bundleOf("reason" to reason, "instance" to instance))
    }
  }
}
