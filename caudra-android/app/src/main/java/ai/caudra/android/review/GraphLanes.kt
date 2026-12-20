package ai.caudra.android.review

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.width
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.PathEffect
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.drawscope.clipRect
import androidx.compose.ui.unit.dp

private const val LINE = 2f
private const val DASH = 3f
private const val PALETTE_SIZE = 10

private val lightPalette = listOf(
    0xFF006EDC, 0xFF8E47CD, 0xFFE55B00, 0xFFE49900, 0xFFD71F75, 0xFF8C541F, 0xFF12A195,
    0xFFA167F1, 0xFF31983D, 0xFF0090B1, 0xFF848F1E, 0xFFCB3CA7, 0xFFE47C75,
).map(::Color)
private val darkPalette = listOf(
    0xFF4C99F8, 0xFFB179EB, 0xFFF97C3D, 0xFFFAB72A, 0xFFED4F8D, 0xFFB27744, 0xFF45C1B4,
    0xFFB688FE, 0xFF61BD67, 0xFF43B4D4, 0xFFAFBB52, 0xFFE867C3, 0xFFFDA19A,
).map(::Color)

internal class LaneColors(private val dark: Boolean, private val background: Color) {
    fun of(paint: Paint): Color {
        val palette = if (dark) darkPalette else lightPalette
        return when (paint) {
            Paint.Background -> background
            Paint.Current -> palette[0]
            Paint.Remote -> palette[1]
            Paint.Base -> palette[2]
            is Paint.Palette -> palette[3 + paint.index % PALETTE_SIZE]
        }
    }
}

private fun DrawScope.scaled(steps: List<Step>): Path {
    val unit = density
    return Path().apply {
        steps.forEach {
            when (it) {
                is Step.Move -> moveTo(it.x * unit, it.y * unit)
                is Step.Line -> lineTo(it.x * unit, it.y * unit)
                is Step.Curve -> quadraticTo(it.controlX * unit, it.controlY * unit, it.x * unit, it.y * unit)
            }
        }
    }
}

@Composable
internal fun Lanes(graph: RowGraph, width: Float, colors: LaneColors) {
    Canvas(Modifier.width(width.dp).height(ROW_HEIGHT.dp)) {
        val dash = PathEffect.dashPathEffect(floatArrayOf(DASH.dp.toPx(), DASH.dp.toPx()))
        clipRect {
            graph.paths.forEach { path ->
                drawPath(scaled(path.steps), colors.of(path.color), style = Stroke(LINE.dp.toPx(), pathEffect = dash.takeIf { path.dashed }))
            }
            val center = Offset(graph.center.dp.toPx(), MIDDLE.dp.toPx())
            graph.dots.forEach { dot ->
                drawCircle(colors.of(dot.fill), dot.radius.dp.toPx(), center)
                dot.stroke?.let {
                    drawCircle(
                        colors.of(it), dot.radius.dp.toPx(), center,
                        style = Stroke(dot.strokeWidth.dp.toPx(), pathEffect = dash.takeIf { dot.dashed }),
                    )
                }
            }
        }
    }
}
