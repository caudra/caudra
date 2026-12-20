package ai.caudra.android.notifications

import ai.caudra.android.CaudraTheme
import ai.caudra.android.Filter
import ai.caudra.android.Home
import ai.caudra.android.Workspace
import ai.caudra.android.network.Server
import ai.caudra.android.network.Session
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.longClick
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.test.performTouchInput
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test

class SessionFollowActionsTest {
    @get:Rule val ui = createComposeRule()
    private val computer = Server("work", "Desk")
    private val lead = Session("s", "self", "Review build", "", "", "waiting", 0, host = "terminal", blocker = "permission")
    private val linked = lead.copy(node = "linked", title = "Other build", host = null, status = "finished", unseen = true)
    private val status = mutableStateOf(PushStatus(serverId = computer.id, registered = true))
    private val changes = mutableListOf<Triple<String, String, Boolean>>()
    private var setups = 0

    private fun show(content: @Composable () -> Unit) {
        ui.setContent {
            val actions = SessionFollows(computer, status.value, { setups++ }) { node, id, follow ->
                changes += Triple(node, id, follow)
            }
            CaudraTheme { CompositionLocalProvider(LocalSessionFollows provides actions, content = content) }
        }
    }

    @Test fun leadAndUnseenRowCanBeFollowedWithoutOpeningEither() {
        show { Home(listOf(lead, linked), null, { error("Opened a session") }, {}) }
        ui.onNodeWithContentDescription("Actions for ${lead.title}").performClick()
        ui.onNodeWithText("Follow live progress").performClick()
        ui.onNodeWithContentDescription("Following live progress").assertDoesNotExist()
        ui.runOnIdle { status.value = status.value.copy(follows = setOf("terminal" to lead.id)) }
        ui.onNodeWithContentDescription("Following live progress").assertIsDisplayed()
        ui.onNodeWithText(lead.title).performSemanticsAction(SemanticsActions.OnLongClick)
        ui.onNodeWithText("Unfollow live progress").performClick()
        ui.onNodeWithText(linked.title).performScrollTo().performTouchInput { longClick() }
        ui.onNodeWithText("Follow live progress").performClick()
        ui.runOnIdle {
            assertEquals(listOf(Triple("terminal", lead.id, true), Triple("terminal", lead.id, false), Triple("linked", linked.id, true)), changes)
        }
    }

    @Test fun workspaceOffersSetupEvenWithoutArrangementAndKeepsPinSeparate() {
        val pinned = lead.copy(pinned = true, canArrange = true)
        status.value = PushStatus(serverId = computer.id)
        show { Workspace(listOf(pinned, linked), Filter.All, {}, { error("Opened a session") }, { _, _ -> error("Changed arrangement") }) }
        ui.onNodeWithContentDescription("Actions for ${linked.title}").performScrollTo().performClick()
        ui.onNodeWithText("Pin").assertDoesNotExist()
        ui.onNodeWithText("Set up notifications to follow").performClick()
        ui.runOnIdle {
            assertEquals(1, setups)
            assertEquals(0, changes.size)
            status.value = status.value.copy(registered = true, follows = setOf("terminal" to lead.id))
        }
        ui.onNodeWithContentDescription("Actions for ${pinned.title}").performScrollTo().performClick()
        ui.onNodeWithText("Unpin").assertIsDisplayed()
        ui.onNodeWithText("Unfollow live progress").performClick()
        ui.runOnIdle { assertEquals(listOf(Triple("terminal", lead.id, false)), changes) }
    }
}
