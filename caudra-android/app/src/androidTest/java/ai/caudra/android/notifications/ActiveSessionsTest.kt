package ai.caudra.android.notifications

import ai.caudra.android.CaudraTheme
import ai.caudra.push.LiveSnapshot
import ai.caudra.push.LiveState
import ai.caudra.push.LiveTodo
import ai.caudra.push.LiveTodos
import ai.caudra.push.TodoStatus
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.isHeading
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test

private const val DESK = "Desk"
private const val LAPTOP = "Laptop"
private const val APPROVAL = "Needs your approval"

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
