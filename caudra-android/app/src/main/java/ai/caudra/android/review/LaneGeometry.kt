package ai.caudra.android.review

internal const val LANE_WIDTH = 14f
internal const val ROW_HEIGHT = 60f
internal const val MAX_SHOWN_LANES = 8
internal const val MIDDLE = ROW_HEIGHT / 2
private const val CURVE = 6f
private const val CIRCLE = 5f
private const val RING = 2f

internal sealed interface Step {
    data class Move(val x: Float, val y: Float) : Step
    data class Line(val x: Float, val y: Float) : Step
    data class Curve(val controlX: Float, val controlY: Float, val x: Float, val y: Float) : Step
}

internal data class LanePath(val steps: List<Step>, val color: Paint, val dashed: Boolean = false)

internal data class Dot(
    val radius: Float, val fill: Paint, val stroke: Paint? = null, val strokeWidth: Float = 0f, val dashed: Boolean = false,
)

internal data class RowGraph(val center: Float, val paths: List<LanePath>, val dots: List<Dot>)

private fun x(lane: Int) = LANE_WIDTH * (lane + 1)

private fun vertical(lane: Int, from: Float, to: Float) = listOf(Step.Move(x(lane), from), Step.Line(x(lane), to))

internal fun lanesWidth(lanes: Int) = LANE_WIDTH * (lanes.coerceIn(1, MAX_SHOWN_LANES) + 1)

internal fun rowGraph(item: GraphItem): RowGraph {
    val row = item.row
    val commit = item.commit
    val parents = if (commit?.boundary == true) 0 else commit?.parents?.size ?: 0
    val id = row.id
    val column = row.column
    val paths = mutableListOf<LanePath>()
    fun draw(steps: List<Step>, lane: Lane) = paths.add(LanePath(steps, lane.color, lane.remoteOnly))
    var next = 0
    row.input.forEachIndexed { index, lane ->
        if (id != null && lane.id == id) {
            if (index == column) {
                if (parents > 0) next++
            } else {
                draw(listOf(
                    Step.Move(x(index), 0f), Step.Curve(x(index), MIDDLE, x(index - 1), MIDDLE), Step.Line(x(column), MIDDLE),
                ), lane)
            }
            return@forEachIndexed
        }
        if (next == index) {
            draw(vertical(index, 0f, ROW_HEIGHT), lane)
        } else {
            draw(listOf(
                Step.Move(x(index), 0f), Step.Line(x(index), MIDDLE - CURVE),
                Step.Curve(x(index), MIDDLE, x(index) - CURVE, MIDDLE), Step.Line(x(next) + CURVE, MIDDLE),
                Step.Curve(x(next), MIDDLE, x(next), MIDDLE + CURVE), Step.Line(x(next), ROW_HEIGHT),
            ), lane)
        }
        next++
    }
    val extra = if (id == null) 0 else maxOf(0, parents - 1)
    for (lane in row.output.size - extra until row.output.size) {
        draw(listOf(
            Step.Move(x(column), MIDDLE), Step.Line(x(lane - 1), MIDDLE),
            Step.Curve(x(lane), MIDDLE, x(lane), ROW_HEIGHT),
        ), row.output[lane])
    }
    row.input.getOrNull(column)?.takeIf { id != null && it.id == id }?.let { draw(vertical(column, 0f, MIDDLE), it) }
    val continues = if (id == null) column >= row.input.size else parents > 0
    if (continues) {
        paths.add(LanePath(vertical(column, MIDDLE, ROW_HEIGHT), row.color, row.output.getOrNull(column)?.remoteOnly == true))
    }
    if (commit?.boundary == true) paths.add(LanePath(vertical(column, MIDDLE, ROW_HEIGHT), row.color, dashed = true))
    return RowGraph(x(column), paths, dots(row.kind, row.color, commit?.remoteOnly == true))
}

private fun dots(kind: RowKind, color: Paint, remoteOnly: Boolean): List<Dot> {
    val hollow = Dot(CIRCLE, Paint.Background, color, RING)
    if (remoteOnly && (kind == RowKind.Node || kind == RowKind.Merge)) return listOf(hollow)
    return when (kind) {
        RowKind.Head -> listOf(Dot(CIRCLE + 2, color, Paint.Background, RING), Dot(RING, Paint.Background))
        RowKind.Merge -> listOf(Dot(CIRCLE + 1, Paint.Background, color, RING), Dot(RING, color))
        RowKind.Incoming, RowKind.Outgoing -> listOf(Dot(CIRCLE + 1, Paint.Background, color, RING, dashed = true))
        RowKind.Node -> listOf(Dot(CIRCLE, color, Paint.Background, RING))
    }
}
