package ai.caudra.android.terminal

import ai.caudra.terminal.CursorShape
import ai.caudra.terminal.Frame
import ai.caudra.terminal.FrameLine
import ai.caudra.terminal.TextRun
import ai.caudra.terminal.Underline
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Typeface
import kotlin.math.ceil
import kotlin.math.hypot
import kotlin.math.roundToInt

private const val SELECTION = 0x668A80FF

internal data class Handle(val row: UShort, val column: UShort, val x: Float, val y: Float) {
    fun distance(px: Float, py: Float) = hypot(x - px, y - py)
}

internal class TerminalGrid {
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG).apply { typeface = Typeface.MONOSPACE }
    private var lines = emptyArray<FrameLine?>()
    var cellWidth = 1
        private set
    var cellHeight = 1
        private set
    private var baseline = 0f
    var start: Handle? = null
        private set
    var end: Handle? = null
        private set

    fun measure(size: Float) {
        paint.textSize = size
        paint.textScaleX = 1f
        paint.isFakeBoldText = false
        paint.textSkewX = 0f
        cellWidth = paint.measureText("M").roundToInt().coerceAtLeast(1)
        val metrics = paint.fontMetrics
        cellHeight = ceil(metrics.bottom - metrics.top).toInt().coerceAtLeast(1)
        baseline = -metrics.top
        paint.strokeWidth = (size / 16).coerceAtLeast(1f)
    }

    fun update(frame: Frame) {
        if (frame.full || lines.size != frame.rows.toInt()) lines = arrayOfNulls(frame.rows.toInt())
        for (line in frame.lines) lines[line.row.toInt()] = line
    }

    fun visibleText() = lines.joinToString("\n") { line ->
        buildString {
            var column = 0
            for (run in line?.runs.orEmpty()) {
                repeat(run.column.toInt() - column) { append(' ') }
                append(run.text)
                column = run.column.toInt() + run.columns.toInt()
            }
        }.trimEnd()
    }.trimEnd()

    fun draw(canvas: Canvas, frame: Frame, preedit: String, showCursor: Boolean) {
        val background = frame.background.toInt()
        canvas.drawColor(background)
        start = null
        end = null
        for (line in lines) {
            if (line == null) continue
            val y = line.row.toFloat() * cellHeight
            for (run in line.runs) {
                val x = run.column.toFloat() * cellWidth
                val right = x + run.columns.toFloat() * cellWidth
                if (run.background.toInt() != background) {
                    paint.color = run.background.toInt()
                    canvas.drawRect(x, y, right, y + cellHeight, paint)
                }
                if (run.selected) {
                    if (start == null) start = Handle(line.row, run.column, x, y)
                    end = Handle(line.row, (run.column + run.columns - 1u).toUShort(), right, y + cellHeight)
                    paint.color = SELECTION
                    canvas.drawRect(x, y, right, y + cellHeight, paint)
                }
                drawRun(canvas, run, y, run.foreground.toInt())
                if (run.underline != Underline.NONE) {
                    paint.color = (run.underlineColor ?: run.foreground).toInt()
                    val bottom = y + cellHeight - paint.strokeWidth
                    canvas.drawLine(x, bottom, right, bottom, paint)
                    if (run.underline == Underline.DOUBLE) {
                        val second = bottom - paint.strokeWidth * 2
                        canvas.drawLine(x, second, right, second, paint)
                    }
                }
            }
        }
        paint.color = 0xFFB5ABFF.toInt()
        start?.let { canvas.drawCircle(it.x, it.y, cellHeight / 3f, paint) }
        end?.let { canvas.drawCircle(it.x, it.y, cellHeight / 3f, paint) }
        val cursor = frame.cursor
        val x = cursor.column.toFloat() * cellWidth
        val y = cursor.row.toFloat() * cellHeight
        val right = x + if (cursor.wide) cellWidth * 2 else cellWidth
        val bottom = y + cellHeight
        paint.color = cursor.color.toInt()
        if (showCursor) when (cursor.shape) {
            CursorShape.BLOCK -> {
                canvas.drawRect(x, y, right, bottom, paint)
                val run = lines.getOrNull(cursor.row.toInt())?.runs?.firstOrNull {
                    cursor.column >= it.column && cursor.column.toInt() < it.column.toInt() + it.columns.toInt()
                }
                if (run != null) {
                    canvas.save()
                    canvas.clipRect(x, y, right, bottom)
                    drawRun(canvas, run, y, run.background.toInt())
                    canvas.restore()
                }
            }
            CursorShape.UNDERLINE -> canvas.drawRect(x, bottom - paint.strokeWidth * 2, right, bottom, paint)
            CursorShape.BEAM -> canvas.drawRect(x, y, x + paint.strokeWidth * 2, bottom, paint)
            CursorShape.HOLLOW_BLOCK -> {
                paint.style = Paint.Style.STROKE
                canvas.drawRect(x, y, right, bottom, paint)
                paint.style = Paint.Style.FILL
            }
            CursorShape.HIDDEN -> Unit
        }
        if (preedit.isEmpty()) return
        paint.textScaleX = 1f
        paint.textSkewX = 0f
        paint.isFakeBoldText = false
        paint.isStrikeThruText = false
        val width = paint.measureText(preedit)
        val origin = x.coerceAtMost(canvas.width - width)
        paint.color = background
        canvas.drawRect(origin, y, origin + width, bottom, paint)
        paint.color = frame.foreground.toInt()
        paint.isUnderlineText = true
        canvas.drawText(preedit, origin, y + baseline, paint)
        paint.isUnderlineText = false
    }

    private fun drawRun(canvas: Canvas, run: TextRun, y: Float, color: Int) {
        if (run.text.isEmpty()) return
        paint.color = color
        paint.isFakeBoldText = run.bold
        paint.textSkewX = if (run.italic) -0.25f else 0f
        paint.isStrikeThruText = run.strikeout
        paint.textScaleX = 1f
        val measured = paint.measureText(run.text)
        if (measured > 0) paint.textScaleX = cellWidth * run.columns.toFloat() / measured
        canvas.drawText(run.text, run.column.toFloat() * cellWidth, y + baseline, paint)
    }
}
