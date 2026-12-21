package ai.caudra.android.notifications

import ai.caudra.android.CaudraTheme
import ai.caudra.android.TodoProgress
import ai.caudra.push.LiveSnapshot
import ai.caudra.push.LiveState
import ai.caudra.push.LiveTodo
import ai.caudra.push.LiveTodos
import ai.caudra.push.TodoStatus
import android.view.WindowManager.LayoutParams.FLAG_SECURE
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.test.assertHasNoClickAction
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.isHeading
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.test.espresso.Espresso.pressBack
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test

private const val DESK = "Desk"
private const val LAPTOP = "Laptop"
private const val APPROVAL = "Needs your approval"

class ScreenSecurityTest {
    @get:Rule val ui = createAndroidComposeRule<ActiveSessionsActivity>()

    @Test fun changingPhonePrivacyProtectsTheOpenActivityAndItsReplacement() {
        val phone = (ui.activity.application as TrackerApplication).phone
        val initial = phone.value
        fun secured() = ui.runOnIdle { ui.activity.window.attributes.flags and FLAG_SECURE != 0 }
        try {
            ui.runOnIdle { phone.update(initial.copy(screenSecurity = true)) }
            assertEquals(true, secured())
            ui.activityRule.scenario.recreate()
            assertEquals(true, secured())
            ui.runOnIdle { phone.update(initial.copy(screenSecurity = false)) }
            assertEquals(false, secured())
        } finally {
            ui.runOnIdle { phone.update(initial) }
        }
    }
}

class ActiveSessionsTest {
    @get:Rule val ui = createComposeRule()
    private val reviewed = mutableListOf<TrackedSession>()
    private val unpinned = mutableListOf<TrackedSession>()
    private val expires = System.currentTimeMillis() / 1000 + 300
    private val blocked = TrackedSession("desk-instance", snapshot("blocked-session", "Ship release", LiveState.BLOCKED), DESK)
    private val working = TrackedSession(
        "laptop-instance",
        snapshot("working-session", "Fix flaky test", LiveState.WORKING).copy(
            todos = LiveTodos(listOf(LiveTodo("Run suite", TodoStatus.COMPLETED), LiveTodo("Bisect", TodoStatus.IN_PROGRESS)), 0, 1, 2, 0, 1),
        ),
        LAPTOP,
    )

    private fun snapshot(session: String, title: String, state: LiveState) = LiveSnapshot(
        node = "self", session = session, generation = 3, rev = 1, state = state,
        reason = if (state == LiveState.BLOCKED) "permission" else null, title = title,
        subagents = 0, shells = 0, todos = null, url = "/sessions/$session", expires = expires,
    )

    private fun show(sessions: List<TrackedSession>?, opens: Boolean = true) {
        ui.setContent {
            CaudraTheme {
                ActiveSessions(sessions, { reviewed += it; opens }, { unpinned += it }) {}
            }
        }
    }

    @Test fun eachSessionKeepsItsOwnActionsAndNamesItsComputer() {
        show(listOf(blocked, working))
        ui.onNode(isHeading() and hasText(ACTIVE_SESSIONS)).assertIsDisplayed()
        ui.onNodeWithText(APPROVAL).assertIsDisplayed()
        ui.onNodeWithText(DESK).assertIsDisplayed()
        ui.onNodeWithText(LAPTOP).assertIsDisplayed()
        ui.onNodeWithText(blocked.snapshot.session, substring = true).assertDoesNotExist()
        ui.onNodeWithText(blocked.instance, substring = true).assertDoesNotExist()
        ui.onNodeWithContentDescription("Unpin ${working.snapshot.title}").performClick()
        ui.onNodeWithContentDescription("Review ${blocked.snapshot.title}").performClick()
        ui.runOnIdle {
            assertEquals(listOf(working), unpinned)
            assertEquals(listOf(blocked), reviewed)
        }
        ui.onNodeWithText(SESSION_GONE).assertDoesNotExist()
    }

    @Test fun oneComputerNeedsNoLabel() {
        show(listOf(blocked, working.copy(instance = blocked.instance)))
        ui.onNodeWithText(DESK).assertDoesNotExist()
        ui.onNodeWithText(LAPTOP).assertDoesNotExist()
    }

    @Test fun stepSheetFollowsTheSameSessionAcrossUpdatesAndClosesOnRefollow() {
        val progress = requireNotNull(TodoProgress.fromSummary(JSONObject("""{
            "items":[{"text":"Run suite","status":"cancelled"},{"text":"Bisect","status":"in_progress"},
                {"text":"Verify","status":"pending"}],"done":3,"first":3,"total":7,"cancelled":1,"focus":4}""")))
        val row = blocked.copy(snapshot = blocked.snapshot.copy(todos = working.snapshot.todos, shells = 1), progress = progress)
        val sessions = mutableStateOf(listOf(row, working))
        ui.setContent { CaudraTheme {
            ActiveSessions(sessions.value, { error("Unexpected review") }, { error("Unexpected unpin") }, {})
        } }
        ui.onNodeWithText("$APPROVAL · 1 shell").assertIsDisplayed()
        ui.onNodeWithContentDescription("3 of 7 done. Bisect").performClick()
        ui.onNodeWithText("Steps 4–6 · 3 earlier, 1 later not shown").assertIsDisplayed()
        ui.onNodeWithText("Step 4 of 7 · Cancelled").assertIsDisplayed()
        ui.onNodeWithText("Step 5 of 7 · In progress").assertIsDisplayed()
        val next = requireNotNull(TodoProgress.fromSummary(JSONObject("""{
            "items":[{"text":"Verify","status":"pending"}],"done":4,"first":5,"total":7,"cancelled":1,"focus":5}""")))
        val updated = row.copy(snapshot = row.snapshot.copy(rev = 2, state = LiveState.WORKING), progress = next)
        ui.runOnIdle { sessions.value = listOf(working, updated) }
        ui.onNodeWithText("Step 6 of 7 · Next").assertIsDisplayed()
        pressBack()
        ui.onNodeWithContentDescription("4 of 7 done. Next: Verify").performClick()
        ui.onNodeWithText("Step 6 of 7 · Next").assertIsDisplayed()
        ui.runOnIdle { sessions.value = listOf(working, updated.copy(snapshot = updated.snapshot.copy(generation = 4))) }
        ui.onNodeWithText("Step 6 of 7 · Next").assertDoesNotExist()
    }

    @Test fun countsWithoutVisibleStepsNeverExposeTaskTextOrOpenASheet() {
        show(listOf(working))
        ui.onNodeWithText("Step 2 of 2").assertIsDisplayed().assertHasNoClickAction()
        ui.onNodeWithText("Bisect", substring = true, useUnmergedTree = true).assertDoesNotExist()
        ui.onNodeWithContentDescription("Bisect", substring = true).assertDoesNotExist()
    }

    @Test fun refusedReviewExplainsWithoutLeaving() {
        show(listOf(blocked), opens = false)
        ui.onNodeWithContentDescription("Review ${blocked.snapshot.title}").performClick()
        ui.onNodeWithText(SESSION_GONE).assertIsDisplayed()
        ui.onNodeWithText(blocked.snapshot.title).assertIsDisplayed()
    }

    @Test fun emptyListSaysNothingIsTracked() {
        show(emptyList())
        ui.onNodeWithText(NO_ACTIVE_SESSIONS).assertIsDisplayed()
    }
}
