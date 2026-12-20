package ai.caudra.android.terminal

import ai.caudra.android.terminalSizes
import ai.caudra.terminal.CellSide
import ai.caudra.terminal.ClipboardPolicy
import ai.caudra.terminal.Frame
import ai.caudra.terminal.MouseMode
import ai.caudra.terminal.ScrollAction
import ai.caudra.terminal.SelectionKind
import ai.caudra.terminal.TerminalConfig
import ai.caudra.terminal.TerminalEmulator
import ai.caudra.terminal.TerminalEvent
import ai.caudra.terminal.TerminalSize
import ai.caudra.terminal.defaultTheme
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.graphics.Canvas
import android.graphics.Rect
import android.os.Bundle
import android.util.TypedValue
import android.view.GestureDetector
import android.view.HapticFeedbackConstants
import android.view.KeyCharacterMap
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.ScaleGestureDetector
import android.view.View
import android.view.accessibility.AccessibilityEvent
import android.view.accessibility.AccessibilityManager
import android.view.accessibility.AccessibilityNodeInfo
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputMethodManager
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import kotlin.math.abs

private const val BLINK_MS = 550L
private const val MAX_WHEEL_STEPS = 32
private const val SCROLLBACK = 10_000u
private const val MAX_COLUMNS = 1000
private const val MAX_ROWS = 500

internal enum class Latch { Off, Next, Locked }

internal class TerminalView(context: Context, private val link: TerminalLink, initialSize: Int) : View(context) {
    private val grid = TerminalGrid(context)
    private var size = TerminalSize(80u, 24u, 1u, 1u)
    private fun newEmulator() = TerminalEmulator(
        TerminalConfig(size, SCROLLBACK, defaultTheme(), ClipboardPolicy.COPY_ONLY, false),
    )
    private var emulator = newEmulator()
    private var receivedOutput = false
    private var frame: Frame? = null
    private var dirty = true
    private var closed = false
    private var fontSize = initialSize.toFloat()
    private var cursorOn = true
    private var deadAccent = 0
    private var focused = false
    private var replaying = false
    private val clipboard = context.getSystemService(ClipboardManager::class.java)
    private val accessibility = context.getSystemService(AccessibilityManager::class.java)
    var pendingCopy by mutableStateOf<String?>(null)
        private set
    var selecting by mutableStateOf(false)
        private set
    var ctrl by mutableStateOf(Latch.Off)
    var alt by mutableStateOf(Latch.Off)
    var preedit = ""
        set(value) {
            field = value
            invalidate()
        }

    init {
        isFocusableInTouchMode = true
        isClickable = true
        importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_YES
    }

    private val flush = Runnable { if (!closed) events(emulator.flushSync(), replaying) }
    private val blink = Runnable {
        cursorOn = !cursorOn
        invalidate()
    }

    fun close() {
        closed = true
        removeCallbacks(flush)
        removeCallbacks(blink)
        emulator.close()
    }

    fun output(bytes: ByteArray, replay: Boolean, first: Boolean) {
        if (closed) return
        if (first && receivedOutput) {
            emulator.close()
            emulator = newEmulator()
            emulator.encodeFocus(focused)
            frame = null
            selecting = false
        } else if (replaying && !replay) emulator.flushSync()
        receivedOutput = true
        replaying = replay
        events(emulator.feed(bytes), replay)
        removeCallbacks(flush)
        emulator.syncPendingMillis()?.let { postDelayed(flush, it.toLong()) }
    }

    private fun events(events: List<TerminalEvent>, replay: Boolean) {
        if (!replay) for (event in events) {
            when (event) {
                is TerminalEvent.Reply -> link.input(event.bytes)
                is TerminalEvent.Bell -> performHapticFeedback(HapticFeedbackConstants.VIRTUAL_KEY)
                is TerminalEvent.ClipboardStore -> if (pendingCopy == null) pendingCopy = event.text
                else -> Unit
            }
        }
        refresh()
    }

    private fun refresh() {
        dirty = true
        cursorOn = true
        postInvalidateOnAnimation()
    }

    override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) = resize()

    private fun resize() {
        if (closed || width <= 0 || height <= 0) return
        grid.measure(TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_SP, fontSize, resources.displayMetrics))
        val cols = (width / grid.cellWidth).coerceIn(2, MAX_COLUMNS)
        val rows = (height / grid.cellHeight).coerceIn(1, MAX_ROWS)
        val next = TerminalSize(cols.toUShort(), rows.toUShort(), grid.cellWidth.toUShort(), grid.cellHeight.toUShort())
        if (next != size) {
            size = next
            emulator.resize(next)
            link.resize(cols, rows, grid.cellWidth, grid.cellHeight)
            frame = null
        }
        refresh()
    }

    override fun onDraw(canvas: Canvas) {
        if (closed) return
        if (dirty) {
            val update = emulator.render(frame == null)
            grid.update(update)
            frame = update
            dirty = false
            if (accessibility?.isEnabled == true && update.lines.isNotEmpty()) {
                sendAccessibilityEvent(AccessibilityEvent.TYPE_WINDOW_CONTENT_CHANGED)
            }
        }
        val current = frame ?: return
        removeCallbacks(blink)
        val blinking = current.cursor.blinking && focused && current.modes.showCursor
        if (blinking) postDelayed(blink, BLINK_MS)
        val saved = canvas.save()
        canvas.clipRect(0, 0, width, height)
        grid.draw(canvas, current, preedit, current.modes.showCursor && (!blinking || cursorOn))
        canvas.restoreToCount(saved)
    }

    override fun onCheckIsTextEditor() = true

    override fun onCreateInputConnection(outAttrs: EditorInfo) = TerminalInputConnection(this, outAttrs)

    fun keyboard(show: Boolean) {
        val ime = context.getSystemService(InputMethodManager::class.java) ?: return
        if (show) {
            requestFocusFromTouch()
            post { if (!closed) ime.showSoftInput(this, 0) }
        } else {
            ime.hideSoftInputFromWindow(windowToken, 0)
        }
    }

    override fun onFocusChanged(gainFocus: Boolean, direction: Int, previouslyFocusedRect: Rect?) {
        super.onFocusChanged(gainFocus, direction, previouslyFocusedRect)
        reportFocus()
    }

    override fun onWindowFocusChanged(hasWindowFocus: Boolean) {
        super.onWindowFocusChanged(hasWindowFocus)
        reportFocus()
    }

    private fun reportFocus() {
        val next = hasFocus() && hasWindowFocus()
        if (closed || focused == next) return
        focused = next
        val report = emulator.encodeFocus(next)
        if (link.connected && report.isNotEmpty()) link.input(report)
        invalidate()
    }

    private fun send(bytes: ByteArray): Boolean {
        if (closed || !link.input(bytes)) return false
        if (selecting) clearSelection()
        if (frame?.displayOffset != 0u) emulator.scroll(ScrollAction.Bottom)
        if (ctrl == Latch.Next) ctrl = Latch.Off
        if (alt == Latch.Next) alt = Latch.Off
        refresh()
        return true
    }

    private fun keys(event: KeyEvent? = null) = TerminalKeys(
        ctrl = ctrl != Latch.Off || event?.isCtrlPressed == true,
        alt = alt != Latch.Off || event?.isAltPressed == true && !event.isAltRightPressed(),
        shift = event?.isShiftPressed == true,
    )

    private fun KeyEvent.isAltRightPressed() = metaState and KeyEvent.META_ALT_RIGHT_ON != 0

    fun type(text: String) = send(keys().text(text).encodeToByteArray())

    fun key(code: Int) {
        if (!closed) keys().special(code, emulator.modes().appCursor)?.let { send(it.encodeToByteArray()) }
    }

    override fun onKeyDown(keyCode: Int, event: KeyEvent): Boolean {
        if (closed || event.isMetaPressed || keyCode == KeyEvent.KEYCODE_BACK) return super.onKeyDown(keyCode, event)
        if (event.isCtrlPressed && event.isShiftPressed) {
            if (keyCode == KeyEvent.KEYCODE_V) return paste()
            if (keyCode == KeyEvent.KEYCODE_C && selecting) return copySelection()
        }
        val keys = keys(event)
        val special = keys.special(keyCode, emulator.modes().appCursor)
        if (special != null) return send(special.encodeToByteArray())
        val ignored = KeyEvent.META_CTRL_MASK or (if (event.isAltRightPressed()) 0 else KeyEvent.META_ALT_MASK)
        val unicode = event.getUnicodeChar(event.metaState and ignored.inv())
        if (unicode == 0) return super.onKeyDown(keyCode, event)
        if (unicode and KeyCharacterMap.COMBINING_ACCENT != 0) {
            deadAccent = unicode and KeyCharacterMap.COMBINING_ACCENT_MASK
            return true
        }
        val accent = deadAccent
        deadAccent = 0
        val composed = if (accent == 0) unicode else KeyCharacterMap.getDeadChar(accent, unicode)
        val value = if (composed == 0) String(intArrayOf(accent, unicode), 0, 2) else String(Character.toChars(composed))
        return send(keys.text(value).encodeToByteArray())
    }

    fun insert(text: String, enter: Boolean): Boolean {
        if (closed) return false
        val content = if (text.isEmpty()) byteArrayOf() else emulator.encodePaste(text)
        return send(if (enter) content + '\r'.code.toByte() else content)
    }

    fun paste(): Boolean {
        val text = clipboard?.primaryClip?.getItemAt(0)?.text ?: return false
        return insert(text.toString(), false)
    }

    fun answerCopy(allow: Boolean) {
        if (allow) pendingCopy?.let { clipboard?.setPrimaryClip(ClipData.newPlainText("Terminal", it)) }
        pendingCopy = null
    }

    fun copySelection(): Boolean {
        if (closed) return false
        val text = emulator.selectionText() ?: return false
        clipboard?.setPrimaryClip(ClipData.newPlainText("Terminal", text))
        clearSelection()
        return true
    }

    fun clearSelection() {
        selecting = false
        emulator.clearSelection()
        refresh()
    }

    fun selectAll() {
        emulator.selectStart(0u, 0u, CellSide.LEFT, SelectionKind.SIMPLE)
        emulator.selectUpdate((size.rows - 1u).toUShort(), (size.columns - 1u).toUShort(), CellSide.RIGHT)
        selecting = true
        refresh()
    }

    private fun row(event: MotionEvent) = (event.y / grid.cellHeight).toInt().coerceIn(0, size.rows.toInt() - 1)
    private fun column(event: MotionEvent) = (event.x / grid.cellWidth).toInt().coerceIn(0, size.columns.toInt() - 1)

    private fun mouse(event: MotionEvent, button: MouseButton, count: Int = 1): Boolean {
        val modes = emulator.modes()
        if (modes.mouse == MouseMode.NONE || selecting) return false
        if (button == MouseButton.Drag && modes.mouse == MouseMode.CLICK) return true
        val report = button.report(column(event), row(event), modes.sgrMouse, modes.utf8Mouse) ?: return false
        repeat(count) { link.input(report) }
        return true
    }

    private fun scroll(event: MotionEvent, steps: Int, horizontal: Boolean = false) {
        val count = abs(steps).coerceAtMost(MAX_WHEEL_STEPS)
        val button = if (horizontal) {
            if (steps > 0) MouseButton.Left else MouseButton.Right
        } else {
            if (steps > 0) MouseButton.Up else MouseButton.Down
        }
        if (mouse(event, button, count)) return
        val modes = emulator.modes()
        if (modes.altScreen && modes.alternateScroll) {
            val code = when (button) {
                MouseButton.Left -> KeyEvent.KEYCODE_DPAD_LEFT
                MouseButton.Right -> KeyEvent.KEYCODE_DPAD_RIGHT
                MouseButton.Up -> KeyEvent.KEYCODE_DPAD_UP
                else -> KeyEvent.KEYCODE_DPAD_DOWN
            }
            TerminalKeys().special(code, modes.appCursor)?.let { link.input(it.repeat(count)) }
        } else if (!horizontal) {
            emulator.scroll(ScrollAction.Lines(steps))
            refresh()
        }
    }

    private var dragging = false
    private var handle: CellSide? = null
    private var mouseDown = false
    private var distance = 0f
    private val zoom = ScaleGestureDetector(context, object : ScaleGestureDetector.SimpleOnScaleGestureListener() {
        override fun onScale(detector: ScaleGestureDetector): Boolean {
            fontSize = (fontSize * detector.scaleFactor).coerceIn(terminalSizes.first.toFloat(), terminalSizes.last.toFloat())
            resize()
            return true
        }
    })
    private val gestures = GestureDetector(context, object : GestureDetector.SimpleOnGestureListener() {
        override fun onDown(e: MotionEvent): Boolean {
            distance = 0f
            return true
        }

        override fun onSingleTapUp(e: MotionEvent): Boolean {
            if (selecting) clearSelection()
            else if (mouse(e, MouseButton.Press)) mouse(e, MouseButton.Release)
            return performClick()
        }

        override fun onLongPress(e: MotionEvent) {
            if (closed) return
            performHapticFeedback(HapticFeedbackConstants.LONG_PRESS)
            mouseDown = mouse(e, MouseButton.Press)
            if (!mouseDown) {
                emulator.selectStart(row(e).toUShort(), column(e).toUShort(), CellSide.LEFT, SelectionKind.SEMANTIC)
                selecting = true
                dragging = true
                refresh()
            }
        }

        override fun onScroll(e1: MotionEvent?, e2: MotionEvent, dx: Float, dy: Float): Boolean {
            if (zoom.isInProgress || e1 == null || e2.pointerCount != 1) return false
            val horizontal = abs(e2.x - e1.x) > abs(e2.y - e1.y)
            distance -= if (horizontal) dx / grid.cellWidth else dy / grid.cellHeight
            val steps = distance.toInt()
            if (steps != 0) {
                distance -= steps
                scroll(e2, steps, horizontal)
            }
            return true
        }
    })

    private fun grabHandle(event: MotionEvent) {
        val start = grid.start ?: return
        val end = grid.end ?: return
        val left = start.distance(event.x, event.y)
        val right = end.distance(event.x, event.y)
        if (minOf(left, right) > grid.cellHeight) return
        val anchor = if (left < right) end else start
        val side = if (left < right) CellSide.RIGHT else CellSide.LEFT
        val edge = if (left < right) CellSide.LEFT else CellSide.RIGHT
        handle = edge
        emulator.selectStart(anchor.row, anchor.column, side, SelectionKind.SIMPLE)
        val other = if (left < right) start else end
        emulator.selectUpdate(other.row, other.column, edge)
    }

    override fun onTouchEvent(event: MotionEvent): Boolean {
        if (closed) return false
        if (selecting && event.actionMasked == MotionEvent.ACTION_DOWN) grabHandle(event)
        handle?.let { edge ->
            when (event.actionMasked) {
                MotionEvent.ACTION_MOVE -> {
                    emulator.selectUpdate(row(event).toUShort(), column(event).toUShort(), edge)
                    refresh()
                }
                MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> handle = null
            }
            return true
        }
        zoom.onTouchEvent(event)
        gestures.onTouchEvent(event)
        when (event.actionMasked) {
            MotionEvent.ACTION_MOVE -> if (mouseDown) mouse(event, MouseButton.Drag) else if (dragging) {
                emulator.selectUpdate(row(event).toUShort(), column(event).toUShort(), CellSide.RIGHT)
                refresh()
            }
            MotionEvent.ACTION_CANCEL, MotionEvent.ACTION_UP -> {
                if (mouseDown) mouse(event, MouseButton.Release)
                mouseDown = false
                dragging = false
            }
        }
        return true
    }

    override fun performClick(): Boolean {
        super.performClick()
        requestFocusFromTouch()
        return true
    }

    override fun onGenericMotionEvent(event: MotionEvent): Boolean {
        if (closed || event.action != MotionEvent.ACTION_SCROLL) return super.onGenericMotionEvent(event)
        scroll(event, event.getAxisValue(MotionEvent.AXIS_VSCROLL).toInt())
        return true
    }

    override fun onInitializeAccessibilityNodeInfo(info: AccessibilityNodeInfo) {
        super.onInitializeAccessibilityNodeInfo(info)
        info.text = grid.visibleText()
        info.isScrollable = true
        info.addAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_SCROLL_BACKWARD)
        info.addAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_SCROLL_FORWARD)
        info.addAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_PASTE)
        info.addAction(AccessibilityNodeInfo.AccessibilityAction(android.R.id.selectAll, "Select visible text"))
        if (selecting) info.addAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_COPY)
    }

    override fun performAccessibilityAction(action: Int, arguments: Bundle?): Boolean {
        if (closed) return false
        when (action) {
            android.R.id.selectAll -> selectAll()
            AccessibilityNodeInfo.ACTION_PASTE -> return paste()
            AccessibilityNodeInfo.ACTION_COPY -> return copySelection()
            AccessibilityNodeInfo.ACTION_SCROLL_FORWARD -> emulator.scroll(ScrollAction.PageDown)
            AccessibilityNodeInfo.ACTION_SCROLL_BACKWARD -> emulator.scroll(ScrollAction.PageUp)
            else -> return super.performAccessibilityAction(action, arguments)
        }
        refresh()
        return true
    }
}
