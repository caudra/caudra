package ai.caudra.android.chat

import ai.caudra.android.CaudraTheme
import android.graphics.Bitmap
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.input.key.Key
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.ExperimentalTestApi
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assert
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.hasClickAction
import androidx.compose.ui.test.hasScrollAction
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onAllNodesWithContentDescription
import androidx.compose.ui.test.onFirst
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performCustomAccessibilityActionWithLabel
import androidx.compose.ui.test.performKeyInput
import androidx.compose.ui.test.performScrollToNode
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.pressKey
import androidx.compose.ui.test.swipe
import androidx.compose.ui.unit.dp
import java.io.ByteArrayOutputStream
import kotlin.io.encoding.Base64
import okio.Buffer
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

private const val STDERR = "error: test failed"
private const val DETAILS = "Execution details"
private val RUN = Verbs("Run", "Running", "Ran")
private val SHELL_HINTS = CardHints(null, RUN, script = true)

class ToolCardTest {
    @get:Rule val ui = createComposeRule()

    private fun show(call: ToolCall, read: suspend (OutputRef) -> List<OutputSection> = { error("No deferred output") }) {
        ui.setContent { CaudraTheme { ToolCard(call, read) } }
    }

    private fun png(): String {
        val bitmap = Bitmap.createBitmap(1600, 800, Bitmap.Config.ARGB_8888)
        val stream = ByteArrayOutputStream()
        bitmap.compress(Bitmap.CompressFormat.PNG, 100, stream)
        bitmap.recycle()
        return Base64.encode(stream.toByteArray())
    }

    @Test fun imageResultsZoomAndReturnToTheirPreview() {
        val caption = "Build times"
        val body = ToolBody.Media(caption, ToolImage.Inline(png()))
        show(ToolCall("tool:i", "chart.png", "read", ToolStatus.Done, tool = "view_image", body = body))
        val preview = hasText(caption) and hasClickAction()
        ui.waitUntil(5000) { ui.onAllNodes(preview).fetchSemanticsNodes().isNotEmpty() }
        ui.onNode(preview).assertIsDisplayed().performClick()
        ui.waitUntil(5000) { ui.onAllNodesWithContentDescription("Zoom in").fetchSemanticsNodes().isNotEmpty() }
        ui.onNodeWithContentDescription("Zoom out").assertIsNotEnabled()
        ui.onNodeWithContentDescription("Zoom in").performClick()
        ui.onNodeWithContentDescription("Zoom out").assertIsEnabled()
        ui.onNodeWithText("Fit image").performClick()
        ui.onNodeWithContentDescription("Zoom out").assertIsNotEnabled()
        ui.onNodeWithContentDescription("Close image").performClick()
        ui.onNode(preview).assertIsDisplayed()
    }

    @Test fun aCorruptImageKeepsItsCaptionWithoutOpeningTheViewer() {
        val body = ToolBody.Media("Bad image", ToolImage.Inline("bm90IGEgcG5n"))
        show(ToolCall("tool:i", "bad.png", "read", ToolStatus.Done, tool = "view_image", body = body))
        ui.waitUntil(5000) { ui.onAllNodes(hasText("Retry")).fetchSemanticsNodes().isNotEmpty() }
        ui.onNodeWithText("Bad image").assertIsDisplayed()
        ui.onNodeWithText("Retry").performClick()
        ui.onNodeWithContentDescription("Close image").assertDoesNotExist()
    }

    @Test fun deferredImagesUseTheSamePreviewWhenOpened() {
        val encoded = png()
        val result = """{"Image":{"source":{"type":"base64","media_type":"image/png","data":"$encoded"},"text":"Timeline"}}"""
        val ref = OutputRef("i", "handle", result.length)
        show(ToolCall("tool:i", "chart.png", "read", ToolStatus.Done, deferred = ref, tool = "view_image")) {
            outputSections(Buffer().writeUtf8(result))
        }
        ui.onNodeWithText("chart.png", substring = true).performClick()
        ui.onNodeWithText("Open output", substring = true).performClick()
        val preview = hasText("Timeline") and hasClickAction()
        ui.waitUntil(5000) { ui.onAllNodes(preview).fetchSemanticsNodes().isNotEmpty() }
        ui.onNode(preview).assertIsDisplayed()
    }

    @Test fun finishedShellCardStaysFoldedUntilTappedThenShowsStreamsApart() {
        val shell = ToolBody.Shell(Clip(listOf("27 passed"), 0), Clip(listOf(STDERR), 0), null, null, 101, null, false, null, false)
        show(ToolCall("tool:c", "cargo test", "execute", ToolStatus.Done, "27 passed", tool = "shell", hints = SHELL_HINTS, script = "cargo test", body = shell))
        val header = ui.onNodeWithText("Ran cargo test", substring = true)
        header.assert(SemanticsMatcher.expectValue(SemanticsProperties.StateDescription, "Command failed, collapsed"))
        ui.onNodeWithText(STDERR).assertDoesNotExist()
        header.performClick()
        ui.onNodeWithText("Standard output").assertIsDisplayed()
        ui.onNodeWithText("Standard error").assertIsDisplayed()
        ui.onNodeWithText(STDERR).assertIsDisplayed()
        ui.onNodeWithText("Copy command").assertIsDisplayed()
        ui.onNodeWithText("101", substring = true).assertDoesNotExist()
    }

    @Test fun swipingAnExpandedNestedCallShowsItsMetadataOnlyInExecutionDetails() {
        val shell = ToolBody.Shell(clipOf("passed"), clipOf(""), null, null, 0, null, false, "crates/web", false, durationMs = 12)
        val child = NestedCall("shell", "cargo test", ToolTone.Done, "cargo test", shell, null)
        val call = ToolCall("c", "batch", "other", ToolStatus.Done, body = ToolBody.Calls(listOf(child), null), durationMs = 1200)
        ui.setContent { CaudraTheme { EntryRow(call, { error("No output") }, false, {}, {}) } }
        ui.onNodeWithText("1 tool call").performClick()
        val header = ui.onNodeWithText(child.heading())
        header.performClick()
        ui.onNodeWithText("passed").assertIsDisplayed()
        for (text in listOf("crates/web", "Exit 0", "<0.1s", "1.2s", DETAILS)) ui.onNodeWithText(text, substring = true).assertDoesNotExist()
        header.performTouchInput { swipe(center, center - Offset(80.dp.toPx(), 0f)) }
        ui.onNodeWithText("More").performClick()
        ui.onNodeWithText(DETAILS).performClick()
        ui.onNodeWithText("1.2s").assertIsDisplayed()
        for (text in listOf("1 · ${child.heading()}", "<0.1s", "Exit code", "0", "crates/web")) {
            ui.onNode(hasScrollAction()).performScrollToNode(hasText(text))
            ui.onNodeWithText(text).assertIsDisplayed()
        }
        ui.onNodeWithText("Close").performClick()
        ui.onNodeWithText("passed").assertIsDisplayed()
        ui.onNodeWithText("crates/web").assertDoesNotExist()
    }

    @OptIn(ExperimentalTestApi::class)
    @Test fun metadataOnlySideToolSupportsTalkBackAndShiftF10WithoutCopyableText() {
        val call = ToolCall("c", "file_read", "read", ToolStatus.Failed, outcome = "timeout", durationMs = 3200)
        ui.setContent { CaudraTheme { EntryRow(call, { error("No output") }, false, {}, {}) } }
        ui.onNodeWithText("Timed out").assertIsDisplayed()
        ui.onNodeWithText("3.2s", substring = true).assertDoesNotExist()
        val row = ui.onNode(SemanticsMatcher.keyIsDefined(SemanticsActions.CustomActions))
        row.performCustomAccessibilityActionWithLabel(DETAILS)
        ui.onNodeWithText("3.2s").assertIsDisplayed()
        ui.onNodeWithText("Close").performClick()
        row.performSemanticsAction(SemanticsActions.RequestFocus)
        row.performKeyInput { keyDown(Key.ShiftLeft); pressKey(Key.F10); keyUp(Key.ShiftLeft) }
        ui.onNodeWithText("Review passages").assertDoesNotExist()
        ui.onNodeWithText(DETAILS).performClick()
        ui.onNodeWithText("3.2s").assertIsDisplayed()
    }

    @Test fun commandPreviewHighlightsSyntaxWithoutOfferingToCopyAnIncompleteCommand() {
        val source = "sh <<'SH'\nprintf '%s' \"\${name}\" | head -n 2 # check\nSH"
        show(ToolCall("tool:c", "shell", "execute", ToolStatus.Pending, tool = "shell", script = source, scriptPreview = true))
        ui.onNodeWithText("sh <<'SH'", substring = true).performClick()
        ui.onNodeWithText("Command preview").assertIsDisplayed()
        ui.onNodeWithText("Copy command").assertDoesNotExist()
        val command = ui.onNodeWithText(source).fetchSemanticsNode().config[SemanticsProperties.Text].single()
        assertEquals(source, command.text)
        assertTrue(command.spanStyles.map { it.item.color }.distinct().size >= 5)
    }

    @Test fun nestedCommandsKeepTheirReadableLabelAndTheirSyntax() {
        val source = "grep -n 'build' Makefile"
        val nested = NestedCall("shell", "shell", ToolTone.Done, source, null, null)
        show(ToolCall("tool:b", "batch", "other", ToolStatus.Done, body = ToolBody.Calls(listOf(nested), null)))
        ui.onNodeWithText("1 tool call").performClick()
        ui.onNodeWithText("Shell command").performClick()
        val command = ui.onNodeWithText(source).fetchSemanticsNode().config[SemanticsProperties.Text].single()
        assertEquals(3, command.spanStyles.map { it.item.color }.distinct().size)
    }

    @Test fun batchRowsAnnounceEachStateOnceAndKeepDiffCounts() {
        val file = FileChange("a", 2, 1, emptyList(), 0, false)
        val calls = listOf(
            NestedCall("file_edit", "a", ToolTone.Done, null, ToolBody.Changes(listOf(file), true, false), null),
            NestedCall("webfetch", "", ToolTone.Running, null, null, null, index = 1),
            NestedCall("shell", "", ToolTone.Approval, null, null, null, index = 2),
            NestedCall("file_glob", "", ToolTone.Queued, null, null, null, index = 3),
        )
        show(ToolCall("tool:b", "batch", "other", ToolStatus.Running, body = ToolBody.Calls(calls, null)))
        ui.onNodeWithText("4 tool calls").performClick()
        for ((index, call) in calls.withIndex()) {
            val label = if (index == 0) "Done, collapsed" else call.tone.label
            ui.onNodeWithText(call.heading()).assert(SemanticsMatcher.expectValue(SemanticsProperties.StateDescription, label))
        }
        ui.onAllNodesWithContentDescription("2 lines added, 1 removed", useUnmergedTree = true).onFirst().assertExists()
        ui.onNode(SemanticsMatcher.keyIsDefined(SemanticsProperties.ProgressBarRangeInfo)).assertDoesNotExist()
    }

    @Test fun editsKeepSpokenCountsAndOpenTheirDiffOnRequest() {
        val file = FileChange("src/answer.ts", 1, 1, listOf(PatchLine(Mark.Removed, "answer = 41", 2), PatchLine(Mark.Added, "answer = 42", 2)), 0, false)
        show(ToolCall("tool:e", "src/answer.ts", "edit", ToolStatus.Done, body = ToolBody.Changes(listOf(file), applied = true, proposed = false)))
        ui.onNodeWithText("answer = 42").assertDoesNotExist()
        ui.onNodeWithText("src/answer.ts").performClick()
        ui.onNodeWithText("answer = 42").assertIsDisplayed()
        ui.onAllNodesWithContentDescription("1 line added, 1 removed", useUnmergedTree = true).onFirst().assertExists()
    }

    @Test fun todoListsShowProgressAndItems() {
        val todos = ToolBody.Todos(listOf(Todo("Verify the output", TodoState.Active, true), Todo("Ship", TodoState.Done, false)))
        show(ToolCall("tool:t", "todo_write", "other", ToolStatus.Done, tool = "todo_write", body = todos))
        ui.onNodeWithText("Verify the output").assertDoesNotExist()
        ui.onNodeWithText("task list", substring = true).performClick()
        ui.onNodeWithText("1 of 2 done").assertIsDisplayed()
        ui.onNodeWithText("Verify the output").assertIsDisplayed()
    }

    @Test fun theReadersExpansionChoiceSurvivesStreamingAndCompletion() {
        val live = ToolCall("tool:r", "cargo build", "execute", ToolStatus.Running, "Compiling a\nCompiling b", previewOnly = true, tool = "shell", hints = SHELL_HINTS)
        val call = mutableStateOf(live)
        ui.setContent { CaudraTheme { ToolCard(call.value) { error("No deferred output") } } }
        ui.onNodeWithText("Output so far").assertDoesNotExist()
        ui.onNodeWithText("Running cargo build").performClick()
        ui.onNodeWithText("Output so far").assertIsDisplayed()
        ui.onNodeWithText("Compiling b", substring = true).assertIsDisplayed()
        ui.runOnIdle { call.value = live.copy(status = ToolStatus.Done, output = "Finished", previewOnly = false) }
        ui.onNodeWithText("Finished").assertIsDisplayed()
        ui.onNodeWithText("Ran cargo build").performClick()
        ui.runOnIdle { call.value = call.value.copy(output = "Final result") }
        ui.onNodeWithText("Final result").assertDoesNotExist()
    }

    @Test fun expandedToolAnswersUseNativeHeadingsAndCode() {
        val answer = proseOf("## Findings\n\n```kotlin\nval answer = 42\n```")
        show(ToolCall("tool:r", "Review changes", "other", ToolStatus.Done, tool = "task", body = ToolBody.Text(answer, true)))
        ui.onNodeWithText("Review changes", substring = true).performClick()
        ui.onNodeWithText("Findings").assertIsDisplayed()
        ui.onNodeWithText("val answer = 42").assertIsDisplayed()
        ui.onNodeWithText("```", substring = true).assertDoesNotExist()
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
