package ai.caudra.android.chat

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

private const val SHELL_CARD = """{"collapsed":false,"compact":false,"write":false,"row":false,"live":"script","label":"Ran tests","family":"shell","verbs":{"plain":"Run","present":"Running","past":"Ran"},"window":true}"""
private const val SHELL_OUTPUT = """{"Shell":{"model_text":"test result: FAILED","relative_workdir":"crates/web","timeout_ms":120000,"duration_ms":8100,"exit_code":101,"signal":null,"timed_out":false,"output_limit_exceeded":false,"final_sequence":42,"stdout_utf8_bytes":2048,"stderr_utf8_bytes":42,"stdout":"running 28 tests\ntest result: FAILED. 27 passed; 1 failed\n","stderr":"error: test failed\n","stdout_capture_truncated":false,"stderr_capture_truncated":false,"stdout_preview_truncated":false,"stderr_preview_truncated":false,"stdout_redraws_collapsed":0,"stderr_redraws_collapsed":0,"filter":{"stages":["cargo"],"unfiltered_utf8_bytes":2144,"filtered_utf8_bytes":536}}}"""
private const val PATCH_OUTPUT = """{"Patch":{"files":[{"path":"src/answer.ts","patch":"@@ -1,2 +1,2 @@ export\n export const question = \"life\"\n-export const answer = 41\n+export const answer = 42\n","additions":1,"deletions":1}]}}"""
private const val GREP_OUTPUT = """{"GrepResult":{"entries":[{"path":"src/chat/follow.ts","groups":[{"lines":[{"line_nr":41,"text":"export function follow()","is_match":true},{"line_nr":42,"text":"  switch (event.type) {","is_match":false}]}]},{"path":"src/chat/list.tsx","groups":[{"lines":[{"line_nr":133,"text":"const followOutput","is_match":true}]},{"lines":[{"line_nr":222,"text":"<FollowOutput/>","is_match":true}]}]}]}}"""
private const val BATCH_OUTPUT = """{"Batch":{"entries":[{"tool":"file_read","effect":"read_only","summary":"README.md","status":"Success","output":{"Plain":{"text":"# Caudra\n"}}},{"tool":"shell","effect":"mutating","summary":"cargo fmt --check","status":"Error","input":{"Script":{"language":"shellscript","code":"cargo fmt --check"}},"output":{"Plain":{"text":"Diff in src/main.rs"}}}],"text":"2 calls"}}"""

class ToolBodyTest {
    private val transcript = Transcript()

    private fun call() = transcript.snapshot().single() as ToolCall

    private fun update(status: String? = null, meta: JSONObject? = null, title: String? = null, input: JSONObject? = null): JSONObject = JSONObject()
        .put("sessionUpdate", "tool_call_update").put("toolCallId", "c")
        .apply { status?.let { put("status", it) } }
        .apply { title?.let { put("title", it) } }
        .apply { input?.let { put("rawInput", it) } }
        .apply { meta?.let { put("_meta", JSONObject().put("caudra", it)) } }

    private fun body(json: String) = toolBody(JSONObject(json))

    @Test fun shellResultKeepsStreamsApartAndReportsItsExitInTheSummary() {
        transcript.apply(update("in_progress", JSONObject().put("toolName", "shell").put("card", JSONObject(SHELL_CARD)), "cargo test",
            JSONObject().put("command", "cargo test\n  --lib")))
        assertEquals("Running", call().summary().verb)
        assertEquals(ToolTone.Busy, call().summary().tone)
        transcript.apply(update("completed", JSONObject().put("output", JSONObject(SHELL_OUTPUT)).put("durationMs", 8100).put("annotation", "2 lines · ~40 tokens")))
        val call = call()
        val shell = call.body as ToolBody.Shell
        assertEquals(listOf("running 28 tests", "test result: FAILED. 27 passed; 1 failed"), shell.stdout.lines)
        assertEquals(listOf("error: test failed"), shell.stderr.lines)
        assertEquals(listOf("test result: FAILED"), shell.filtered?.lines)
        assertEquals(75, shell.saved)
        assertEquals("crates/web", shell.workdir)
        assertEquals("cargo test\n  --lib", call.script)
        val summary = call.summary()
        assertEquals(ToolSummary("Ran", "cargo test", "Exit 101", "Exit 101 · 2 lines · 8.1s", ToolTone.Warning, null, null), summary)
        assertTrue(call.expandable)
        assertFalse(call.opensByDefault())
        assertEquals("test result: FAILED", call.output)
    }

    @Test fun aDraftIsReplacedByTheOriginalCommandAndCutStreamsAreMarked() {
        val meta = JSONObject().put("toolName", "shell").put("card", JSONObject(SHELL_CARD))
        transcript.apply(update("pending", meta.put("preview", JSONObject().put("body", "echo \"name")), "shell"))
        assertTrue(call().scriptPreview)
        assertTrue(call().opensByDefault())
        val source = "echo \"name\""
        transcript.apply(update("in_progress", input = JSONObject().put("command", source)))
        assertFalse(call().scriptPreview)
        val output = JSONObject("""{"Shell":{"stdout":"ü","stdout_utf8_bytes":99,"stdout_capture_truncated":true,"exit_code":0,"duration_ms":410}}""")
        transcript.apply(update("completed", JSONObject().put("output", output)))
        assertEquals(source, call().script)
        assertEquals("Exit 0 · 0.4s", call().summary().detail)
        assertEquals(listOf("stdout truncated: kept the last 2 bytes of 99 bytes"), (call().body as ToolBody.Shell).cuts)
        transcript.apply(update(input = JSONObject().put("command", "x".repeat(MAX_SCRIPT_CHARS + 1))))
        assertTrue(call().scriptPreview)
    }

    @Test fun patchesNumberLinesFromTheirHunksAndCountChanges() {
        val changes = body(PATCH_OUTPUT) as ToolBody.Changes
        val file = changes.files.single()
        assertEquals("src/answer.ts", file.path)
        assertEquals(1 to 1, file.added to file.removed)
        assertEquals(
            listOf(
                PatchLine(Mark.Gap, "Line 1 · export"),
                PatchLine(Mark.Context, "export const question = \"life\"", 1),
                PatchLine(Mark.Removed, "export const answer = 41", 2),
                PatchLine(Mark.Added, "export const answer = 42", 2),
            ),
            file.lines,
        )
        assertTrue(changes.applied)
        val failed = ToolCall("tool:c", "src/answer.ts", "edit", ToolStatus.Done, body = changes.copy(applied = false))
        assertEquals("Not applied", failed.problem())
        assertTrue(failed.opensByDefault())
    }

    @Test fun beforeAndAfterDiffsFoldLongUnchangedRuns() {
        val before = (1..20).joinToString("\n") { "line $it" }
        val after = before.replace("line 10", "line ten")
        val lines = diffChange("a.txt", before, after).lines
        assertEquals(PatchLine(Mark.Gap, unchanged(6)), lines.first())
        assertEquals(listOf(Mark.Removed, Mark.Added), lines.filter { it.mark == Mark.Removed || it.mark == Mark.Added }.map { it.mark })
        assertEquals(PatchLine(Mark.Gap, unchanged(7)), lines.last())
    }

    @Test fun searchesCountMatchesAcrossFilesAndMarkGroupBreaks() {
        val search = body(GREP_OUTPUT) as ToolBody.Search
        assertEquals(3, search.matches)
        assertEquals(2, search.fileCount)
        assertEquals(listOf(false, false), search.files[0].lines.map { it.gap })
        assertEquals(listOf(SearchLine(133, "const followOutput", true, false), SearchLine(222, "<FollowOutput/>", true, true)), search.files[1].lines)
        val empty = ToolCall("tool:c", "x", "search", ToolStatus.Done, body = body("""{"GrepResult":{"entries":[]}}"""))
        assertEquals("Nothing found", empty.problem())
        val capped = body("""{"GrepResult":{"entries":[],"capped":{"files_scanned":10,"files_listed":3}}}""") as ToolBody.Search
        assertEquals(10, capped.scanned)
    }

    @Test fun batchesNestTheirCallsWithStatusesScriptsAndBodies() {
        val calls = (body(BATCH_OUTPUT) as ToolBody.Calls).calls
        assertEquals(listOf("file_read" to ToolStatus.Done, "shell" to ToolStatus.Failed), calls.map { it.name to it.status })
        assertEquals(ToolBody.Text(Clip(listOf("# Caudra"), 0), false), calls[0].body)
        assertEquals("cargo fmt --check", calls[1].script)
        assertEquals("Read file · README.md", calls[0].heading())
        assertEquals("Shell command · cargo fmt --check", calls[1].heading())
        var nested = JSONObject(BATCH_OUTPUT)
        repeat(6) { nested = JSONObject().put("Batch", JSONObject().put("entries", JSONArray().put(JSONObject().put("tool", "batch").put("status", "Success").put("summary", "").put("output", nested)))) }
        var depth = 0
        var current: ToolBody? = toolBody(nested)
        while (current is ToolBody.Calls) {
            depth++
            current = current.calls.single().body
        }
        assertEquals(4, depth)
    }

    @Test fun todoPreviewsBecomeTheResultInPlace() {
        val todos = JSONArray().put(JSONObject().put("content", "Verify the output").put("status", "in_progress").put("priority", "high"))
        transcript.apply(update("pending", JSONObject().put("toolName", "todo_write").put("stage", "drafting")
            .put("preview", JSONObject().put("todos", todos).put("complete", false))))
        assertEquals(ToolBody.Todos(listOf(Todo("Verify the output", TodoState.Active, true))), call().body)
        assertEquals("Drafting", call().summary().state)
        assertTrue(call().opensByDefault())
        todos.getJSONObject(0).put("status", "completed")
        transcript.apply(update("completed", JSONObject().put("stage", JSONObject.NULL).put("output", JSONObject().put("TodoList", todos))))
        assertEquals(ToolBody.Todos(listOf(Todo("Verify the output", TodoState.Done, true))), call().body)
        assertNull(call().stage)
        assertEquals("todo_write", call().tool)
        assertEquals("task list", call().summary().target)
    }

    @Test fun updatesThatOmitFieldsKeepThemAndDeferredOutputDropsTheBody() {
        transcript.apply(update("completed", JSONObject().put("output", JSONObject("""{"Plain":{"text":"hello"}}""")).put("annotation", "1 line")))
        transcript.apply(update(title = "renamed"))
        assertEquals(ToolBody.Text(Clip(listOf("hello"), 0), false), call().body)
        assertEquals("1 line", call().annotation)
        transcript.apply(update(meta = JSONObject().put("annotation", JSONObject.NULL).put("output", JSONObject().put("deferred", true).put("bytes", 300000).put("handle", "h"))))
        assertNull(call().body)
        assertNull(call().annotation)
        assertEquals(OutputRef("c", "h", 300000), call().deferred)
        assertTrue(call().previewOnly)
    }

    @Test fun summariesFallBackToArgumentsWhenTheTitleOnlyNamesTheTool() {
        val card = JSONObject().put("label", "Read").put("verbs", JSONObject().put("plain", "Read").put("present", "Reading").put("past", "Read"))
        transcript.apply(update("completed", JSONObject().put("toolName", "file_read").put("card", card).put("outcome", "denied"), "file_read",
            JSONObject().put("filePath", "src/main.rs")))
        assertEquals("src/main.rs", call().summary().target)
        transcript.apply(update("failed"))
        assertEquals("Denied", call().summary().state)
        assertEquals(ToolTone.Failed, call().summary().tone)
        assertTrue(call().opensByDefault())
    }

    @Test fun toolHeadingsUseActionsAndKeepLiteralSearchTargets() {
        val grep = ToolCall("tool:g", "file_grep", "search", ToolStatus.Running, input = """{"pattern":"file","path":"src"}""")
        assertEquals("Searching files for file", grep.summary().headline)
        assertEquals("Searched files for file", grep.copy(status = ToolStatus.Done).summary().headline)
        assertEquals("Search files", grep.copy(input = null).summary().headline)
        assertEquals("GitHub · List issues", toolName("GitHub__list_issues"))
        assertEquals("Read file", toolName("file_read"))
        assertEquals("File greo", toolName("file_greo"))
        val call = ToolCall("tool:m", "mock_run", "other", ToolStatus.Done, tool = "mock_run")
        assertEquals("Mock run", call.summary().headline)
        assertEquals("src/a_b.kt", call.copy(title = "src/a_b.kt").summary().headline)
    }

    @Test fun unknownKindsFallBackToFieldsAndUntrustedTextCannotHideOrReorder() {
        val fields = body("""{"Future":{"name":"value\u202e","count":3,"nested":{"a":[1]}}}""") as ToolBody.Fields
        assertEquals(setOf(Field("name", "value\\u202e"), Field("count", "3"), Field("nested", """{"a":[1]}""")), fields.fields.toSet())
        val text = (body("""{"Plain":{"text":"a\u001b[31mb\r\nc"}}""") as ToolBody.Text).text
        assertEquals(listOf("a\uFFFD[31mb", "c"), text.lines)
        assertNull(body("""{"Plain":{"text":""}}"""))
    }

    @Test fun longOutputsAreBoundedAndCountWhatTheyLeaveOut() {
        val clip = clipOf((1..1000).joinToString("\n") { "$it" } + "\n")
        assertEquals(400, clip.lines.size)
        assertEquals(600, clip.hidden)
        val tail = tailOf((1..1000).joinToString("\n"))
        assertEquals("1000", tail.lines.last())
        assertEquals(600, tail.hidden)
        assertEquals(2001, clipOf("x".repeat(5000)).lines.single().length)
    }

    @Test fun mcpResultsShowTextAndStructuredFieldsWithoutActiveLinks() {
        val mcp = body("""{"Mcp":{"title":"Issue 12","blocks":[{"kind":"text","text":"Wheel capture"},{"kind":"resource_link","uri":"https://example.test/12","name":"Issue 12"}],"structured":{"number":12,"state":"open"},"is_error":true}}""") as ToolBody.Fields
        assertEquals("Issue 12", mcp.title)
        assertEquals(setOf(Field("number", "12"), Field("state", "open")), mcp.fields.toSet())
        assertEquals(listOf("Wheel capture", "", "Issue 12 · https://example.test/12"), mcp.text?.lines)
        assertTrue(mcp.failed)
    }

    @Test fun elapsedTimesReadAsSecondsThenMinutes() {
        assertEquals(listOf("<0.1s", "0.4s", "12s", "2m 5s"), listOf(0L, 400L, 12_300L, 125_000L).map(::elapsed))
    }
}
