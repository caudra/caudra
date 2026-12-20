package ai.caudra.android.notifications

import ai.caudra.push.Admission
import ai.caudra.push.FollowRecord
import ai.caudra.push.Refusal
import ai.caudra.push.admit
import ai.caudra.push.armed
import ai.caudra.push.dismissalApplies
import ai.caudra.push.dismissed
import ai.caudra.push.parseLive
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class TrackerGenerationTest {
    private val current = FollowRecord(generation = 15, rev = 30)

    @Test fun onlyTheCurrentUndismissedGenerationCanQueueAnUnfollow() {
        assertTrue(dismissalApplies(current, current.generation))
        assertFalse(dismissalApplies(dismissed(current, current.generation), current.generation))
        assertFalse(dismissalApplies(armed(current, current.generation + 1), current.generation))
        assertFalse(dismissalApplies(current, current.generation + 1))
    }

    @Test fun aNewGenerationStartsItsOwnRevisionsButRearmingTheSameGenerationKeepsTheReplayFloor() {
        val next = requireNotNull(parseLive(JSONObject(
            """{"v":1,"kind":"live","node":"self","session":"s","gen":16,"rev":1,"state":"working","url":"/","expires":100}""",
        )))
        val record = armed(dismissed(current, current.generation), next.generation)
        val shown = admit(record, next, 50) as Admission.Show
        assertEquals(current.generation, shown.record.dismissed)
        assertEquals(Admission.Refuse(Refusal.STALE), admit(armed(shown.record, next.generation), next, 50))
        assertEquals(Admission.Refuse(Refusal.STALE), admit(shown.record, next.copy(generation = current.generation, rev = current.rev + 1), 50))
    }
}
