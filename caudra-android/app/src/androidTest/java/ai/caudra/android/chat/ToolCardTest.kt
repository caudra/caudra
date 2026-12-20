package ai.caudra.android.chat

import ai.caudra.android.CaudraTheme
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assert
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onAllNodesWithContentDescription
import androidx.compose.ui.test.onFirst
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

private const val STDERR = "error: test failed"
private val RUN = Verbs("Run", "Running", "Ran")
private val SHELL_HINTS = CardHints(null, RUN, window = true, collapsed = false, script = true)

class ToolCardTest {
    @get:Rule val ui = createComposeRule()

    private fun show(call: ToolCall, read: suspend (OutputRef) -> List<OutputSection> = { error("No deferred output") }) {
        ui.setContent { CaudraTheme { ToolCard(call, read) } }
    }

    @Test fun finishedShellCardStaysFoldedUntilTappedThenShowsStreamsApart() {
        val shell = ToolBody.Shell(Clip(listOf("27 passed"), 0), Clip(listOf(STDERR), 0), null, null, 101, null, false, null, false)
        show(ToolCall("tool:c", "cargo test", "execute", ToolStatus.Done, "27 passed", tool = "shell", hints = SHELL_HINTS, script = "cargo test", body = shell))
        val header = ui.onNodeWithText("Ran cargo test", substring = true)
        header.assert(SemanticsMatcher.expectValue(SemanticsProperties.StateDescription, "Exit 101, collapsed"))
        ui.onNodeWithText(STDERR).assertDoesNotExist()
        header.performClick()
        ui.onNodeWithText("Standard output").assertIsDisplayed()
        ui.onNodeWithText("Standard error").assertIsDisplayed()
        ui.onNodeWithText(STDERR).assertIsDisplayed()
        ui.onNodeWithText("Copy command").assertIsDisplayed()
    }

    @Test fun commandPreviewHighlightsSyntaxWithoutOfferingToCopyAnIncompleteCommand() {
        val source = "sh <<'SH'\nprintf '%s' \"\${name}\" | head -n 2 # check\nSH"
        show(ToolCall("tool:c", "shell", "execute", ToolStatus.Pending, tool = "shell", script = source, scriptPreview = true))
        ui.onNodeWithText("Command preview").assertIsDisplayed()
        ui.onNodeWithText("Copy command").assertDoesNotExist()
        val command = ui.onNodeWithText(source).fetchSemanticsNode().config[SemanticsProperties.Text].single()
        assertEquals(source, command.text)
        assertTrue(command.spanStyles.map { it.item.color }.distinct().size >= 5)
    }

    @Test fun nestedCommandsKeepTheirReadableLabelAndTheirSyntax() {
        val source = "grep -n 'build' Makefile"
        val nested = NestedCall("shell", "shell", ToolStatus.Done, source, null, null)
        show(ToolCall("tool:b", "batch", "other", ToolStatus.Done, body = ToolBody.Calls(listOf(nested), null)))
        ui.onNodeWithText("Shell command").performClick()
        val command = ui.onNodeWithText(source).fetchSemanticsNode().config[SemanticsProperties.Text].single()
        assertEquals(3, command.spanStyles.map { it.item.color }.distinct().size)
    }

    @Test fun editsOpenWithTheirDiffAndSpokenCounts() {
        val file = FileChange("src/answer.ts", 1, 1, listOf(PatchLine(Mark.Removed, "answer = 41", 2), PatchLine(Mark.Added, "answer = 42", 2)), 0, false)
        show(ToolCall("tool:e", "src/answer.ts", "edit", ToolStatus.Done, body = ToolBody.Changes(listOf(file), applied = true, proposed = false)))
        ui.onNodeWithText("answer = 42").assertIsDisplayed()
        ui.onAllNodesWithContentDescription("1 line added, 1 removed", useUnmergedTree = true).onFirst().assertExists()
    }

    @Test fun todoListsShowProgressAndItems() {
        val todos = ToolBody.Todos(listOf(Todo("Verify the output", TodoState.Active, true), Todo("Ship", TodoState.Done, false)))
        show(ToolCall("tool:t", "todo_write", "other", ToolStatus.Done, tool = "todo_write", body = todos))
        ui.onNodeWithText("1 of 2 done").assertIsDisplayed()
        ui.onNodeWithText("Verify the output").assertIsDisplayed()
    }

    @Test fun runningCommandShowsItsLiveTail() {
        show(ToolCall("tool:r", "cargo build", "execute", ToolStatus.Running, "Compiling a\nCompiling b", previewOnly = true, tool = "shell", hints = SHELL_HINTS))
        ui.onNodeWithText("Output so far").assertIsDisplayed()
        ui.onNodeWithText("Compiling b", substring = true).assertIsDisplayed()
    }

    @Test fun deferredResultsLoadOnlyWhenOpened() {
        var reads = 0
        val ref = OutputRef("c", "handle", 320000)
        show(ToolCall("tool:d", "follow", "search", ToolStatus.Done, "Large output", ref, previewOnly = true)) {
            reads++
            listOf(OutputSection("Matches", listOf("src/follow.ts\n  41: export function follow()\n")))
        }
        ui.onNodeWithText("follow", substring = true).performClick()
        ui.runOnIdle { assertEquals(0, reads) }
        ui.onNodeWithText("Open output", substring = true).performClick()
        ui.onNodeWithText("41: export function follow()", substring = true).assertIsDisplayed()
        ui.runOnIdle { assertEquals(1, reads) }
    }
}
