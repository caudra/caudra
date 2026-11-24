package ai.caudra.terminalkeys

import android.view.HapticFeedbackConstants
import expo.modules.kotlin.functions.Queues
import expo.modules.kotlin.modules.Module
import expo.modules.kotlin.modules.ModuleDefinition

private const val VOLUME_KEY_EVENT = "onVolumeKey"

class TerminalKeysModule : Module() {
  override fun definition() = ModuleDefinition {
    Name("CaudraTerminalKeys")
    Events(VOLUME_KEY_EVENT)

    OnCreate {
      VolumeKeys.listener = { key -> sendEvent(VOLUME_KEY_EVENT, mapOf("key" to key.label)) }
    }

    OnDestroy {
      VolumeKeys.listener = null
      VolumeKeys.enabled = false
    }

    Function("setVolumeKeys") { enabled: Boolean -> VolumeKeys.enabled = enabled }

    // The system's key click: it follows the touch feedback setting and needs no vibrate permission.
    AsyncFunction("tap") {
      appContext.currentActivity?.window?.decorView?.performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP)
      Unit
    }.runOnQueue(Queues.MAIN)
  }
}
