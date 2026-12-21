package ai.caudra.android.review

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

private const val MERGE = "m"
private const val LEFT = "l"
private const val RIGHT = "r"
private const val ROOT = "root"

private fun commit(id: String, parents: List<String>, boundary: Boolean = false) =
    Commit(id, id, null, "Ada", "ada@example.com", 0, parents, emptyList(), boundary, remoteOnly = false)

private fun lane(id: String, color: Paint = Paint.Current) = Lane(id, color, remoteOnly = false)

class LaneGeometryTest {
    @Test
    fun a_merge_continues_down_and_branches_out_to_its_second_parent() {
        val row = GraphRow(MERGE, RowKind.Merge, 0, Paint.Current, listOf(lane(MERGE)), listOf(lane(LEFT), lane(RIGHT, Paint.Palette(0))))
        val graph = rowGraph(GraphItem(row, commit(MERGE, listOf(LEFT, RIGHT))))

        val branch = graph.paths.single { it.color == Paint.Palette(0) }
        assertEquals(Step.Curve(LANE_WIDTH * 2, MIDDLE, LANE_WIDTH * 2, ROW_HEIGHT), branch.steps.last())
        assertTrue(graph.paths.any { it.steps == listOf(Step.Move(LANE_WIDTH, MIDDLE), Step.Line(LANE_WIDTH, ROW_HEIGHT)) })
        assertEquals(2, graph.dots.size)
    }

    @Test
    fun a_lane_beside_a_root_commit_shifts_into_the_freed_column() {
        val row = GraphRow(ROOT, RowKind.Node, 0, Paint.Current, listOf(lane(ROOT), lane(RIGHT)), listOf(lane(RIGHT)))
        val graph = rowGraph(GraphItem(row, commit(ROOT, emptyList())))

        val shifted = graph.paths.single { it.steps.first() == Step.Move(LANE_WIDTH * 2, 0f) }
        assertEquals(Step.Line(LANE_WIDTH, ROW_HEIGHT), shifted.steps.last())
        assertTrue(graph.paths.none { it.steps.last() == Step.Line(LANE_WIDTH, ROW_HEIGHT) && it !== shifted })
    }

    @Test
    fun a_shallow_boundary_draws_a_dashed_tail() {
        val row = GraphRow(ROOT, RowKind.Node, 0, Paint.Current, listOf(lane(ROOT)), emptyList())
        val graph = rowGraph(GraphItem(row, commit(ROOT, listOf("gone"), boundary = true)))

        assertTrue(graph.paths.single { it.dashed }.steps.last() == Step.Line(LANE_WIDTH, ROW_HEIGHT))
    }

    @Test
    fun lane_width_stays_within_the_shown_lanes() {
        assertEquals(LANE_WIDTH * 2, lanesWidth(0))
        assertEquals(LANE_WIDTH * (MAX_SHOWN_LANES + 1), lanesWidth(MAX_SHOWN_LANES * 2))
    }
}
