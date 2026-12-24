package ai.caudra.android.chat

import ai.caudra.android.CaudraTheme
import androidx.compose.foundation.gestures.scrollBy
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.items
import androidx.compose.ui.Modifier
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.unit.dp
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
    private val lines = (1..60).joinToString("\n\n") { "Line $it" }

    private fun show(vararg entries: Entry) = ui.setContent { CaudraTheme {
        Box(Modifier.height(HEIGHT)) {
            ConversationList(list, false, {}) {
                items(entries.reversed(), key = { it.key }) { EntryRow(it, { emptyList() }, true, {}, {}) }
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
}
