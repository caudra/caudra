package ai.caudra.terminalkeys

import android.view.InputDevice
import android.view.KeyEvent
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class VolumeKeysTest {
  @Test
  fun the_phone_s_volume_keys_hold_ctrl_and_fn() {
    assertEquals(VolumeKey.DOWN, terminalVolumeKey(KeyEvent.KEYCODE_VOLUME_DOWN, InputDevice.KEYBOARD_TYPE_NON_ALPHABETIC, false))
    assertEquals(VolumeKey.UP, terminalVolumeKey(KeyEvent.KEYCODE_VOLUME_UP, InputDevice.KEYBOARD_TYPE_NON_ALPHABETIC, false))
    assertEquals(VolumeKey.DOWN, terminalVolumeKey(KeyEvent.KEYCODE_VOLUME_DOWN, null, false))
  }

  @Test
  fun a_full_hardware_keyboard_keeps_its_volume_keys() {
    assertNull(terminalVolumeKey(KeyEvent.KEYCODE_VOLUME_DOWN, InputDevice.KEYBOARD_TYPE_ALPHABETIC, false))
    assertNull(terminalVolumeKey(KeyEvent.KEYCODE_VOLUME_UP, InputDevice.KEYBOARD_TYPE_ALPHABETIC, false))
  }

  @Test
  fun a_virtual_keyboard_s_volume_keys_hold_ctrl_and_fn() {
    assertEquals(VolumeKey.UP, terminalVolumeKey(KeyEvent.KEYCODE_VOLUME_UP, InputDevice.KEYBOARD_TYPE_ALPHABETIC, true))
  }

  @Test
  fun other_keys_pass() {
    assertNull(terminalVolumeKey(KeyEvent.KEYCODE_VOLUME_MUTE, InputDevice.KEYBOARD_TYPE_NON_ALPHABETIC, false))
    assertNull(terminalVolumeKey(KeyEvent.KEYCODE_BACK, null, false))
  }
}
