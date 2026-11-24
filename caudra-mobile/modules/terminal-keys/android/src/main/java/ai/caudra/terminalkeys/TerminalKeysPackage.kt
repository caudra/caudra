package ai.caudra.terminalkeys

import android.content.Context
import android.view.KeyEvent
import expo.modules.core.interfaces.Package
import expo.modules.core.interfaces.ReactActivityHandler

/** Hands the main activity's volume keys to a terminal that takes them, which consumes the press, its repeats and
 * its release, so the volume stays as it was. */
class TerminalKeysPackage : Package {
  override fun createReactActivityHandlers(activityContext: Context): List<ReactActivityHandler> = listOf(VolumeKeyHandler)
}

private object VolumeKeyHandler : ReactActivityHandler {
  override fun onKeyDown(keyCode: Int, event: KeyEvent?): Boolean {
    val key = VolumeKeys.claimed(keyCode, event) ?: return false
    if (event == null || event.repeatCount == 0) VolumeKeys.listener?.invoke(key)
    return true
  }

  override fun onKeyUp(keyCode: Int, event: KeyEvent): Boolean = VolumeKeys.claimed(keyCode, event) != null

  override fun onKeyLongPress(keyCode: Int, event: KeyEvent?): Boolean = VolumeKeys.claimed(keyCode, event) != null
}
