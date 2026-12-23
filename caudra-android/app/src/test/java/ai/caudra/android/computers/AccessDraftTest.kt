package ai.caudra.android.computers

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class AccessDraftTest {
    private val small = ModelChoice(ModelKey("small", "work"), 100, Amounts(10, 20))
    private val large = ModelChoice(ModelKey("large", "work"), 200, Amounts(3_000_000, 4_000_000))
    private val choices = listOf(small, large)
    private fun funding(access: ModelAccess? = null) = Funding(JSONObject(), access, Initiation.Hub, Retention.Hub)

    @Test fun suggestedLimitsLeaveRoomForTheLargestRequest() {
        assertEquals(
            Quota(Amounts(2_000_000, 2_000_000), 64, 1) to Quota(Amounts(10_000_000, 10_000_000), 500, 4), suggestedLimits(listOf(small)),
        )
        assertEquals(
            Quota(Amounts(6_000_000, 8_000_000), 64, 1) to Quota(Amounts(30_000_000, 40_000_000), 500, 4), suggestedLimits(choices),
        )
    }

    @Test fun nothingIsChosenUntilThePersonChooses() {
        val draft = accessDraft(funding(), choices)
        assertTrue(draft.chosen.isEmpty())
        assertNull(accessOf(draft, choices, null))
        val access = accessOf(draft.copy(chosen = setOf(small.key)), choices, null)!!
        assertEquals(listOf(ModelSelection(small.key, 100)), access.models)
        assertEquals(suggestedLimits(choices), access.parent to access.daily)
    }

    @Test fun modelsAllowedBeforeKeepTheirCapAndGoneOnesDrop() {
        val (parent, daily) = suggestedLimits(choices)
        val gone = ModelSelection(ModelKey("gone", "work"), 5)
        val before = ModelAccess(Initiation.Guest, Retention.GuestOnly, listOf(ModelSelection(small.key, 7), gone), daily, parent)
        val draft = accessDraft(funding(before), choices)
        assertEquals("8", draft.parent.cost)
        assertEquals(Initiation.Guest to Retention.GuestOnly, draft.initiation to draft.retention)
        assertEquals(listOf(ModelSelection(small.key, 7)), accessOf(draft, choices, before)?.models)
        assertNull(accessOf(draft.copy(chosen = setOf(gone.key)), choices, before))
    }

    @Test fun moreModelsThanTheHubTakesAreRefused() {
        val many = List(MAX_MODELS + 1) { small.copy(key = ModelKey("m$it", "work")) }
        val draft = accessDraft(funding(), many)
        assertEquals(MAX_MODELS, accessOf(draft.copy(chosen = many.take(MAX_MODELS).map { it.key }.toSet()), many, null)?.models?.size)
        assertNull(accessOf(draft.copy(chosen = many.map { it.key }.toSet()), many, null))
    }

    @Test fun eachLimitTellsWhatIsWrongWithIt() {
        val draft = accessDraft(funding(), choices).copy(chosen = setOf(small.key))
        fun turn(field: LimitField, value: String) = limitProblems(draft.copy(parent = draft.parent.with(field, value))).first[field]
        for (value in listOf("", "0", "-1", "abc", "1e999999999", "1e-999999999", "1,5")) assertEquals(value, COST_INVALID, turn(LimitField.Cost, value))
        for (value in listOf("", "0", "1.5", "99999999999999999999")) assertEquals(value, LIMIT_INVALID, turn(LimitField.Tokens, value))
        assertEquals(LIMIT_OVER_DAY, turn(LimitField.Cost, "40.01"))
        assertNull(turn(LimitField.Cost, " 0.000001 "))
        val bad = draft.copy(daily = draft.daily.with(LimitField.Attempts, "x"))
        assertEquals(mapOf(LimitField.Attempts to LIMIT_INVALID), limitProblems(bad).second)
        assertNull(accessOf(bad, choices, null))
        assertNull(accessOf(draft.copy(parent = draft.parent.with(LimitField.Cost, "41")), choices, null))
    }

    @Test fun requestsAtOnceNeverPassTheRequests() {
        val quota = QuotaDraft("0.5", "9", "2", "8")
        assertEquals(Quota(Amounts(9, 500_000), 2, 2), quota.quota())
    }

    @Test fun foldersStayInsideTheWorkspace() {
        assertEquals(listOf(".", ".", ".", "shop", "shop/api"), listOf("", " . ", "./", "./shop/", "shop/api").map(::folderOf))
        for (outside in listOf("/etc", "..", "a/../b", "a//b", "a/./b", "a\\b", "a\nb", "~//")) assertNull(outside, folderOf(outside))
    }
}
