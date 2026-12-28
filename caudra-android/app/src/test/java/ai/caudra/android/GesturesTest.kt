package ai.caudra.android

import ai.caudra.android.network.Session
import androidx.compose.ui.geometry.Offset
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

private const val WIDTH = 400f
private const val STEP = 16L
private const val HOLD = 400L

class GesturesTest {
    private val rules = EdgeRules(left = 20f, right = 20f, vertical = 28f, drift = 16f, pull = 48f, slop = 8f, hold = HOLD)

    private fun release(start: Offset, first: Offset, second: Offset? = null, third: Offset? = null, step: Long = STEP): EdgeTarget? {
        val path = listOfNotNull(first, second, third)
        var stroke = rules.begin(start, WIDTH, 0L) ?: return null
        path.forEachIndexed { index, point -> stroke = rules.follow(stroke, point, (index + 1) * step) ?: return null }
        return rules.ready(stroke, path.last())
    }

    @Test fun eachEdgeStrokeOpensItsDestination() {
        assertEquals(EdgeTarget.Sessions, release(Offset(5f, 300f), Offset(5f, 260f), Offset(60f, 255f)))
        assertEquals(EdgeTarget.Projects, release(Offset(5f, 300f), Offset(5f, 340f), Offset(60f, 345f)))
        assertEquals(EdgeTarget.Terminals, release(Offset(395f, 300f), Offset(395f, 260f), Offset(340f, 258f)))
    }

    @Test fun strokesThatAreNotAnLLeaveTheTouchAlone() {
        assertNull(rules.begin(Offset(100f, 300f), WIDTH, 0L))
        assertNull("A sideways swipe from the edge stays Android's back gesture", release(Offset(5f, 300f), Offset(40f, 300f)))
        assertNull("The right edge only opens Terminals upwards", release(Offset(395f, 300f), Offset(395f, 340f), Offset(340f, 340f)))
        assertNull("Scrolling along the edge alone never navigates", release(Offset(5f, 300f), Offset(5f, 200f)))
    }

    @Test fun holdingBeforeMovingIsALongPressNotNavigation() {
        assertNull(release(Offset(5f, 300f), Offset(5f, 260f), Offset(60f, 255f), step = HOLD))
        assertEquals(EdgeTarget.Sessions, release(Offset(5f, 300f), Offset(5f, 298f), Offset(5f, 260f), Offset(60f, 255f), step = HOLD / 4))
    }

    @Test fun backingOutBeforeLettingGoCancels() {
        assertNull("Back toward the edge", release(Offset(5f, 300f), Offset(5f, 260f), Offset(60f, 255f), Offset(20f, 255f)))
        assertNull("Back along the edge", release(Offset(5f, 300f), Offset(5f, 260f), Offset(60f, 295f)))
    }

    @Test fun theInwardPullCountsFromWhereTheStrokeTurned() {
        assertNull(release(Offset(5f, 300f), Offset(15f, 268f), Offset(60f, 265f)))
        assertEquals(EdgeTarget.Sessions, release(Offset(5f, 300f), Offset(15f, 268f), Offset(63f, 265f)))
    }

    @Test fun hintStaysOnScreenBesideTheFinger() {
        assertEquals(182f, hintTop(200f, 500f, 36f))
        assertEquals(0f, hintTop(10f, 500f, 36f))
        assertEquals(464f, hintTop(490f, 500f, 36f))
        assertEquals(0f, hintTop(10f, 20f, 36f))
    }

    @Test fun rowsTakeOnlyMostlySidewaysTouches() {
        assertEquals(SideClaim.Claim, sideClaim(Offset(13f, 6f), 8f))
        assertEquals(SideClaim.Wait, sideClaim(Offset(9f, 5f), 8f))
        assertEquals(SideClaim.Wait, sideClaim(Offset(4f, 4f), 8f))
        assertEquals(SideClaim.Yield, sideClaim(Offset(2f, 9f), 8f))
    }

    private fun side(travel: Float, velocity: Float = 0f, left: Boolean = true) = swipeSide(travel, velocity, 100f, 500f, left, right = true)

    @Test fun aSwipeActsOnlyPastItsDistanceAndWhereAllowed() {
        assertEquals(SwipeSide.Left, side(-100f))
        assertEquals(SwipeSide.Right, side(120f))
        assertNull(side(-99f))
        assertNull("A session that can't be archived", side(-200f, left = false))
        assertEquals(-20f, swipeShown(-100f, left = false, right = true))
        assertEquals(-100f, swipeShown(-100f, left = true, right = false))
    }

    @Test fun aFlickActsEarlyAndAFingerMovingBackTakesTheSwipeBack() {
        assertEquals(SwipeSide.Left, side(-40f, velocity = -500f))
        assertEquals(SwipeSide.Right, side(40f, velocity = 500f))
        assertNull("Too short", side(-39f, velocity = -5_000f))
        assertNull("Too slow", side(-40f, velocity = -499f))
        assertNull("The other way", side(-40f, velocity = 5_000f))
        assertNull(side(-200f, velocity = 500f))
        assertEquals(SwipeSide.Left, side(-200f, velocity = 499f))
    }

    @Test fun sessionsOpenOnWaitingOnlyWhileSomethingWaits() {
        val idle = Session("1", "self", "A", "", "", "idle", 0L)
        assertEquals(Filter.All, openingFilter(listOf(idle)))
        assertEquals(Filter.Waiting, openingFilter(listOf(idle, idle.copy(id = "2", status = "waiting"))))
    }
}
