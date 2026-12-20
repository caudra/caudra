package ai.caudra.android.chat

import ai.caudra.android.network.Session
import ai.caudra.android.network.SessionShell
import ai.caudra.android.network.SessionShells
import org.junit.Assert.assertEquals
import org.junit.Test

private const val ROOT = "root"
private const val SHELL = "shell"
private const val TESTS = "cargo test"
private const val BUILD = "cargo build"
private const val CHILD = "t1"
private const val BATCH = "b"
private const val NESTED = "b:1"

class RunningShellsTest {
    private val mainCall = shellCall("c1", TESTS)
    private val childCall = shellCall("c2", BUILD)
    private val batch = ToolCall(
        "${TOOL_KEY_PREFIX}$BATCH", "batch", "other", ToolStatus.Running, tool = "batch",
        body = ToolBody.Calls(listOf(nested(0, "file_read", ToolTone.Done), nested(1, SHELL, ToolTone.Running, BUILD)), null),
    )
    private val worker = child(CHILD, entries = listOf(childCall))
    private val ready = ChatState(phase = Phase.Ready, sessionId = ROOT, running = true, entries = listOf(mainCall, batch))

    private fun shellCall(id: String, script: String, status: ToolStatus = ToolStatus.Running, stage: String? = null) =
        ToolCall("$TOOL_KEY_PREFIX$id", SHELL, "execute", status, tool = SHELL, script = script, stage = stage, output = "tail of $id", previewOnly = true)

    private fun nested(index: Int, name: String, tone: ToolTone, script: String? = null, body: ToolBody? = null) =
        NestedCall(name, script ?: name, tone, script, body, null, index = index)

    private fun child(id: String, state: ChildState = ChildState.Working, root: String = ROOT, entries: List<Entry> = emptyList()) = Child(
        ref = ChildRef(1, id, 0), id = id, sessionId = childSession(root, id), invocationId = null, label = id, state = state,
        parentSessionId = root, parentToolCallId = null, parentPromptId = null, startedAt = null, background = false, activity = null,
        result = null, error = null, reports = emptyList(), entries = entries, shown = ChildShown.Rows, hasEarlier = false,
        pending = null, stopping = false, queuedGuidance = emptyList(), canGuide = false, canStop = false,
    )

    private fun session(count: Int, vararg rows: SessionShell, id: String = ROOT) =
        Session(id, "self", "Title", "", "", "working", 0, shells = SessionShells(count, rows.toList()))

    private fun List<RunningShell>.rows() = map { listOf(it.callId, it.command, it.agent?.taskId, it.background, it.call?.key, it.call?.status) }

    private fun runningShells(state: ChatState, session: Session?, children: List<Child>) = runningWork(state, session, children).shells

    @Test fun onlyLiveAgentsInThisChatAndUnlistedShellsContributeToTheCount() {
        val children = listOf(worker, child("other", root = "another"), child("done", ChildState.Completed))
        val work = runningWork(ready, session(5), children)
        assertEquals(listOf(worker), work.agents)
        assertEquals(2, work.unnamed)
        assertEquals(6, work.count)
        assertEquals(0, runningWork(ready.copy(phase = Phase.Offline("gone")), session(5), children).count)
    }

    @Test fun aMatchingIdNeverExposesAnUnrelatedToolAsShellOutput() {
        val told = session(2, SessionShell(BATCH, null, null), SessionShell("b:0", null, null))
        assertEquals(listOf(null, null), runningShells(ready, told, emptyList()).map { it.call })
    }

    @Test fun toldShellsNameTheirOwnersCallsAndNestedRunners() {
        val told = session(
            5, SessionShell("c1", null, null), SessionShell("c2", CHILD, null), SessionShell("c3", null, "job"),
            SessionShell(NESTED, null, null), SessionShell("c4", "ghost", null), SessionShell("c1", null, null),
        )
        val shells = runningShells(ready, told, listOf(worker))
        assertEquals(RunningShell("c1", TESTS, null, false, mainCall), shells[0])
        assertEquals(RunningShell("c2", BUILD, worker.ref, false, childCall), shells[1])
        assertEquals(
            listOf(
                listOf("c3", toolName(SHELL), null, true, null, null),
                listOf(NESTED, BUILD, null, false, "$TOOL_KEY_PREFIX$NESTED", ToolStatus.Running),
            ),
            shells.drop(2).rows(),
        )
        assertEquals(BUILD, shells[3].call?.script)
    }

    @Test fun toldShellsDropSettledForegroundCallsAndEndedOwnersButKeepBackgroundJobs() {
        val settled = ready.copy(entries = listOf(shellCall("c1", TESTS, ToolStatus.Done)))
        val ended = child(CHILD, ChildState.Completed, entries = listOf(childCall))
        val told = session(4, SessionShell("c1", null, null), SessionShell("c1", null, "job"), SessionShell("c2", CHILD, null), SessionShell("c2", CHILD, "job2"))
        assertEquals(
            listOf(listOf("c1", TESTS, null, true, "${TOOL_KEY_PREFIX}c1", ToolStatus.Done), listOf("c2", BUILD, CHILD, true, "${TOOL_KEY_PREFIX}c2", ToolStatus.Running)),
            runningShells(settled, told, listOf(ended)).rows(),
        )
    }

    @Test fun anAuthoritativeListIgnoresTheTranscriptUnlessItLeavesShellsUnnamed() {
        assertEquals(emptyList<RunningShell>(), runningShells(ready, session(0), listOf(worker)))
        assertEquals(listOf("c1"), runningShells(ready, session(1, SessionShell("c1", null, null)), listOf(worker)).map { it.callId })
        val filled = runningShells(ready, session(3, SessionShell("c1", null, null)), listOf(worker))
        assertEquals(listOf("c1", NESTED, "c2"), filled.map { it.callId })
        assertEquals(listOf(null, null, worker.ref), filled.map { it.agent })
    }

    @Test fun withoutAStatusTheLiveTranscriptNamesOnlyStartedShellsOfRunningOwners() {
        val expected = listOf(listOf("c1", TESTS, null, false, "${TOOL_KEY_PREFIX}c1", ToolStatus.Running), listOf(NESTED, BUILD, null, false, "$TOOL_KEY_PREFIX$NESTED", ToolStatus.Running), listOf("c2", BUILD, CHILD, false, "${TOOL_KEY_PREFIX}c2", ToolStatus.Running))
        for (session in listOf(null, Session(ROOT, "self", "Title", "", "", "unavailable", 0), session(0, id = "other"))) {
            assertEquals(expected, runningShells(ready, session, listOf(worker)).rows())
        }
        val quiet = ready.copy(
            running = false,
            entries = listOf(shellCall("c5", TESTS, ToolStatus.Done), shellCall("c6", TESTS, stage = "awaitingApproval"), mainCall),
        )
        val stranger = child("t2", root = "elsewhere", entries = listOf(shellCall("c7", TESTS)))
        val finished = child("t3", ChildState.Failed, entries = listOf(shellCall("c8", TESTS)))
        val pending = child("t4", entries = listOf(shellCall("c9", TESTS, ToolStatus.Pending), shellCall("c6", TESTS, stage = "awaitingApproval")))
        assertEquals(listOf("c2"), runningShells(quiet, null, listOf(worker, stranger, finished, pending)).map { it.callId })
    }

    @Test fun deeplyNestedShellsAreNamedByTheirPath() {
        val inner = nested(2, SHELL, ToolTone.Running, TESTS)
        val runner = batch.copy(body = ToolBody.Calls(listOf(nested(0, "code", ToolTone.Running, body = ToolBody.Snippet(null, listOf(inner), null, null, null))), null))
        val state = ready.copy(entries = listOf(runner))
        val live = runningShells(state, null, emptyList())
        assertEquals(listOf(listOf("b:0:2", TESTS, null, false, "${TOOL_KEY_PREFIX}b:0:2", ToolStatus.Running)), live.rows())
        assertEquals(live, runningShells(state, session(1, SessionShell("b:0:2", null, null)), emptyList()))
    }

    @Test fun nothingRunsBeforeTheChatIsReadyOrHasASession() {
        val told = session(1, SessionShell("c1", null, null))
        assertEquals(emptyList<RunningShell>(), runningShells(ready.copy(phase = Phase.Connecting), told, listOf(worker)))
        assertEquals(emptyList<RunningShell>(), runningShells(ready.copy(phase = Phase.Offline("gone")), null, listOf(worker)))
        assertEquals(emptyList<RunningShell>(), runningShells(ready.copy(sessionId = null), told, listOf(worker)))
    }
}
