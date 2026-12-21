package ai.caudra.android.chat

import ai.caudra.android.CaudraTheme
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.test.assert
import androidx.compose.ui.test.assertHasNoClickAction
import androidx.compose.ui.test.assertHeightIsAtLeast
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertWidthIsAtLeast
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.unit.dp
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

private const val BUILD = "cargo build"

class RunningWorkTest {
    @get:Rule val ui = createComposeRule()

    private fun agent(id: String, label: String) = Child(
        ref = ChildRef(1, id, 1), id = id, sessionId = "parent/$id", invocationId = null, label = label,
        state = ChildState.Working, parentSessionId = "parent", parentToolCallId = id, parentPromptId = null,
        startedAt = null, background = false, activity = null, result = null, error = null, reports = emptyList(),
        entries = emptyList(), shown = ChildShown.Empty, hasEarlier = false, pending = null, stopping = false,
        queuedGuidance = emptyList(), canGuide = true, canStop = true,
    )

    @Test fun compactButtonKeepsTheFullSpokenLabelAndTapTarget() {
        val compact = mutableStateOf(false)
        var opens = 0
        ui.setContent { CaudraTheme { RunningButton(3, compact.value) { opens++ } } }
        ui.onNodeWithText("3 running").assertHeightIsAtLeast(48.dp).performClick()
        ui.runOnIdle { compact.value = true }
        ui.onNodeWithContentDescription("3 running").assertHeightIsAtLeast(48.dp).assertWidthIsAtLeast(48.dp).performClick()
        ui.runOnIdle { assertEquals(2, opens) }
    }

    @Test fun onlyTheExactSessionNeedingInputMovesFirstAndOpensItsInspector() {
        val first = agent("read", "Read files")
        val waiting = agent("read-more", "Read tests")
        val ask = UnsupportedAsk(RpcId.Number(7), waiting.sessionId, "Question", JSONObject())
        var inspected: Child? = null
        ui.setContent { CaudraTheme {
            RunningSheet(RunningWork(listOf(first, waiting), emptyList()), listOf(ask), { inspected = it }, { _, _ -> emptyList() }, {})
        } }
        ui.onNodeWithText("Running now").assertIsDisplayed()
        val row = ui.onNodeWithText("Needs your input").assert(hasText(waiting.label))
        assertTrue(row.getUnclippedBoundsInRoot().top < ui.onNodeWithText(first.label).getUnclippedBoundsInRoot().top)
        row.performClick()
        ui.runOnIdle { assertEquals(waiting, inspected) }
    }

    @Test fun oneTapShowsTheCommandOnceAndFollowsLiveOutputUntilCollapsed() {
        val call = mutableStateOf(ToolCall("tool:c", BUILD, "execute", ToolStatus.Running, "Compiling", previewOnly = true, tool = "shell", script = BUILD))
        ui.setContent { CaudraTheme {
            val shell = RunningShell("c", BUILD, null, false, call.value)
            RunningSheet(RunningWork(emptyList(), listOf(shell)), emptyList(), {}, { _, _ -> emptyList() }, {})
        } }
        ui.onNodeWithText("Compiling").assertDoesNotExist()
        ui.onNodeWithText(BUILD).assert(hasText("Main chat")).performClick()
        ui.onNodeWithText(BUILD).assertIsDisplayed()
        ui.onNodeWithText("Compiling").assertIsDisplayed()
        ui.runOnIdle { call.value = call.value.copy(output = "Linking") }
        ui.onNodeWithText("Linking").assertIsDisplayed()
        ui.onNodeWithText("Shell").performClick()
        ui.onNodeWithText("Linking").assertDoesNotExist()
    }

    @Test fun missingDetailsAreNotClickableAndDeferredOutputBelongsToTheAgent() {
        val agent = agent("tests", "Run tests")
        val ref = OutputRef("c", "handle", 320000)
        val call = ToolCall("tool:c", BUILD, "execute", ToolStatus.Running, deferred = ref, tool = "shell")
        val shells = listOf(RunningShell("c", "git status", null, false, null), RunningShell("c", BUILD, agent.ref, true, call))
        val reads = mutableListOf<Pair<OutputRef, ChildRef?>>()
        ui.setContent { CaudraTheme {
            RunningSheet(RunningWork(listOf(agent), shells), emptyList(), {}, { output, owner ->
                reads.add(output to owner)
                listOf(OutputSection("Build", listOf("Compiling")))
            }, {})
        } }
        ui.onNodeWithText("git status").assertHasNoClickAction()
        ui.onNodeWithText(BUILD).assert(hasText("Run tests · Background")).performClick()
        ui.runOnIdle { assertTrue(reads.isEmpty()) }
        ui.onNodeWithText("Open output", substring = true).performClick()
        ui.runOnIdle { assertEquals(listOf(ref to agent.ref), reads) }
    }
}
