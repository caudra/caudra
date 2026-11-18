package ai.caudra.intents

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import androidx.core.content.pm.ShortcutInfoCompat
import androidx.core.content.pm.ShortcutManagerCompat
import androidx.core.graphics.drawable.IconCompat
import expo.modules.kotlin.exception.CodedException
import expo.modules.kotlin.modules.Module
import expo.modules.kotlin.modules.ModuleDefinition
import expo.modules.kotlin.records.Field
import expo.modules.kotlin.records.Record

private const val SHARED_EVENT = "shared"

/** A launcher shortcut that opens `url`, one of the app's own links. */
class Shortcut : Record {
  @Field val id: String = ""
  @Field val label: String = ""
  @Field val url: String = ""
}

class IntentsModule : Module() {
  private val context: Context
    get() = appContext.reactContext ?: throw CodedException("The app context is not ready")

  override fun definition() = ModuleDefinition {
    Name("CaudraIntents")
    Events(SHARED_EVENT)

    OnCreate {
      SharedInbox.listener = { sendEvent(SHARED_EVENT, Bundle()) }
    }

    OnDestroy {
      SharedInbox.listener = null
    }

    AsyncFunction("takeShared") { limits: ShareLimits ->
      SharedInbox.take()?.let { copyShared(context, it, limits) }
    }

    Function("setShortcuts") { shortcuts: List<Shortcut> ->
      val most = ShortcutManagerCompat.getMaxShortcutCountPerActivity(context)
      ShortcutManagerCompat.setDynamicShortcuts(context, shortcuts.take(most).map { shortcutInfo(context, it) })
    }
  }
}

private fun shortcutInfo(context: Context, shortcut: Shortcut): ShortcutInfoCompat =
  ShortcutInfoCompat.Builder(context, shortcut.id)
    .setShortLabel(shortcut.label)
    .setLongLabel(shortcut.label)
    .setIcon(IconCompat.createWithResource(context, context.applicationInfo.icon))
    .setIntent(Intent(Intent.ACTION_VIEW, Uri.parse(shortcut.url)).setPackage(context.packageName))
    .build()
