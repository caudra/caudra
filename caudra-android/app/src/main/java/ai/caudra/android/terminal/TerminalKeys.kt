package ai.caudra.android.terminal

import android.view.KeyEvent

private const val ESC = "\u001b"
private const val CSI = "$ESC["
private const val SS3 = "${ESC}O"

internal data class TerminalKeys(
    val ctrl: Boolean = false,
    val alt: Boolean = false,
    val shift: Boolean = false,
) {
    fun text(value: String): String {
        if (value.isEmpty()) return ""
        val text = value.replace("\r\n", "\r").replace('\n', '\r')
        val prefix = if (alt) ESC else ""
        if (!ctrl) return prefix + text
        val key = text.first().uppercaseChar()
        val control = when (key) {
            ' ', '2' -> '\u0000'
            in '@'..'_' -> (key.code - '@'.code).toChar()
            in '3'..'7' -> (key.code - '3'.code + 27).toChar()
            '-', '/' -> '\u001f'
            '8', '?' -> '\u007f'
            else -> return prefix + text
        }
        return prefix + control + text.substring(1)
    }

    fun special(code: Int, appCursor: Boolean): String? {
        val modifier = 1 + (if (shift) 1 else 0) + (if (alt) 2 else 0) + (if (ctrl) 4 else 0)
        fun cursor(suffix: Char, app: Boolean = appCursor) = when {
            modifier != 1 -> "${CSI}1;$modifier$suffix"
            app -> SS3 + suffix
            else -> CSI + suffix
        }
        fun numbered(number: Int) = if (modifier == 1) "$CSI$number~" else "$CSI$number;$modifier~"
        return when (code) {
            KeyEvent.KEYCODE_ESCAPE -> text(ESC)
            KeyEvent.KEYCODE_TAB -> if (shift) "${CSI}Z" else text("\t")
            KeyEvent.KEYCODE_ENTER, KeyEvent.KEYCODE_NUMPAD_ENTER -> text("\r")
            KeyEvent.KEYCODE_DEL -> text(if (ctrl) "\b" else "\u007f")
            KeyEvent.KEYCODE_DPAD_UP -> cursor('A')
            KeyEvent.KEYCODE_DPAD_DOWN -> cursor('B')
            KeyEvent.KEYCODE_DPAD_RIGHT -> cursor('C')
            KeyEvent.KEYCODE_DPAD_LEFT -> cursor('D')
            KeyEvent.KEYCODE_MOVE_HOME -> cursor('H')
            KeyEvent.KEYCODE_MOVE_END -> cursor('F')
            KeyEvent.KEYCODE_INSERT -> numbered(2)
            KeyEvent.KEYCODE_FORWARD_DEL -> numbered(3)
            KeyEvent.KEYCODE_PAGE_UP -> numbered(5)
            KeyEvent.KEYCODE_PAGE_DOWN -> numbered(6)
            in KeyEvent.KEYCODE_F1..KeyEvent.KEYCODE_F4 -> cursor('P' + (code - KeyEvent.KEYCODE_F1), true)
            KeyEvent.KEYCODE_F5 -> numbered(15)
            in KeyEvent.KEYCODE_F6..KeyEvent.KEYCODE_F10 -> numbered(17 + code - KeyEvent.KEYCODE_F6)
            in KeyEvent.KEYCODE_F11..KeyEvent.KEYCODE_F12 -> numbered(23 + code - KeyEvent.KEYCODE_F11)
            else -> null
        }
    }
}

internal enum class MouseButton(val code: Int) {
    Press(0), Release(3), Drag(32), Up(64), Down(65), Left(66), Right(67);

    fun report(column: Int, row: Int, sgr: Boolean, utf8: Boolean): ByteArray? {
        val x = column + 1
        val y = row + 1
        if (sgr) {
            val release = this == Release
            val button = if (release) Press.code else code
            return "$CSI<$button;$x;$y${if (release) 'm' else 'M'}".encodeToByteArray()
        }
        if (maxOf(x, y) > (if (utf8) 2015 else 223)) return null
        val report = "${CSI}M" + (code + 32).toChar() + (x + 32).toChar() + (y + 32).toChar()
        return report.toByteArray(if (utf8) Charsets.UTF_8 else Charsets.ISO_8859_1)
    }
}
