package ai.caudra.android.terminal

import android.view.KeyEvent
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class TerminalKeysTest {
    @Test fun ctrlAndAltApplyOnlyToTheFirstCommittedCharacter() {
        val keys = TerminalKeys(ctrl = true, alt = true)
        assertEquals("\u001b\u0003c", keys.text("Cc"))
        assertEquals("\u001b\u0000", keys.text(" "))
        assertEquals("\u001b\u001b", keys.text("["))
        assertEquals("\u001b東京\rمرحبا\re\u0301", keys.text("東京\r\nمرحبا\ne\u0301"))
        assertEquals("", keys.text(""))
    }

    @Test fun specialKeysRespectCursorModeAndXtermModifiers() {
        val plain = TerminalKeys()
        assertEquals("\u001b[D", plain.special(KeyEvent.KEYCODE_DPAD_LEFT, false))
        assertEquals("\u001bOD", plain.special(KeyEvent.KEYCODE_DPAD_LEFT, true))
        assertEquals("\u001bOP", plain.special(KeyEvent.KEYCODE_F1, false))
        assertEquals("\u001b[24~", plain.special(KeyEvent.KEYCODE_F12, true))
        val chord = TerminalKeys(ctrl = true, shift = true)
        assertEquals("\u001b[1;6D", chord.special(KeyEvent.KEYCODE_DPAD_LEFT, true))
        assertEquals("\u001b[5;6~", chord.special(KeyEvent.KEYCODE_PAGE_UP, false))
        assertEquals("\u001b\r", TerminalKeys(alt = true).special(KeyEvent.KEYCODE_ENTER, false))
        assertNull(plain.special(KeyEvent.KEYCODE_BACK, false))
    }

    @Test fun mouseCoordinatesAreOneBasedAndLegacyReportsAreRawBytes() {
        assertEquals("\u001b[<0;8;2m", MouseButton.Release.report(7, 1, true, false)?.decodeToString())
        assertEquals("\u001b[<65;1;1M", MouseButton.Down.report(0, 0, true, false)?.decodeToString())
        assertArrayEquals(byteArrayOf(27, 91, 77, 32, -1, 33), MouseButton.Press.report(222, 0, false, false))
        assertNull(MouseButton.Press.report(223, 0, false, false))
        assertEquals("\u001b[M \u0100!", MouseButton.Press.report(223, 0, false, true)?.decodeToString())
    }
}
