package ai.caudra.android.terminal

import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Path
import kotlin.math.roundToInt

private const val DOUBLE = 3
private const val BOX_AND_BLOCK_COUNT = 0x25a0 - 0x2500
private val leftRightUpDown = intArrayOf(
    0x1100, 0x2200, 0x0011, 0x0022, 0, 0, 0, 0, 0, 0, 0, 0,
    0x0101, 0x0201, 0x0102, 0x0202, 0x1001, 0x2001, 0x1002, 0x2002,
    0x0110, 0x0210, 0x0120, 0x0220, 0x1010, 0x2010, 0x1020, 0x2020,
    0x0111, 0x0211, 0x0121, 0x0112, 0x0122, 0x0221, 0x0212, 0x0222,
    0x1011, 0x2011, 0x1021, 0x1012, 0x1022, 0x2021, 0x2012, 0x2022,
    0x1101, 0x2101, 0x1201, 0x2201, 0x1102, 0x2102, 0x1202, 0x2202,
    0x1110, 0x2110, 0x1210, 0x2210, 0x1120, 0x2120, 0x1220, 0x2220,
    0x1111, 0x2111, 0x1211, 0x2211, 0x1121, 0x1112, 0x1122, 0x2121,
    0x1221, 0x2112, 0x1212, 0x2221, 0x2212, 0x2122, 0x1222, 0x2222,
    0, 0, 0, 0, 0x3300, 0x0033, 0x0301, 0x0103, 0x0303, 0x3001, 0x1003, 0x3003,
    0x0310, 0x0130, 0x0330, 0x3010, 0x1030, 0x3030, 0x0311, 0x0133,
    0x0333, 0x3011, 0x1033, 0x3033, 0x3301, 0x1103, 0x3303, 0x3310,
    0x1130, 0x3330, 0x3311, 0x1133, 0x3333, 0, 0, 0, 0, 0, 0, 0,
    0x1000, 0x0010, 0x0100, 0x0001, 0x2000, 0x0020, 0x0200, 0x0002,
    0x1200, 0x0012, 0x2100, 0x0021,
)
private val quadrants = intArrayOf(4, 8, 1, 13, 9, 7, 11, 2, 6, 14)
private val brailleBits = intArrayOf(1, 8, 2, 16, 4, 32, 64, 128)

internal class TerminalGlyphs(private val width: Int) {
    private val height = width * 2
    private val light = (width / 9f).roundToInt().coerceAtLeast(1)
    private val heavy = light * 2
    private val masks = arrayOfNulls<Bitmap>(BOX_AND_BLOCK_COUNT + 256)
    private val ink = Paint()

    fun draw(canvas: Canvas, char: Char, x: Float, y: Float, paint: Paint) {
        when (char) {
            '█' -> canvas.drawRect(x, y, x + width, y + height, paint)
            '▀' -> canvas.drawRect(x, y, x + width, y + width, paint)
            '▄' -> canvas.drawRect(x, y + width, x + width, y + height, paint)
            '\u2800' -> Unit
            else -> {
                val index = if (char >= '\u2800') BOX_AND_BLOCK_COUNT + (char - '\u2800') else char - '─'
                val mask = masks[index] ?: rasterize(char).also { masks[index] = it }
                canvas.drawBitmap(mask, x, y, paint)
            }
        }
    }

    private fun rasterize(char: Char): Bitmap {
        val mask = Bitmap.createBitmap(width, height, Bitmap.Config.ALPHA_8)
        mask.density = Bitmap.DENSITY_NONE
        val canvas = Canvas(mask)
        ink.reset()
        when (char) {
            in '\u2800'..'\u28ff' -> braille(canvas, char - '\u2800')
            in '▀'..'▟' -> blocks(canvas, char)
            in '┄'..'┋', in '╌'..'╏' -> dashed(canvas, char)
            in '╭'..'╳' -> curvedOrDiagonal(canvas, char)
            else -> box(canvas, leftRightUpDown[char - '─'])
        }
        return mask
    }

    private fun braille(canvas: Canvas, dots: Int) {
        ink.isAntiAlias = true
        val radius = (width / 6f).coerceAtLeast(0.75f)
        for (i in brailleBits.indices) if (dots and brailleBits[i] != 0) {
            canvas.drawCircle((i % 2 + 0.5f) * width / 2, (i / 2 + 0.5f) * width / 2, radius, ink)
        }
    }

    private fun blocks(canvas: Canvas, char: Char) {
        fun rect(left: Int, top: Int, right: Int, bottom: Int) =
            canvas.drawRect(left.toFloat(), top.toFloat(), right.toFloat(), bottom.toFloat(), ink)
        val middle = (width + 1) / 2
        when (char) {
            in '▁'..'▇' -> rect(0, (('█' - char) * height + 4) / 8, width, height)
            in '▉'..'▏' -> rect(0, 0, ((('▐' - char) * width + 4) / 8).coerceAtLeast(1), height)
            '▐' -> rect(middle, 0, width, height)
            in '░'..'▓' -> {
                ink.alpha = 64 * (char - '▐')
                rect(0, 0, width, height)
            }
            '▔' -> rect(0, 0, width, (height + 4) / 8)
            '▕' -> rect(width - ((width + 4) / 8).coerceAtLeast(1), 0, width, height)
            else -> {
                val bits = quadrants[char - '▖']
                if (bits and 1 != 0) rect(0, 0, middle, width)
                if (bits and 2 != 0) rect(middle, 0, width, width)
                if (bits and 4 != 0) rect(0, width, middle, height)
                if (bits and 8 != 0) rect(middle, width, width, height)
            }
        }
    }

    private fun dashed(canvas: Canvas, char: Char) {
        val count = when { char >= '╌' -> 2; char >= '┈' -> 4; else -> 3 }
        val vertical = char.code and 2 != 0
        val thickness = if (char.code and 1 == 0) light else heavy
        val length = if (vertical) height else width
        val side = (((if (vertical) width else height) - thickness) / 2).toFloat()
        val gap = (length / (count * 3)).coerceAtLeast(1)
        for (i in 0 until count) {
            val start = (i * length / count).toFloat()
            val end = ((i + 1) * length / count - gap).toFloat().coerceAtLeast(start + 1)
            if (vertical) canvas.drawRect(side, start, side + thickness, end, ink)
            else canvas.drawRect(start, side, end, side + thickness, ink)
        }
    }

    private fun curvedOrDiagonal(canvas: Canvas, char: Char) {
        ink.isAntiAlias = true
        ink.strokeWidth = light.toFloat()
        ink.style = Paint.Style.STROKE
        val w = width.toFloat()
        val h = height.toFloat()
        if (char >= '╱') {
            if (char != '╲') canvas.drawLine(0f, h, w, 0f, ink)
            if (char != '╱') canvas.drawLine(0f, 0f, w, h, ink)
            return
        }
        val x = (width - light) / 2 + light / 2f
        val y = (height - light) / 2 + light / 2f
        val right = char == '╭' || char == '╰'
        val down = char == '╭' || char == '╮'
        val radius = w * 0.4f
        val path = Path()
        path.moveTo(if (right) w else 0f, y)
        path.lineTo(x + if (right) radius else -radius, y)
        path.quadTo(x, y, x, y + if (down) radius else -radius)
        path.lineTo(x, if (down) h else 0f)
        canvas.drawPath(path, ink)
    }

    private fun box(canvas: Canvas, edges: Int) {
        val left = edges shr 12
        val right = edges shr 8 and 15
        val up = edges shr 4 and 15
        val down = edges and 15
        fun arm(vertical: Boolean, positive: Boolean, weight: Int, opposite: Int, before: Int, after: Int) {
            if (weight == 0) return
            val length = if (vertical) height else width
            val breadth = if (vertical) width else height
            val thickness = if (weight == 2) heavy else light
            val join = maxOf(before, after)
            val span = if (join == 2) heavy else light
            val center = (length - span) / 2
            fun stripe(side: Int) {
                val cross = if (side < 0) before else after
                val offset = when {
                    join != DOUBLE -> 0
                    side != 0 && cross == DOUBLE -> light
                    opposite != 0 -> 0
                    side == 0 -> light
                    else -> -light
                } * if (positive) 1 else -1
                val start = if (positive) center + offset else 0
                val end = if (positive) length else center + span + offset
                val near = (breadth - thickness) / 2 + side * light
                val far = near + thickness
                if (vertical) canvas.drawRect(near.toFloat(), start.toFloat(), far.toFloat(), end.toFloat(), ink)
                else canvas.drawRect(start.toFloat(), near.toFloat(), end.toFloat(), far.toFloat(), ink)
            }
            if (weight == DOUBLE) {
                stripe(-1)
                stripe(1)
            } else stripe(0)
        }
        arm(false, false, left, right, up, down)
        arm(false, true, right, left, up, down)
        arm(true, false, up, down, left, right)
        arm(true, true, down, up, left, right)
    }
}
