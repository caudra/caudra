package ai.caudra.android

import ai.caudra.android.chat.ChatState
import ai.caudra.android.chat.Conversation
import ai.caudra.android.chat.Message
import ai.caudra.android.chat.Phase
import ai.caudra.android.chat.Prefill
import ai.caudra.android.chat.Role
import ai.caudra.android.chat.monotonicMs
import ai.caudra.android.network.Session
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.test.assertHasClickAction
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.hasScrollAction
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performScrollToIndex
import androidx.compose.ui.test.performScrollToKey
import androidx.compose.ui.unit.height
import androidx.test.espresso.Espresso.pressBack
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test

class StepLineTest {
    @get:Rule val ui = createComposeRule()
    private val progress = requireNotNull(TodoProgress.fromSummary(JSONObject("""{
        "items":[{"text":"Run **tests**","status":"in_progress"},{"text":"Ship","status":"pending"}],
        "done":3,"first":3,"total":7,"cancelled":0,"focus":3}""")))
    private val row = Session("s", "self", "Release", "App", "Unrelated prompt", "waiting", 0,
        blocker = "permission", progress = progress)

    @Test fun formattingDoesNotStealTheCardTapOrChangeTheSource() {
        val finished = row.copy(status = "finished", blocker = null, progress = null, hasReply = true,
            unseen = true, preview = "**Passed**: [checks](https://example.org) on `main`")
        var opened: Session? = null
        ui.setContent { CaudraTheme { Home(listOf(finished), null, { opened = it }, {}) } }
        ui.onNodeWithText(finished.preview).assertDoesNotExist()
        ui.onNodeWithText("Passed: checks on main").assertIsDisplayed().performClick()
        ui.runOnIdle { assertEquals(finished, opened) }
    }

    @Test fun inspectingStepsDoesNotOpenTheSessionOrMarkItRead() {
        var opens = 0
        ui.setContent { CaudraTheme { Home(listOf(row), null, { opens++ }, {}) } }
        ui.onNodeWithText("Permission needed").assertIsDisplayed()
        ui.onNodeWithText(row.preview).assertDoesNotExist()
        ui.onNodeWithText("See all").assertDoesNotExist()
        ui.onNodeWithContentDescription("3 of 7 done. Run tests").assertHasClickAction().performClick()
        ui.onNodeWithText("Steps 4–5 · 3 earlier, 2 later not shown").assertIsDisplayed()
        ui.onNodeWithText("Step 4 of 7 · In progress").assertIsDisplayed()
        pressBack()
        ui.runOnIdle { assertEquals(0, opens) }
        ui.onNodeWithText("Review").performScrollTo().performClick()
        ui.runOnIdle { assertEquals(1, opens) }
    }

    @Test fun aSecondDeviceReadMovesJustOneResultAndKeepsDecisionsFirst() {
        val approval = row.copy(progress = null, waitingSince = 1)
        val question = approval.copy(id = "q", title = "Region", blocker = "question", waitingSince = 2)
        val failed = Session("f", "self", "Failed build", "", "", "failed", 100)
        val working = failed.copy(id = "w", title = "Checks", updated = 200, status = "working", progress = progress)
        val first = failed.copy(id = "a", title = "Build", status = "finished", preview = "Build passed", hasReply = true, unseen = true)
        val other = first.copy(id = "b", title = "Deploy", preview = "Deployment complete")
        val rows = mutableStateOf(listOf(working, first, failed, other, question, approval))
        var opened: Session? = null
        ui.setContent { CaudraTheme { Home(rows.value, working.key, { opened = it }, {}) } }
        ui.onNodeWithText("Permission needed").performScrollTo().performClick()
        ui.runOnIdle { assertEquals(approval, opened) }
        val list = ui.onNode(hasScrollAction())
        list.performScrollToKey(working.key)
        ui.onNodeWithContentDescription("3 of 7 done. Run tests").assertIsDisplayed()
        list.performScrollToKey(first.key)
        ui.onNodeWithText(first.preview).assertIsDisplayed()
        ui.runOnIdle { rows.value = rows.value.map { if (it == first) it.copy(unseen = false) else it } }
        list.performScrollToKey(other.key)
        ui.onNodeWithText(first.preview).assertDoesNotExist()
        ui.onNodeWithText(other.preview).performClick()
        ui.runOnIdle { assertEquals(other, opened) }
    }

    @Test fun failureIsNotACompletionAndStaleStepsDoNotShow() {
        ui.setContent { CaudraTheme { Home(listOf(row.copy(status = "failed")), null, {}, {}) } }
        ui.onNodeWithText("Turn failed").assertIsDisplayed()
        ui.onNodeWithContentDescription("3 of 7 done. Run tests").assertDoesNotExist()
    }

    @Test fun progressUpdatesKeepTheChatReadingPosition() {
        val entries = List(60) { Message("$it", Role.Agent, "Reply $it") }
        val state = mutableStateOf(ChatState(Phase.Ready, entries = entries, running = true, progress = progress))
        ui.setContent { CaudraTheme { Conversation(state.value, rememberLazyListState(), false, {}, {}, {}) { emptyList() } } }
        ui.onNodeWithContentDescription("3 of 7 done. Run tests").assertIsDisplayed()
        ui.onNodeWithText("Working…").assertDoesNotExist()
        val height = ui.onNodeWithContentDescription("3 of 7 done. Run tests").getUnclippedBoundsInRoot().height
        ui.runOnIdle { state.value = state.value.copy(prefill = Prefill(620, 1_000, 0, monotonicMs() - 2_000)) }
        val reading = ui.onNodeWithContentDescription("Reading prompt, 50%. 3 of 7 done. Run tests").assertIsDisplayed()
        assertEquals(height, reading.getUnclippedBoundsInRoot().height)
        ui.onNode(hasScrollAction()).performScrollToIndex(30)
        ui.onNodeWithText("Reply 30").assertIsDisplayed()
        ui.runOnIdle { state.value = state.value.copy(progress = null, prefill = null) }
        ui.onNodeWithText("Reply 30").assertIsDisplayed()
        ui.onNodeWithContentDescription("Jump to latest").performClick()
        ui.onNodeWithText("Working…").assertIsDisplayed()
    }
}
