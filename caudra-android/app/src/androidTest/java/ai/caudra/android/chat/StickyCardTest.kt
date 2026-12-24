package ai.caudra.android.chat

import ai.caudra.android.CaudraTheme
import androidx.compose.foundation.gestures.scrollBy
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.items
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.ui.Modifier
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

private const val OUTER = "Several reads"
private const val INNER = "example.com/inner"
private const val THOUGHT = "Thinking"
private val HEIGHT = 420.dp

class StickyCardTest {
    @get:Rule val ui = createComposeRule()
    private val list = LazyListState()
    private lateinit var scope: CoroutineScope
    private val lines = (1..60).joinToString("\n\n") { "Line $it" }
    private val other = lines.replace("Line", "Row")

    private val find = ConversationFind()

    private fun show(vararg entries: Entry) = ui.setContent { CaudraTheme {
        scope = rememberCoroutineScope()
        Box(Modifier.height(HEIGHT)) {
            ConversationList(list, false, {}) {
                items(entries.reversed(), key = { it.key }) { EntryRow(it, { emptyList() }, true, {}, {}, find = find.highlight(it.key)) }
            }
        }
    } }

    private fun top(text: String) = ui.onNodeWithText(text, substring = true, useUnmergedTree = true).getUnclippedBoundsInRoot().top.value

    private fun back(pixels: Float) = ui.runOnIdle { runBlocking { list.scrollBy(pixels) } }

    private fun message(key: String, text: String = lines) = Message(key, Role.Agent, text)

    @Test fun aTitleStaysOnTopUntilItsCardEndsAndFoldsInPlace() {
        show(message("before"), Message("thought", Role.Thought, lines), message("after", "Reply"))
        ui.onNodeWithText(THOUGHT).assertIsDisplayed()
        val pinned = top(THOUGHT)
        assertTrue(pinned in 0f..48f)
        back(300f)
        assertEquals(pinned, top(THOUGHT), 1f)
        ui.onNodeWithText(THOUGHT).performClick()
        ui.waitForIdle()
        ui.onNodeWithText(THOUGHT).assertIsDisplayed()
        ui.onNodeWithText("Reply").assertIsDisplayed()
    }

    @Test fun foldingInTheMiddleOfAConversationLeavesTheTitleWhereItIs() {
        show(message("before"), Message("thought", Role.Thought, lines), message("after"))
        ui.runOnIdle { runBlocking { list.scrollToItem(2, 200) } }
        val pinned = top(THOUGHT)
        ui.onNodeWithText(THOUGHT).performClick()
        ui.waitForIdle()
        assertEquals(pinned, top(THOUGHT), 2f)
    }

    @Test fun aNestedTitlePinsBelowTheCardAroundIt() {
        val body = ToolBody.Text(Clip(lines.split("\n"), 0), prose = true)
        val nested = NestedCall("webfetch", INNER, ToolTone.Done, null, body, null)
        show(ToolCall("tool:b", OUTER, "other", ToolStatus.Done, body = ToolBody.Calls(listOf(nested), null)))
        if (ui.onAllNodesWithText(INNER, substring = true).fetchSemanticsNodes().isEmpty()) ui.onNodeWithText(OUTER, substring = true).performClick()
        ui.onNodeWithText(INNER, substring = true).performClick()
        ui.waitForIdle()
        back(-10_000f)
        back(200f)
        val outer = ui.onNodeWithText(OUTER, substring = true).assertIsDisplayed().getUnclippedBoundsInRoot()
        val inner = ui.onNodeWithText(INNER, substring = true).assertIsDisplayed().getUnclippedBoundsInRoot()
        assertEquals(0f, outer.top.value, 1f)
        assertEquals(outer.bottom.value, inner.top.value, 1f)
        ui.onNodeWithText(INNER, substring = true).performClick()
        ui.waitForIdle()
        ui.onNodeWithText(INNER, substring = true).assertIsDisplayed()
    }

    @Test fun aTitleThatWrapsWhileOpenFoldsInPlace() {
        val title = "Several reads of files " + "with names ".repeat(20)
        val nested = NestedCall("webfetch", INNER, ToolTone.Done, null, ToolBody.Text(Clip(lines.split("\n"), 0), prose = true), null)
        val calls = List(12) { nested }
        show(message("before"), ToolCall("tool:b", title, "other", ToolStatus.Done, body = ToolBody.Calls(calls, null)), message("after"))
        ui.runOnIdle { runBlocking { list.scrollToItem(2) } }
        if (ui.onAllNodesWithText(INNER, substring = true).fetchSemanticsNodes().isNotEmpty()) ui.onNodeWithText(OUTER, substring = true).performClick()
        ui.onNodeWithText(OUTER, substring = true).performClick()
        ui.runOnIdle { runBlocking { list.scrollToItem(2, 100) } }
        fun row() = ui.onNodeWithText(OUTER, substring = true).getUnclippedBoundsInRoot().top.value
        val pinned = row()
        ui.onNodeWithText(OUTER, substring = true).performClick()
        ui.waitForIdle()
        ui.onNodeWithText(INNER, substring = true).assertDoesNotExist()
        assertEquals(pinned, row(), 2f)
    }

    @Test fun aTitleThatWouldCoverTheListScrollsAway() {
        show(message("before"), Notices("notice", listOf(SystemNotice("Changed files " + "and more ".repeat(150) + "\n\n$lines", observation = true))))
        ui.onNodeWithText("Changed files", substring = true).performClick()
        ui.waitForIdle()
        back(-10_000f)
        back(100f)
        assertTrue(top("Changed files") < -48f)
    }

    @Test fun aNoticeThatSearchHoldsOpenStaysWhereItIsWhenTapped() {
        find.show("notice", "Line 30")
        show(message("before", other), Notices("notice", listOf(SystemNotice("Changed files\n\n$lines", observation = true))), message("after", other))
        ui.runOnIdle { runBlocking { list.scrollToItem(2, 300) } }
        val body = top("Line 30")
        ui.onNodeWithText("Changed files").performClick()
        ui.waitForIdle()
        assertEquals(body, top("Line 30"), 1f)
    }

    @Test fun searchBringsAMatchOutFromUnderATitle() {
        find.show("thought", "Line 30")
        show(message("before", other), Message("thought", Role.Thought, lines), message("after", other))
        ui.runOnIdle { runBlocking { list.scrollToItem(2, 300) } }
        val covered = top("Line 30") - 30f
        back(-covered * ui.density.density)
        ui.waitForIdle()
        assertEquals(30f, top("Line 30"), 1f)
        ui.runOnIdle { scope.launch { list.revealMatch("thought", 2, find, 24, animate = false) } }
        ui.waitForIdle()
        assertTrue(top("Line 30") > ui.onNodeWithText(THOUGHT).getUnclippedBoundsInRoot().bottom.value)
    }
}
