package ai.caudra.android.terminal

import android.os.Build
import android.text.InputType
import android.view.KeyEvent
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputMethodManager

private const val MAX_DELETE = 4096

internal class TerminalInputConnection(
    private val terminal: TerminalView,
    info: EditorInfo,
) : BaseInputConnection(terminal, true) {
    init {
        info.inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD or
            InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
        info.imeOptions = EditorInfo.IME_ACTION_NONE or EditorInfo.IME_FLAG_NO_FULLSCREEN or
            EditorInfo.IME_FLAG_NO_EXTRACT_UI
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            info.imeOptions = info.imeOptions or EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING
        }
        info.initialSelStart = 0
        info.initialSelEnd = 0
    }

    override fun setComposingText(text: CharSequence?, newCursorPosition: Int): Boolean {
        super.setComposingText(text ?: "", newCursorPosition)
        updatePreedit(editable?.toString().orEmpty())
        return true
    }

    private fun updatePreedit(text: String) {
        terminal.preedit = text
        val ime = terminal.context.getSystemService(InputMethodManager::class.java) ?: return
        if (text.isEmpty()) ime.updateSelection(terminal, 0, 0, -1, -1)
        else ime.updateSelection(terminal, text.length, text.length, 0, text.length)
    }

    override fun commitText(text: CharSequence?, newCursorPosition: Int): Boolean {
        val committed = text?.toString().orEmpty()
        super.finishComposingText()
        editable?.clear()
        updatePreedit("")
        if (committed.length > 1 && ('\n' in committed || '\r' in committed)) terminal.insert(committed, false)
        else if (committed.isNotEmpty()) terminal.type(committed)
        return true
    }

    override fun finishComposingText() = commitText(editable, 1)

    override fun deleteSurroundingText(beforeLength: Int, afterLength: Int): Boolean {
        if (beforeLength !in 0..MAX_DELETE || afterLength !in 0..MAX_DELETE) return false
        terminal.type("\u007f".repeat(beforeLength) + "\u001b[3~".repeat(afterLength))
        return true
    }

    override fun deleteSurroundingTextInCodePoints(beforeLength: Int, afterLength: Int) =
        deleteSurroundingText(beforeLength, afterLength)

    override fun performEditorAction(actionCode: Int): Boolean {
        finishComposingText()
        terminal.type("\r")
        return true
    }

    override fun performContextMenuAction(id: Int) = when (id) {
        android.R.id.paste, android.R.id.pasteAsPlainText -> terminal.paste()
        android.R.id.copy -> terminal.copySelection()
        else -> super.performContextMenuAction(id)
    }

    override fun sendKeyEvent(event: KeyEvent): Boolean {
        if (event.action == KeyEvent.ACTION_DOWN && event.keyCode == KeyEvent.KEYCODE_ENTER) {
            finishComposingText()
        }
        return terminal.dispatchKeyEvent(event) || super.sendKeyEvent(event)
    }
}
