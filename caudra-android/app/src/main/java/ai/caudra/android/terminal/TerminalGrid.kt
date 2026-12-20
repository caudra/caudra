package ai.caudra.android.terminal

import ai.caudra.android.R
import ai.caudra.terminal.CursorShape
import ai.caudra.terminal.Frame
import ai.caudra.terminal.FrameLine
import ai.caudra.terminal.TextRun
import ai.caudra.terminal.Underline
import android.content.Context
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.text.TextRunShaper
import android.os.Build
import androidx.annotation.RequiresApi
import androidx.core.content.res.ResourcesCompat
import kotlin.math.hypot
import kotlin.math.roundToInt

private const val SELECTION = 0x668A80FF
private val printable = ('!'..'~').joinToString("")

@RequiresApi(31)
private class AsciiGlyphs(paint: Paint) {
    private val shaped = TextRunShaper.shapeTextRun(printable, 0, printable.length, 0, printable.length, 0f, 0f, false, paint)
    private val font = shaped.getFont(0)
    private val ids = IntArray(printable.length) { shaped.getGlyphId(it) }
    private var glyphs = IntArray(0)
    private var positions = FloatArray(0)

    fun reserve(count: Int) {
        if (count > glyphs.size) {
            glyphs = IntArray(count)
            positions = FloatArray(count * 2)
        }
    }

    fun put(index: Int, char: Char, x: Float, y: Float) {
        glyphs[index] = ids[char - '!']
        positions[index * 2] = x
        positions[index * 2 + 1] = y
    }

    fun draw(canvas: Canvas, count: Int, paint: Paint) {
        canvas.drawGlyphs(glyphs, 0, positions, 0, count, font, paint)
    }
}

internal data class Handle(val row: UShort, val column: UShort, val x: Float, val y: Float) {
    fun distance(px: Float, py: Float) = hypot(x - px, y - py)
}

internal class TerminalGrid(context: Context) {
    private val regular = requireNotNull(ResourcesCompat.getFont(context, R.font.jetbrains_mono_nl))
    private val bold = requireNotNull(ResourcesCompat.getFont(context, R.font.jetbrains_mono_nl_bold))
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        typeface = regular
        textSize = 100f
    }
    private val ascii = if (Build.VERSION.SDK_INT >= 31) AsciiGlyphs(paint) else null
    private val asciiBold = if (Build.VERSION.SDK_INT >= 31) AsciiGlyphs(Paint(paint).apply { typeface = bold }) else null
    private val advance = paint.measureText("M") / paint.textSize
    private lateinit var glyphs: TerminalGlyphs
    private var lines = emptyArray<FrameLine?>()
    var cellWidth = 1
        private set
    val cellHeight get() = cellWidth * 2
    private var baseline = 0f
    var start: Handle? = null
        private set
    var end: Handle? = null
        private set

    fun measure(size: Float) {
        val width = (size * advance).roundToInt().coerceAtLeast(4)
        if (width == cellWidth) return
        cellWidth = width
        glyphs = TerminalGlyphs(width)
        paint.typeface = regular
        paint.textSize = width / advance
        paint.textSkewX = 0f
        baseline = ((cellHeight - paint.ascent() - paint.descent()) / 2).roundToInt().toFloat()
        paint.strokeWidth = (paint.textSize / 16).coerceAtLeast(1f)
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
        paint.typeface = regular
        paint.textSkewX = 0f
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
        val text = run.text
        if (text.isEmpty()) return
        paint.color = color
        paint.typeface = if (run.bold) bold else regular
        paint.textSkewX = if (run.italic) -0.25f else 0f
        val left = run.column.toFloat() * cellWidth
        val width = run.columns.toInt() * cellWidth
        if (run.strikeout) canvas.drawLine(left, y + cellWidth, left + width, y + cellWidth, paint)
        if (run.singleCell && (text.length > 1 || run.columns.toInt() > 1)) {
            drawCell(canvas, text, 0, text.length, left, y, width)
            return
        }
        val batch = if (run.bold) asciiBold else ascii
        if (Build.VERSION.SDK_INT >= 31) batch?.reserve(text.length)
        var count = 0
        var x = left
        var index = 0
        while (index < text.length) {
            val start = index
            when (val char = text[index++]) {
                ' ' -> Unit
                in '!'..'~' -> if (Build.VERSION.SDK_INT >= 31 && batch != null) {
                    batch.put(count++, char, x, y + baseline)
                } else {
                    canvas.drawText(text, start, index, x, y + baseline, paint)
                }
                in '─'..'▟', in '\u2800'..'\u28ff' -> glyphs.draw(canvas, char, x, y, paint)
                else -> {
                    if (char.isHighSurrogate()) index++
                    drawCell(canvas, text, start, index, x, y, cellWidth)
                }
            }
            x += cellWidth
        }
        if (Build.VERSION.SDK_INT >= 31 && count > 0) batch?.draw(canvas, count, paint)
    }

    private fun drawCell(canvas: Canvas, text: String, start: Int, end: Int, x: Float, y: Float, width: Int) {
        val measured = paint.measureText(text, start, end)
        val size = paint.textSize
        val scale = if (measured > width) width / measured else 1f
        if (scale < 1f) paint.textSize = size * scale
        val origin = x + (width - measured * scale) / 2
        val base = y + cellWidth + (baseline - cellWidth) * scale
        canvas.drawText(text, start, end, origin, base, paint)
        if (scale < 1f) paint.textSize = size
    }
}
