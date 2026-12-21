package ai.caudra.android.chat

import ai.caudra.android.CaudraTheme
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.isSpecified
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.SemanticsNodeInteraction
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.hasScrollToIndexAction
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.unit.dp
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Rule
import org.junit.Test

private const val FIND = "Find in conversation"
private const val NEXT = "Next match"
private const val WAIT_MS = 5_000L

class ConversationFindTest {
    @get:Rule val ui = createComposeRule()

    @Composable
    private fun Findable(chat: ChatState, find: ConversationFind, searching: Boolean = true, earlier: () -> Unit = {}) {
        val list = rememberLazyListState()
        Column(Modifier.height(420.dp)) {
            if (searching) ConversationSearch(chat, find, list, {}, earlier)
            Box(Modifier.weight(1f)) {
                ConversationList(list, false, {}) {
                    items(chat.entries.asReversed(), key = { it.key }) {
                        EntryRow(it, { emptyList() }, true, {}, {}, find = find.highlight(it.key))
                    }
                }
            }
        }
    }

    private fun SemanticsNodeInteraction.highlighted() =
        fetchSemanticsNode().config[SemanticsProperties.Text].any { text -> text.spanStyles.any { it.item.background.isSpecified } }

    @Test fun searchStepsAcrossTheLoadedConversation() {
        val rows = listOf(Message("a", Role.User, "Check the file"), Message("b", Role.Agent, "File saved"))
        val find = ConversationFind()
        ui.setContent { CaudraTheme { Findable(ChatState(entries = rows), find) } }
        ui.onNodeWithContentDescription(FIND).performTextInput("file")
        ui.waitUntil(WAIT_MS) { find.current?.key == "a" }
        ui.onNodeWithText("1/2").assertIsDisplayed()
        assertEquals(true, ui.onNodeWithText("Check the file").highlighted())
        ui.onNodeWithContentDescription(NEXT).performClick()
        ui.waitUntil(WAIT_MS) { find.current?.key == "b" }
        ui.onNodeWithText("Agent: File saved").assertIsDisplayed()
        assertEquals(true, ui.onNodeWithText("File saved").highlighted())
        assertEquals(false, ui.onNodeWithText("Check the file").highlighted())
    }

    @Test fun searchKeepsTheQueryWhileLoadingEarlierMatches() {
        val recent = Message("recent", Role.User, "Check the file")
        val older = Message("older", Role.Agent, "Draft saved")
        val chat = mutableStateOf(ChatState(phase = Phase.Ready, entries = listOf(recent), history = History(50, "snapshot")))
        val find = ConversationFind()
        ui.setContent { CaudraTheme {
            Findable(chat.value, find) { chat.value = chat.value.copy(entries = listOf(older, recent), history = null) }
        } }
        ui.onNodeWithContentDescription(FIND).performTextInput("draft")
        ui.waitUntil(WAIT_MS) { ui.onAllNodesWithText("No matches in loaded messages").fetchSemanticsNodes().isNotEmpty() }
        ui.onNodeWithText("No matches in loaded messages").assertIsDisplayed()
        ui.onNodeWithText("Search earlier messages").performClick()
        ui.waitUntil(WAIT_MS) { find.current?.key == older.key }
        ui.onNodeWithText("Agent: Draft saved").assertIsDisplayed()
        ui.onNodeWithText("Search earlier messages").assertDoesNotExist()
    }

    @Test fun steppingIntoALongReplyBringsTheHighlightedParagraphNearTheTop() {
        val target = "Paragraph 30 needle"
        val reply = Message("reply", Role.Agent, (1..80).joinToString("\n\n") { if (it == 30) target else "Paragraph $it" })
        val rows = listOf(Message("ask", Role.User, "Find the needle"), reply, Message("after", Role.User, "Thanks"))
        val find = ConversationFind()
        val searching = mutableStateOf(true)
        ui.setContent { CaudraTheme { Findable(ChatState(entries = rows), find, searching.value) } }
        ui.onNodeWithContentDescription(FIND).performTextInput("needle")
        ui.waitUntil(WAIT_MS) { find.current?.key == "ask" }
        ui.onNodeWithText("Find the needle").assertIsDisplayed()
        ui.onNodeWithContentDescription(NEXT).performClick()
        ui.waitUntil(WAIT_MS) { find.current?.key == reply.key }
        val list = ui.onNode(hasScrollToIndexAction()).getUnclippedBoundsInRoot()
        val readable = list.top..(list.top + list.bottom) / 2
        ui.waitUntil(WAIT_MS) {
            val top = ui.onAllNodesWithText(target).fetchSemanticsNodes().firstOrNull()?.boundsInRoot?.top
            top != null && with(ui.density) { top.toDp() } in readable
        }
        ui.onNodeWithText(target).assertIsDisplayed()
        assertEquals(true, ui.onNodeWithText(target).highlighted())
        ui.runOnIdle { searching.value = false }
        ui.runOnIdle { assertNull(find.current) }
        assertEquals(false, ui.onNodeWithText(target).highlighted())
    }
}
