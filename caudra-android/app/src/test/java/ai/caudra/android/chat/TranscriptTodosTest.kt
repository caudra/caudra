package ai.caudra.android.chat

import ai.caudra.android.TodoProgress
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Test

private const val TODO_TOOL = "todo_write"
private const val FIRST_CALL = "todos-1"
private const val SECOND_CALL = "todos-2"
private const val BATCH_CALL = "batch-1"
private const val READ = "Read the parser"
private const val FIX = "Fix the bug"
private const val PORT = "Port the old flag"
private const val SHIP = "Ship it"
internal const val PLAN_STEP = "Plan step"

internal fun todoItem(content: String, status: String): JSONObject = JSONObject().put("content", content).put("status", status).put("priority", "medium")

internal fun firstList(): JSONArray = JSONArray().put(todoItem(READ, "in_progress")).put(todoItem(FIX, "pending"))

internal fun secondList(): JSONArray = JSONArray().put(todoItem(READ, "completed")).put(todoItem(FIX, "in_progress")).put(todoItem(PORT, "cancelled"))

internal fun toolUpdate(id: String, status: String?, meta: JSONObject, kind: String = "tool_call"): JSONObject = JSONObject()
    .put("sessionUpdate", kind).put("toolCallId", id).put("title", TODO_TOOL)
    .apply { status?.let { put("status", it) } }
    .put("_meta", JSONObject().put("caudra", meta.put("toolName", meta.optString("toolName", TODO_TOOL))))

internal fun todoWritten(id: String, list: JSONArray, status: String = "completed"): JSONObject =
    toolUpdate(id, status, JSONObject().put("output", JSONObject().put("TodoList", list)))

internal fun planUpdate(list: JSONArray): JSONObject = JSONObject().put("sessionUpdate", "plan").put("entries", list)

internal fun todoTexts(progress: TodoProgress?): List<String>? = progress?.items?.map { it.text }

internal fun contents(list: JSONArray): List<String> = (0 until list.length()).map { list.getJSONObject(it).getString("content") }

class TranscriptTodosTest {
    private val transcript = Transcript()

    private fun shown(complete: Boolean = true) = todoTexts(transcript.progress(complete))

    private fun entry(status: String, list: JSONArray) = JSONObject()
        .put("tool", TODO_TOOL).put("effect", "isolated").put("summary", "").put("status", status)
        .put("output", JSONObject().put("TodoList", list))

    private fun batchStarted() = transcript.apply(toolUpdate(BATCH_CALL, "in_progress", JSONObject().put("toolName", "batch")))

    private fun batchProgress(index: Int, status: String, list: JSONArray, id: String = BATCH_CALL) = transcript.event(JSONObject()
        .put("event", JSONObject().put("type", "batch_progress").put("id", id).put("index", index).put("entry", entry(status, list))))

    private fun batchSaved(vararg entries: JSONObject) = toolUpdate(BATCH_CALL, "completed", JSONObject().put("toolName", "batch")
        .put("output", JSONObject().put("Batch", JSONObject().put("entries", JSONArray(entries.toList())).put("text", ""))))

    @Test fun latestTodoWriteWinsOverAnOlderListAndThePlan() {
        transcript.apply(todoWritten(FIRST_CALL, firstList()))
        transcript.apply(planUpdate(JSONArray().put(todoItem(PLAN_STEP, "pending"))))
        transcript.apply(todoWritten(SECOND_CALL, secondList()))
        val progress = transcript.progress(true)
        assertEquals(listOf(READ, FIX, PORT), todoTexts(progress))
        assertEquals(3, progress?.total)
        assertEquals(1, progress?.done)
    }

    @Test fun draftsAndUnfinishedCallsNeverReplaceTheCommittedList() {
        val endings = listOf(
            toolUpdate(SECOND_CALL, "failed", JSONObject(), "tool_call_update"),
            toolUpdate(SECOND_CALL, "failed", JSONObject().put("outcome", "cancelled"), "tool_call_update"),
            toolUpdate(SECOND_CALL, "failed", JSONObject().put("outcome", "cancelled").put("provenance", "abandoned"), "tool_call_update"),
            toolUpdate(SECOND_CALL, "completed", JSONObject(), "tool_call_update"),
            todoWritten(SECOND_CALL, secondList(), "failed"),
        )
        for (ended in endings) {
            transcript.clear()
            transcript.apply(todoWritten(FIRST_CALL, firstList()))
            transcript.apply(toolUpdate(SECOND_CALL, "pending", JSONObject().put("stage", "drafting")))
            transcript.apply(toolUpdate(SECOND_CALL, null, JSONObject().put("preview", JSONObject().put("todos", secondList())), "tool_call_update"))
            assertEquals(listOf(READ, FIX), shown())
            transcript.apply(ended)
            assertEquals(listOf(READ, FIX), shown())
        }
    }

    @Test fun thePlanIsAFallbackOnlyOnceTheWholeTranscriptIsKnown() {
        transcript.apply(planUpdate(JSONArray().put(todoItem(PLAN_STEP, "pending"))))
        assertEquals(listOf(PLAN_STEP), shown())
        assertNull(transcript.progress(false))
        transcript.apply(planUpdate(JSONArray()))
        assertEquals(0, transcript.progress(true)?.total)
    }

    @Test fun anExplicitEmptyListClearsTheEarlierOneAndHidesThePlan() {
        transcript.apply(planUpdate(JSONArray().put(todoItem(PLAN_STEP, "pending"))))
        transcript.apply(todoWritten(FIRST_CALL, firstList()))
        transcript.apply(todoWritten(SECOND_CALL, JSONArray()))
        assertEquals(0, transcript.progress(true)?.total)
        assertEquals(emptyList<String>(), shown(complete = false))
    }

    @Test fun theListStaysTheSameObjectWhileTextStreams() {
        transcript.apply(todoWritten(FIRST_CALL, firstList()))
        val before = transcript.progress(true)
        transcript.apply(chunk("agent_message_chunk", "Working.", "a1"))
        assertSame(before, transcript.progress(true))
    }

    @Test fun outOfOrderBatchProgressKeepsTheHighestSuccessfulChild() {
        transcript.apply(todoWritten(FIRST_CALL, firstList()))
        batchStarted()
        batchProgress(2, "Error", JSONArray().put(todoItem(SHIP, "pending")))
        assertEquals(listOf(READ, FIX), shown())
        batchProgress(0, "Success", secondList())
        assertEquals(listOf(READ, FIX, PORT), shown())
        batchProgress(1, "Success", JSONArray().put(todoItem(SHIP, "pending")))
        assertEquals(listOf(SHIP), shown())
        batchProgress(1, "Running", firstList())
        assertEquals(listOf(SHIP), shown())
    }

    @Test fun nestedBatchProgressNeverWritesTheMainList() {
        transcript.apply(todoWritten(FIRST_CALL, firstList()))
        batchStarted()
        batchProgress(0, "Running", JSONArray())
        batchProgress(0, "Success", secondList(), id = "$BATCH_CALL:0")
        assertEquals(listOf(READ, FIX), shown())
    }

    @Test fun aSavedBatchIsAuthoritativeLiveAndAfterAReload() {
        for ((status, expected) in listOf("Success" to listOf(READ, FIX, PORT), "Error" to listOf(READ, FIX))) {
            val saved = batchSaved(entry(status, secondList()))
            transcript.clear()
            transcript.apply(todoWritten(FIRST_CALL, firstList()))
            batchStarted()
            batchProgress(0, status, secondList())
            assertEquals(expected, shown())
            transcript.apply(saved)
            assertEquals(expected, shown())
            transcript.clear()
            transcript.apply(todoWritten(FIRST_CALL, firstList()))
            transcript.apply(saved)
            assertEquals(expected, shown())
        }
    }

    @Test fun aSavedBatchWithoutAListDropsTheLiveOneForTheListBefore() {
        transcript.apply(todoWritten(FIRST_CALL, firstList()))
        batchStarted()
        batchProgress(0, "Success", secondList())
        transcript.apply(batchSaved(entry("Error", secondList())))
        assertEquals(listOf(READ, FIX), shown())
    }

    @Test fun anEarlierPageNeverOverwritesANewerListOrPlan() {
        val earlier = Transcript("50:")
        earlier.apply(todoWritten(FIRST_CALL, firstList()))
        earlier.apply(planUpdate(JSONArray().put(todoItem(SHIP, "pending"))))
        transcript.apply(todoWritten(SECOND_CALL, secondList()))
        transcript.apply(planUpdate(JSONArray().put(todoItem(PLAN_STEP, "pending"))))
        transcript.prepend(earlier)
        assertEquals(listOf(READ, FIX, PORT), shown())
        transcript.clear()
        transcript.apply(planUpdate(JSONArray().put(todoItem(PLAN_STEP, "pending"))))
        assertNull(transcript.progress(false))
        transcript.prepend(earlier)
        assertEquals(listOf(READ, FIX), shown(complete = false))
    }

    @Test fun anEarlierPageNeverReplacesTheNewerStateOfTheSameCall() {
        val earlier = Transcript("50:")
        earlier.apply(todoWritten(FIRST_CALL, firstList()))
        earlier.apply(todoWritten(SECOND_CALL, secondList()))
        transcript.apply(toolUpdate(SECOND_CALL, "completed", JSONObject().put("output", JSONObject().put("TodoList", JSONArray())), "tool_call_update"))
        transcript.prepend(earlier)
        assertEquals(emptyList<String>(), shown())
    }
}
