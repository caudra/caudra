package ai.caudra.terminalkeys

import android.view.InputDevice
import android.view.KeyEvent

/** A volume key a terminal reads as a latch: down holds Ctrl, up holds Fn, for the next key. */
enum class VolumeKey(val label: String) {
  DOWN("down"),
  UP("up"),
}

/**
 * The volume key `keyCode` names, unless a full hardware keyboard sent it: such a keyboard's own volume keys stay
 * volume keys, as in Termux. A virtual device, as `adb shell input` uses, is no hardware keyboard.
 */
fun terminalVolumeKey(keyCode: Int, keyboardType: Int?, virtual: Boolean): VolumeKey? {
  if (keyboardType == InputDevice.KEYBOARD_TYPE_ALPHABETIC && !virtual) return null
  return when (keyCode) {
    KeyEvent.KEYCODE_VOLUME_DOWN -> VolumeKey.DOWN
    KeyEvent.KEYCODE_VOLUME_UP -> VolumeKey.UP
    else -> null
  }
}

/** Whether a terminal takes the volume keys now, and who hears of them. */
internal object VolumeKeys {
  @Volatile var enabled = false
  @Volatile var listener: ((VolumeKey) -> Unit)? = null

  fun claimed(keyCode: Int, event: KeyEvent?): VolumeKey? {
    if (!enabled) return null
    val device = event?.device
    return terminalVolumeKey(keyCode, device?.keyboardType, device?.isVirtual ?: false)
  }
}
