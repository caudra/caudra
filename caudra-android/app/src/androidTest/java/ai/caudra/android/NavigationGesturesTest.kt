package ai.caudra.android

import ai.caudra.android.chat.CITE
import ai.caudra.android.chat.EntryRow
import ai.caudra.android.chat.Message
import ai.caudra.android.chat.Role
import ai.caudra.android.chat.ToolCall
import ai.caudra.android.chat.ToolStatus
import ai.caudra.android.network.Session
import ai.caudra.android.workspace.Catalog
import ai.caudra.android.workspace.Place
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.material3.Text
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.test.TouchInjectionScope
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.assertCountEquals
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.hasSetTextAction
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performCustomAccessibilityActionWithLabel
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.swipe
import androidx.compose.ui.test.swipeUp
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.dp
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test

private const val CONTENT = "content"
private const val COPY = "Copy as Markdown"
private const val SWIPE_MILLIS = 300L

class NavigationGesturesTest {
    @get:Rule val ui = createComposeRule()
    private val opened = mutableListOf<EdgeTarget>()
    private val enabled = mutableStateOf(true)

    @Test fun firstRunExplainsHubSetupBeforeAskingForACode() {
        val links = mutableListOf<String>()
        ui.setContent { CaudraTheme { Pairing(false, null, null) { links.add(it) } } }
        ui.onNodeWithText("Connect to your hub").assertIsDisplayed()
        ui.onNodeWithText("caudra mobile setup").assertIsDisplayed()
        ui.onNodeWithText("How do I set up a hub?").performScrollTo().performClick()
        ui.onNodeWithText("Caudra Connect", substring = true).assertIsDisplayed()
        ui.onNodeWithText("Back to pairing").performScrollTo().performClick()
        ui.onNodeWithText("Scan QR code").performScrollTo().assertIsDisplayed()
        ui.onNodeWithText("Paste link").performScrollTo().performClick()
        ui.onNode(hasSetTextAction()).performTextInput("  test link  ")
        ui.runOnIdle { assertEquals(emptyList<String>(), links) }
        ui.onNodeWithText("Connect").performScrollTo().performClick()
        ui.runOnIdle { assertEquals(listOf("test link"), links) }
    }

    private fun showChat() = ui.setContent {
        CaudraTheme {
            NavigationGestures(enabled.value, { opened += EdgeTarget.Sessions }, { opened += EdgeTarget.Projects }, { opened += EdgeTarget.Terminals }) {
                LazyColumn(Modifier.fillMaxSize().testTag(CONTENT)) { items(100) { Text("Row $it") } }
            }
        }
    }

    private fun TouchInjectionScope.turn(start: Offset, along: Float, inward: Float) {
        down(start)
        moveBy(Offset(0f, along * 40.dp.toPx()))
        moveBy(Offset(inward * 60.dp.toPx(), 0f))
    }

    @Test fun lShapedStrokesPreviewThenOpenTheirDestination() {
        showChat()
        val content = ui.onNodeWithTag(CONTENT)
        content.performTouchInput { turn(Offset(1f, centerY), -1f, 1f) }
        ui.onNodeWithText(EdgeTarget.Sessions.label).assertIsDisplayed()
        ui.runOnIdle { assertEquals(emptyList<EdgeTarget>(), opened) }
        content.performTouchInput { up() }
        ui.onNodeWithText(EdgeTarget.Sessions.label).assertDoesNotExist()
        content.performTouchInput { turn(Offset(1f, centerY), 1f, 1f); up() }
        content.performTouchInput { turn(Offset(width - 1f, centerY), -1f, -1f); up() }
        ui.runOnIdle { assertEquals(listOf(EdgeTarget.Sessions, EdgeTarget.Projects, EdgeTarget.Terminals), opened) }
    }

    @Test fun backingOutCancelsAndOrdinaryTouchesNeverNavigate() {
        showChat()
        val content = ui.onNodeWithTag(CONTENT)
        content.performTouchInput { turn(Offset(1f, centerY), -1f, 1f); moveBy(Offset(-50.dp.toPx(), 0f)); up() }
        content.performTouchInput { swipeUp() }
        content.performTouchInput { swipe(Offset(1f, centerY), Offset(centerX, centerY), SWIPE_MILLIS) }
        content.performTouchInput { down(Offset(1f, centerY)); up() }
        ui.onNodeWithText("Row 0").assertDoesNotExist()
        ui.runOnIdle { assertEquals(emptyList<EdgeTarget>(), opened) }
    }

    @Test fun aSecondFingerOrADisabledScreenNeverNavigates() {
        showChat()
        val content = ui.onNodeWithTag(CONTENT)
        content.performTouchInput {
            down(0, Offset(1f, centerY))
            down(1, center)
            moveBy(0, Offset(0f, -40.dp.toPx()))
            moveBy(0, Offset(60.dp.toPx(), 0f))
            up(1)
            up(0)
        }
        content.performTouchInput { turn(Offset(1f, centerY), -1f, 1f) }
        ui.runOnIdle { enabled.value = false }
        content.performTouchInput { up() }
        ui.runOnIdle { assertEquals(emptyList<EdgeTarget>(), opened) }
    }

    @OptIn(ExperimentalTestApi::class)
    @Test fun sessionPaneResizesAndCollapsesOnlyBesideAnOpenChat() {
        val split = mutableStateOf(true)
        ui.setContent { CompositionLocalProvider(LocalDensity provides Density(0.5f)) {
            Row(Modifier.fillMaxSize()) {
                SessionPane(split.value, 1200.dp) { Text("Sessions") }
                if (split.value) Text("Chat")
            }
        } }
        val handle = ui.onNodeWithContentDescription("Hide session list")
        val chat = ui.onNodeWithText("Chat")
        val initial = chat.getUnclippedBoundsInRoot().left
        handle.performCustomAccessibilityActionWithLabel("Widen session list")
        assertEquals(true, chat.getUnclippedBoundsInRoot().left > initial)
        handle.performClick()
        ui.onNodeWithText("Sessions").assertDoesNotExist()
        ui.onNodeWithContentDescription("Show session list").performClick()
        assertEquals(true, chat.getUnclippedBoundsInRoot().left > initial)
        handle.performClick()
        ui.runOnIdle { split.value = false }
        ui.onNodeWithText("Sessions").assertIsDisplayed()
        ui.onNodeWithContentDescription("Show session list").assertDoesNotExist()
    }

    @Test fun draftMarkersYieldToApprovalsAndUnseenResults() {
        val ordinary = Session("1", "self", "Idle session", "", "", "idle", 1L)
        val waiting = ordinary.copy(id = "2", title = "Approval", status = "waiting", blocker = "permission")
        val unseen = ordinary.copy(id = "3", title = "Updated", hasReply = true, unseen = true, preview = "Complete")
        val rows = listOf(ordinary, waiting, unseen)
        ui.setContent { CompositionLocalProvider(LocalDrafts provides rows.map { it.key }.toSet()) {
            CaudraTheme { Workspace(rows, Filter.All, {}, {}) }
        } }
        ui.onNodeWithText("Draft").assertIsDisplayed()
        ui.onNodeWithText("Permission needed").assertIsDisplayed()
        ui.onNodeWithText("Complete").assertIsDisplayed()
    }

    @Test fun expandingAnEmptyStatusSearchKeepsTheQueryAndProject() {
        val here = Place("App", "/app", "app")
        val match = Session("1", "self", "Release", "App", "Run **checks**", "idle", 1, cwd = here.root)
        val rows = listOf(match, match.copy(id = "2", title = "Elsewhere", cwd = "/elsewhere"),
            match.copy(id = "3", title = "Other task", preview = "Build"))
        val filter = mutableStateOf(Filter.Waiting)
        ui.setContent { CaudraTheme {
            Workspace(rows, filter.value, { filter.value = it }, {}, project = here.key) { Catalog(listOf(here)) }
        } }
        ui.onNode(hasSetTextAction()).performTextInput("checks")
        ui.onNodeWithText("Show 1 match across all statuses").performClick()
        ui.onNodeWithText("Run checks").assertIsDisplayed()
        ui.onNodeWithText("Elsewhere").assertDoesNotExist()
        ui.onNodeWithText("Other task").assertDoesNotExist()
        ui.runOnIdle { assertEquals(Filter.All, filter.value) }
    }

    @Test fun sessionRowsArchiveLeftAndPinRightOnlyWhereAllowed() {
        val changes = mutableListOf<Pair<String, SessionChange>>()
        val idle = Session("1", "self", "Idle session", "", "", "idle", 2L, canArrange = true)
        val working = idle.copy(id = "2", title = "Working session", status = "working", updated = 1L)
        ui.setContent {
            CaudraTheme {
                Workspace(listOf(idle, working), Filter.All, {}, {}, { row, change -> changes += row.title to change })
            }
        }
        fun drag(title: String, distance: Float) = ui.onNodeWithText(title).performTouchInput {
            swipe(center, center + Offset(distance * 120.dp.toPx(), 0f), SWIPE_MILLIS)
        }
        drag(idle.title, -1f)
        drag(idle.title, 1f)
        drag(working.title, -1f)
        ui.onNodeWithText(idle.title).performTouchInput { swipe(center, center - Offset(40.dp.toPx(), 0f), SWIPE_MILLIS) }
        ui.runOnIdle {
            assertEquals(listOf(idle.title to SessionChange.Archive, idle.title to SessionChange.Pin), changes)
        }
    }

    @Test fun homeRowsArchiveLeftAndPinRightLikeTheWorkspace() {
        val changes = mutableListOf<Pair<String, SessionChange>>()
        val lead = Session("1", "self", "Lead session", "", "", "idle", System.currentTimeMillis(), canArrange = true)
        val recent = lead.copy(id = "2", title = "Recent session")
        val working = lead.copy(id = "3", title = "Working session", status = "working")
        ui.setContent { CaudraTheme {
            Home(listOf(lead, recent, working), lead.key, { error("Opened a session") }, {}, change = { row, change -> changes += row.title to change })
        } }
        fun drag(title: String, distance: Float) = ui.onNodeWithText(title).performScrollTo().performTouchInput {
            swipe(center, center + Offset(distance * 120.dp.toPx(), 0f), SWIPE_MILLIS)
        }
        ui.onAllNodesWithText("Just now").assertCountEquals(3)
        drag(lead.title, 1f)
        drag(recent.title, -1f)
        drag(working.title, -1f)
        ui.runOnIdle { assertEquals(listOf(lead.title to SessionChange.Pin, recent.title to SessionChange.Archive), changes) }
    }

    @Test fun swipingAMessageLeftOpensItsActionsWithoutAnotherTap() {
        val reply = "A reply to act on"
        ui.setContent { CaudraTheme { Box { EntryRow(Message("a", Role.Agent, reply), { error("No output") }, true, {}, {}) } } }
        ui.onNodeWithText(reply).performTouchInput { swipe(center, center - Offset(30.dp.toPx(), 0f), SWIPE_MILLIS) }
        ui.onNodeWithText(COPY).assertDoesNotExist()
        ui.onNodeWithText(reply).performTouchInput { swipe(center, center - Offset(90.dp.toPx(), 0f), SWIPE_MILLIS) }
        ui.onNodeWithText(COPY).assertIsDisplayed()
    }

    @Test fun swipingRightQuotesMessagesAndSpringsBackOnToolCards() {
        val quoted = mutableListOf<String>()
        val code = "val answer = 42"
        val call = ToolCall("c", "file_read", "read", ToolStatus.Failed, outcome = "timeout")
        ui.setContent { CaudraTheme { Column {
            EntryRow(Message("a", Role.Agent, "Look:\n\n```kotlin\n$code\n```"), { error("No output") }, true, quoted::add, {})
            EntryRow(call, { error("No output") }, true, quoted::add, {})
        } } }
        fun drag(text: String) = ui.onNodeWithText(text, substring = true).performTouchInput {
            swipe(centerLeft, centerLeft + Offset(100.dp.toPx(), 0f), SWIPE_MILLIS)
        }
        drag("Look:")
        drag(code)
        drag("Timed out")
        ui.runOnIdle { assertEquals(2, quoted.size) }
        ui.onNodeWithText(COPY).assertDoesNotExist()
    }

    @Test fun longMessagesOpenTheirActionsWhereTheFingerSwiped() {
        val message = Message("long", Role.User, "A line in a long message\n\n".repeat(80))
        ui.setContent { CaudraTheme {
            LazyColumn(Modifier.fillMaxSize().testTag(CONTENT)) {
                item { EntryRow(message, { error("No output") }, true, {}, {}) }
            }
        } }
        ui.onNodeWithTag(CONTENT).performTouchInput {
            val start = Offset(center.x, 70.dp.toPx())
            swipe(start, start - Offset(90.dp.toPx(), 0f), SWIPE_MILLIS)
        }
        ui.onNodeWithText(CITE).assertIsDisplayed()
    }
}
