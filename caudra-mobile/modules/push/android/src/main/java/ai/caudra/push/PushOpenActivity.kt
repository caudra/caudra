package ai.caudra.push

import android.app.Activity
import android.os.Bundle
import androidx.core.os.bundleOf

internal const val EXTRA_PATH = "ai.caudra.push.PATH"
internal const val EXTRA_INSTANCE = "ai.caudra.push.INSTANCE"

/**
 * Where a tapped notification lands. Keeps the route for JavaScript to take, then
 * brings the app forward, since a cold start would otherwise lose the route.
 */
class PushOpenActivity : Activity() {
  override fun onCreate(savedInstanceState: Bundle?) {
    super.onCreate(savedInstanceState)
    intent.getStringExtra(EXTRA_PATH)?.let { path ->
      val instance = intent.getStringExtra(EXTRA_INSTANCE) ?: return@let
      PushStore(this).saveOpened(path, instance)
      PushEvents.emit("opened", bundleOf("path" to path, "instance" to instance))
    }
    packageManager.getLaunchIntentForPackage(packageName)?.let(::startActivity)
    finish()
  }
}
