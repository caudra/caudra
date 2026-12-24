package ai.caudra.android.chat

import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.async
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

private const val ROOT = "root"
private const val CHILD = "task_a"
private const val SIBLING = "task_b"
private const val NESTED = "task_c"
private const val CALL = "toolu_task"
private const val PROMPT = "prompt-1"
private const val INVOCATION = "inv_1"
private const val NEWER_INVOCATION = "inv_2"
private const val SNAPSHOT = "snap_1"
private val FEATURES = listOf(GUIDE_FEATURE, LIST_FEATURE, TAIL_FEATURE)

private class Call(val method: String, val params: JSONObject, val answer: CompletableDeferred<JSONObject>)

private class FakeRpc : ChildRpc {
    val calls = mutableListOf<Call>()

    override suspend fun request(method: String, params: JSONObject): JSONObject {
        val answer = CompletableDeferred<JSONObject>()
        calls += Call(method, params, answer)
        return answer.await()
    }

    fun last(method: String) = calls.last { it.method == method }

    fun count(method: String) = calls.count { it.method == method }
}

private fun spawned(taskId: String, call: String = CALL, parent: String = ROOT, prompt: String = PROMPT) = JSONObject()
    .put("sessionId", ROOT).put("subagentId", taskId).put("description", "Look around")
    .put("childSessionId", childSession(ROOT, taskId)).put("parentToolCallId", call)
    .put("parentSessionId", parent).put("parentPromptId", prompt).put("startedAt", 10)

private fun childUpdate(taskId: String, update: JSONObject) = JSONObject().put("sessionId", childSession(ROOT, taskId)).put("update", update)

private fun task(taskId: String, invocation: String, state: String = "running", owner: JSONObject = JSONObject().put("kind", "main")) = JSONObject()
    .put("kind", "agent").put("owner", owner).put("task_id", taskId).put("invocation_id", invocation)
    .put("call_id", CALL).put("root_call_id", CALL).put("label", "Listed").put("state", state).put("background", false)
    .put("mode", "build").put("generation", 1).put("created_at", 5).put("updated_at", 6)
    .put("result_truncated", false).put("reports_truncated", false)

private fun page(updates: List<JSONObject>, total: Int, snapshot: String = SNAPSHOT, changed: Boolean = false, saved: List<String> = emptyList()) = JSONObject()
    .put("taskId", CHILD).put("invocationId", INVOCATION).put("updates", JSONArray(updates))
    .put("nextCursor", JSONObject.NULL).put("prevCursor", JSONObject.NULL).put("total", total)
    .put("snapshotId", snapshot).put("snapshotChanged", changed).put("stableIds", true)
    .put("start", 0).put("end", total).put("saved", JSONArray(saved)).put("settled", JSONArray())
    .put("finished", false).put("dropped", false)

@OptIn(kotlinx.coroutines.ExperimentalCoroutinesApi::class)
class ChildWorkTest {
    private val rpc = FakeRpc()

    private fun TestScope.work(ready: Boolean = true): ChildWork = ChildWork(backgroundScope).also {
        it.attach(rpc, ROOT)
        if (ready) it.ready(FEATURES)
    }

    private fun ChildWork.child(taskId: String = CHILD) = state.value.single { it.id == taskId }

    private fun ChildWork.answerList(vararg tasks: JSONObject) {
        rpc.last(TASK_LIST).answer.complete(JSONObject().put("tasks", JSONArray(tasks.toList())))
    }

    @Test fun childFramesStayOffTheParentAndOnlyAnnouncedChildrenAreOwned() = runTest {
        val work = work()
        assertTrue(work.receive(SUBAGENT_SPAWNED, spawned(CHILD)))
        assertTrue(work.receive(SESSION_UPDATE, childUpdate(CHILD, chunk("agent_message_chunk", "hello", "m1"))))
        assertTrue(work.receive(SESSION_UPDATE, childUpdate("stranger", chunk("agent_message_chunk", "spoof", "m2"))))
        assertFalse(work.receive(SESSION_UPDATE, JSONObject().put("sessionId", ROOT).put("update", chunk("agent_message_chunk", "parent", "m3"))))
        work.flush()
        assertEquals(work.child().ref, work.owner(childSession(ROOT, CHILD)))
        assertNull(work.owner(childSession(ROOT, "stranger")))
        assertEquals(listOf("hello"), work.child().entries.map { (it as Message).text })
        assertEquals(listOf(CHILD), work.state.value.map { it.id })
    }

    @Test fun promptProgressBelongsToTheChildThatReadsIt() = runTest {
        val work = work()
        work.receive(SUBAGENT_SPAWNED, spawned(CHILD))
        assertFalse(work.receive(STRUCTURED_EVENT, promptProgress(1_000).put("sessionId", ROOT)))
        work.flush()
        assertNull(work.child().prefill)
        work.receive(STRUCTURED_EVENT, promptProgress(2_000).put("sessionId", childSession(ROOT, CHILD)))
        work.flush()
        assertEquals(20, work.child().prefill?.percent)
        work.receive(SESSION_UPDATE, childUpdate(CHILD, chunk("agent_message_chunk", "hello", "m1")))
        work.flush()
        assertNull(work.child().prefill)
    }

    @Test fun spawnedFromAForeignParentSessionIsDropped() = runTest {
        val work = work()
        work.receive(SUBAGENT_SPAWNED, spawned(CHILD, parent = "elsewhere"))
        work.receive(SUBAGENT_SPAWNED, spawned(SIBLING, parent = childSession(ROOT, SIBLING)))
        work.flush()
        assertTrue(work.state.value.isEmpty())
    }

    @Test fun delegationsIncludeBatchEntriesAndNestedCallsKeepTheirSession() = runTest {
        val work = work()
        work.receive(SUBAGENT_SPAWNED, spawned(CHILD, call = CALL))
        work.receive(SUBAGENT_SPAWNED, spawned(SIBLING, call = "$CALL:1:2"))
        work.receive(SUBAGENT_SPAWNED, spawned("task_x", call = "${CALL}x"))
        work.receive(SUBAGENT_SPAWNED, spawned(NESTED, call = CALL, parent = childSession(ROOT, CHILD), prompt = "inner"))
        work.flush()
        val main = Delegations(work.state.value, ROOT) {}
        val nested = Delegations(work.state.value, childSession(ROOT, CHILD)) {}
        assertEquals(CHILD, main[CALL]?.id)
        assertEquals(SIBLING, main["$CALL:1:2"]?.id)
        assertNull(main["$CALL:1"])
        assertEquals(NESTED, nested[CALL]?.id)
        assertEquals(listOf(CHILD, SIBLING, "task_x"), work.child(SIBLING).siblings(work.state.value, emptyList()).map { it.id })
    }

    @Test fun savedSiblingsFollowParentCallOrderWithoutCrossingPrompts() = runTest {
        val work = work()
        runCurrent()
        work.answerList(task(SIBLING, "second").put("call_id", "batch:1"), task(CHILD, INVOCATION), task("other", "third").put("call_id", "later"))
        runCurrent()
        fun call(id: String) = ToolCall("tool:$id", "Delegate", "other", ToolStatus.Done)
        val entries = listOf(Message("a", Role.User, "First"), call(CALL), call("batch"), Message("b", Role.User, "Next"), call("later"))
        assertEquals(listOf(CHILD, SIBLING), work.child().siblings(work.state.value, entries).map { it.id })
        assertEquals(listOf(work.child()), work.child().siblings(work.state.value, entries.drop(1)))
    }

    @Test fun nothingIsRequestedUntilReadyThenTheListMapsOwnersAndFailsClosed() = runTest {
        val work = work(ready = false)
        work.open(CHILD)
        runCurrent()
        assertTrue(rpc.calls.isEmpty())
        work.ready(FEATURES)
        runCurrent()
        assertEquals(ROOT, rpc.last(TASK_LIST).params.text("sessionId"))
        work.answerList(
            task(CHILD, INVOCATION),
            task(NESTED, "inv_n", state = "cancelling", owner = JSONObject().put("kind", "child").put("invocation_id", INVOCATION)),
            task(SIBLING, "inv_s", state = "paused"),
            task("task_orphan", "inv_o", owner = JSONObject().put("kind", "child").put("invocation_id", "missing")),
            task("task_odd", "inv_d", owner = JSONObject().put("kind", "peer")),
            task("shell_1", "inv_h").put("kind", "shell"),
        )
        runCurrent()
        assertEquals(listOf(CHILD, NESTED, SIBLING), work.state.value.map { it.id })
        assertEquals(childSession(ROOT, CHILD), work.child(NESTED).parentSessionId)
        assertTrue(work.child(NESTED).stopping)
        assertFalse(work.child(NESTED).canStop)
        assertEquals(ChildState.Unknown, work.child(SIBLING).state)
        assertFalse(work.child(SIBLING).canGuide)
        assertTrue(work.child().canGuide)
    }

    @Test fun anOpenedChildReadsItsTailAndShowsNewerLiveItemsAfterIt() = runTest {
        val work = work(ready = false)
        work.receive(SUBAGENT_SPAWNED, spawned(CHILD))
        work.receive(SESSION_UPDATE, childUpdate(CHILD, chunk("agent_message_chunk", "live", "m9")))
        work.ready(FEATURES)
        work.open(CHILD)
        runCurrent()
        val read = rpc.last(TASK_TRANSCRIPT)
        assertEquals("end", read.params.text("from"))
        assertEquals(listOf("m9"), read.params.strings("have"))
        read.answer.complete(page(listOf(chunk("user_message_chunk", "do it", "u1"), chunk("agent_message_chunk", "saved", "m1")), total = 2))
        runCurrent()
        assertEquals(listOf("do it", "saved", "live"), work.child().entries.map { (it as Message).text })
        assertEquals(ChildShown.Rows, work.child().shown)
        assertEquals(1, rpc.count(TASK_TRANSCRIPT))
    }

    @Test fun aSnapshotThatKeepsChangingStopsReadingAndFailsClosed() = runTest {
        val work = work()
        runCurrent()
        rpc.last(TASK_LIST).answer.complete(JSONObject().put("tasks", JSONArray().put(task(CHILD, INVOCATION))))
        runCurrent()
        work.open(CHILD)
        runCurrent()
        repeat(3) {
            rpc.calls.lastOrNull { it.method == TASK_TRANSCRIPT && !it.answer.isCompleted }
                ?.answer?.complete(page(emptyList(), total = 0, snapshot = "snap_$it", changed = true))
            runCurrent()
        }
        assertEquals(2, rpc.count(TASK_TRANSCRIPT))
        assertEquals(ChildShown.Failed, work.child().shown)
        work.retry(CHILD)
        runCurrent()
        assertEquals(3, rpc.count(TASK_TRANSCRIPT))
    }

    @Test fun aListAskedBeforeANewInvocationCannotRollItBack() = runTest {
        val work = work(ready = false)
        work.receive(SUBAGENT_SPAWNED, spawned(CHILD))
        work.ready(FEATURES)
        runCurrent()
        work.receive(STRUCTURED_EVENT, JSONObject().put("sessionId", ROOT).put("event", JSONObject()
            .put("type", TASK_SAVED).put("taskId", CHILD).put("invocationId", NEWER_INVOCATION).put("messages", 3)))
        work.answerList(task(CHILD, INVOCATION, state = "succeeded"))
        runCurrent()
        assertEquals(NEWER_INVOCATION, work.child().invocationId)
        assertEquals(ChildState.Working, work.child().state)
    }

    @Test fun guidanceIsDoneOnlyWhenTheServerAcknowledgesTheSameTaskAndMode() = runTest {
        val work = work()
        work.receive(SUBAGENT_SPAWNED, spawned(CHILD))
        work.flush()
        val ref = work.child().ref
        val guided = async { work.perform(ChildAction.Guide(ref, "check tests")) }
        runCurrent()
        val guide = rpc.last(TASK_GUIDE)
        assertEquals(false, guide.params.get("interrupt"))
        assertEquals("check tests", guide.params.text("message"))
        assertFalse(work.child().canGuide)
        assertEquals(CHILD_BUSY, work.refusal(ChildAction.Guide(ref, "again")))
        guide.answer.complete(JSONObject().put("taskId", CHILD).put("state", "running").put("guidance", "queued"))
        assertEquals(ChildOutcome.Done(GUIDANCE_SENT), guided.await())
        assertNull(work.child().pending)
        val redirected = async { work.perform(ChildAction.Redirect(ref, "stop and redo")) }
        runCurrent()
        assertEquals(true, rpc.last(TASK_GUIDE).params.get("interrupt"))
        rpc.last(TASK_GUIDE).answer.complete(JSONObject().put("taskId", CHILD).put("state", "running").put("guidance", "queued"))
        assertEquals(ChildOutcome.Refused(CHILD_UNEXPECTED), redirected.await())
        assertEquals(GUIDANCE_EMPTY, work.refusal(ChildAction.Guide(ref, "  ")))
        assertEquals(GUIDANCE_TOO_LONG, work.refusal(ChildAction.Guide(ref, "x".repeat(MAX_GUIDANCE_BYTES + 1))))
    }

    @Test fun stopIsConfirmedOnlyByTheServerAndTheChildEndsOnFinished() = runTest {
        val work = work()
        work.receive(SUBAGENT_SPAWNED, spawned(CHILD))
        work.flush()
        val ref = work.child().ref
        val refused = async { work.perform(ChildAction.Stop(ref)) }
        runCurrent()
        assertEquals(CHILD, rpc.last(SUBAGENT_CANCEL).params.text("subagentId"))
        rpc.last(SUBAGENT_CANCEL).answer.complete(JSONObject().put("outcome", "not_running").put("status", "completed"))
        assertEquals(ChildOutcome.Refused(CHILD_ENDED), refused.await())
        assertFalse(work.child().stopping)
        val stopped = async { work.perform(ChildAction.Stop(ref)) }
        runCurrent()
        rpc.last(SUBAGENT_CANCEL).answer.complete(JSONObject().put("outcome", "stopped"))
        assertEquals(ChildOutcome.Done(STOP_ACCEPTED), stopped.await())
        assertTrue(work.child().stopping)
        assertEquals(CHILD_STOPPING, work.refusal(ChildAction.Stop(ref)))
        work.receive(SUBAGENT_FINISHED, JSONObject().put("sessionId", ROOT).put("subagentId", CHILD).put("status", "cancelled").put("output", "partial\u0007 work"))
        work.flush()
        assertEquals(ChildState.Stopped, work.child().state)
        assertEquals("partial work", work.child().result)
        assertFalse(work.child().stopping)
    }

    @Test fun aDroppedConnectionLosesTheActionAndRetiresOldReferences() = runTest {
        val work = work()
        work.receive(SUBAGENT_SPAWNED, spawned(CHILD))
        work.flush()
        val ref = work.child().ref
        val stopped = async { work.perform(ChildAction.Stop(ref)) }
        runCurrent()
        work.detach()
        rpc.last(SUBAGENT_CANCEL).answer.complete(JSONObject().put("outcome", "stopped"))
        assertEquals(ChildOutcome.Lost, stopped.await())
        work.attach(rpc, ROOT)
        work.ready(FEATURES)
        work.receive(SUBAGENT_SPAWNED, spawned(CHILD))
        work.flush()
        assertEquals(CHILD_CHANGED, work.refusal(ChildAction.Stop(ref)))
        assertFalse(work.child().stopping)
        assertTrue(work.child().canStop)
    }

    @Test fun queuedGuidanceLeavesOnceTheChildTakesIt() = runTest {
        val work = work()
        work.receive(SUBAGENT_SPAWNED, spawned(CHILD))
        work.receive(STRUCTURED_EVENT, JSONObject().put("sessionId", ROOT).put("event", JSONObject()
            .put("type", GUIDANCE_QUEUED).put("task_id", CHILD).put("id", "g1").put("text", "use the cache")))
        work.flush()
        assertEquals(listOf("use the cache"), work.child().queuedGuidance)
        work.receive(SESSION_UPDATE, childUpdate(CHILD, chunk("user_message_chunk", "Guidance: use the cache", "u2")))
        work.flush()
        assertTrue(work.child().queuedGuidance.isEmpty())
    }

    @Test fun whatAChildWasToldKeepsItsPlaceBetweenLiveAndSavedPages() = runTest {
        val told = JSONObject("""{"eventId":"live","event":{"type":"injected","text":"<system-reminder>\nStill running\n</system-reminder>","message_id":"n1"}}""")
        val work = work(ready = false)
        work.receive(SUBAGENT_SPAWNED, spawned(CHILD))
        work.receive(STRUCTURED_EVENT, JSONObject(told.toString()).put("sessionId", childSession(ROOT, CHILD)))
        work.flush()
        assertEquals("Still running", (work.child().entries.single() as Notices).text)
        work.ready(FEATURES)
        work.open(CHILD)
        runCurrent()
        fun indexed(kind: String, id: String, index: Int) = chunk(kind, id, id).put("_meta", JSONObject("""{"caudra":{"messageIndex":$index}}"""))
        val saved = page(listOf(indexed("user_message_chunk", "u1", 0), indexed("agent_message_chunk", "m1", 2)), total = 3)
        saved.put("notices", JSONArray().put(told.put("eventId", "history:n1").put("messageIndex", 1)))
        rpc.last(TASK_TRANSCRIPT).answer.complete(saved)
        runCurrent()
        assertEquals(listOf("user:u1", "notice:n1", "agent:m1"), work.child().entries.map { it.key })
    }

    @Test fun guidanceAChildNeverReadIsReportedWhenItEnds() = runTest {
        val unread = mutableListOf<String>()
        val work = ChildWork(backgroundScope) { unread += it.label }.also { it.attach(rpc, ROOT); it.ready(FEATURES) }
        work.receive(SUBAGENT_SPAWNED, spawned(CHILD))
        val queued = JSONObject().put("type", GUIDANCE_QUEUED).put("task_id", CHILD).put("id", "g").put("text", "use the cache")
        work.receive(STRUCTURED_EVENT, JSONObject().put("sessionId", ROOT).put("event", queued))
        val finished = JSONObject().put("sessionId", ROOT).put("subagentId", CHILD).put("status", "completed")
        repeat(2) { work.receive(SUBAGENT_FINISHED, finished) }
        assertEquals(listOf("Look around"), unread)
    }

    @Test fun visibleTextDropsControlsAndBidiOverridesButKeepsEmoji() {
        val family = "\uD83D\uDC68\u200D\uD83D\uDC69\u200D\uD83D\uDC67"
        assertEquals("ab c $family", visible("a\u0000b\u202E c $family", CHILD_LABEL_LIMIT))
        assertEquals("one two", visible("one\ntwo", CHILD_LABEL_LIMIT))
        assertEquals("one\ntwo", visible("one\r\ntwo", CHILD_LABEL_LIMIT, multiline = true))
        assertNull(visible("\u0007\u200B", CHILD_LABEL_LIMIT))
    }

    @Test fun listedResultPrefersTheFullOutputOverThePreview() {
        val listed = ChildTask.parse(task(CHILD, INVOCATION, state = "failed")
            .put("result", JSONObject().put("output", "full answer").put("is_error", true))
            .put("result_preview", "full…"))!!
        assertEquals("full answer", listed.result)
        assertEquals("full answer", listed.error)
        assertEquals(ChildState.Failed, listed.state)
    }
}
