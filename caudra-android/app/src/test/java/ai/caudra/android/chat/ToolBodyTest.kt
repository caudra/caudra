package ai.caudra.android.chat

import ai.caudra.android.files.sha256
import java.io.File
import okhttp3.Protocol
import okhttp3.Request
import okhttp3.Response
import okhttp3.ResponseBody.Companion.toResponseBody
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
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

    private fun output(name: String) = JSONObject(File("../../caudra-serve/web/src/chat/fixtures/structured/$name.json").readText()).getJSONObject("output")

    @Test fun storedImagesOpenEvenWhenTheToolNormallyCollapses() {
        val hash = "a3".repeat(32)
        val output = JSONObject("""{"Image":{"text":"chart.png\n1100 × 580","source":{"type":"media","media_type":"image/png","sha256":"$hash","bytes":9328}}}""")
        transcript.apply(update("completed", JSONObject().put("toolName", "view_image").put("card", JSONObject().put("collapsed", true)).put("output", output)))
        val media = call().body as ToolBody.Media
        assertTrue(call().opensByDefault())
        assertEquals("chart.png 1100 × 580", media.caption)
        val stored = media.image as ToolImage.Stored
        assertEquals(ToolImage.Stored(hash, 9328), stored)
        assertEquals("/api/n/self/media/$hash?in_session=abc", stored.path(SELF_NODE, "abc"))
        assertEquals("/api/n/build%20host/media/$hash?in_session=a%26b&session=a%26b", stored.path("build host", "a&b"))
    }

    @Test fun aSavedImageNeverSubstitutesCurrentContentsForAnInvalidSnapshot() {
        val hash = "ab".repeat(32)
        fun saved(path: String, extra: String = "") = (body("""{"SavedImage":{"path":"$path"$extra}}""") as ToolBody.Media).image
        assertEquals(ToolImage.File("a.png"), saved("a.png"))
        assertEquals(ToolImage.File("a%20b.png"), saved("a%20b.png"))
        assertNull(saved("https://example.org/a.png"))
        assertNull(saved("a.svg"))
        assertEquals(ToolImage.Stored(hash, 42), saved("a.png", ""","media":{"sha256":"$hash","bytes":42}"""))
        assertNull(saved("a.png", ""","media":{"sha256":"../file","bytes":42}"""))
        assertNull(saved("a.png", ""","media":{"sha256":"$hash","bytes":${MAX_IMAGE_BYTES + 1}}"""))
        assertNull(saved("a.png", ""","media":null"""))
    }

    @Test fun onlyAnImmediateMatchingStoredEchoIsHiddenOnReplay() {
        val hash = "ab".repeat(32)
        val output = JSONObject("""{"Image":{"text":"[image: my chart.png 51KB 1100x580]","source":{"type":"media","media_type":"image/png","sha256":"$hash","bytes":42}}}""")
        val result = update("completed", JSONObject().put("toolName", "view_image").put("output", output))
        fun chunk(id: String, size: Int) = JSONObject("""{"sessionUpdate":"user_message_chunk","messageId":"$id","content":{"type":"image","data":"","mimeType":"image/png","_meta":{"caudra":{"media":{"sha256":"$hash","bytes":$size}}}}}""")
        transcript.apply(result)
        transcript.apply(chunk("echo", 42))
        assertEquals("my chart.png · 1100 × 580 · 51KB", (call().body as ToolBody.Media).caption)
        transcript.apply(chunk("separate", 42))
        transcript.apply(result)
        transcript.apply(chunk("different", 43))
        assertEquals(listOf("Image", "Image"), transcript.snapshot().filterIsInstance<Message>().map { it.text })
    }

    @Test fun nestedAndUnstructuredImagesOnlyAcceptInlineRasterData() {
        val output = """{"Image":{"source":{"type":"base64","media_type":"image/jpeg","data":"YQ=="}}}"""
        val calls = body("""{"Batch":{"entries":[{"tool":"view_image","status":"Success","output":$output}]}}""") as ToolBody.Calls
        val media = calls.calls.single().body as ToolBody.Media
        assertTrue(ToolCall("tool:b", "batch", "other", ToolStatus.Done, body = calls).opensByDefault())
        assertEquals("YQ==", (media.image as ToolImage.Inline).data)
        val blocks = JSONArray("""[{"type":"content","content":{"type":"image","mimeType":"image/png","data":"Yg=="}}]""")
        assertEquals("Yg==", ((contentBody(blocks) as ToolBody.Media).image as ToolImage.Inline).data)
        assertNull((body(output.replace("image/jpeg", "image/svg+xml")) as ToolBody.Media).image)
        assertNull((body(output.replace("base64", "url")) as ToolBody.Media).image)
    }

    @Test fun aDeferredOutputOffersWhatWasBlockedInItOnce() {
        val by = """"by":{"space":{"id":"spc_1","name":"Release"}}"""
        val deferred = output("deferred-refused")
        val listed = deferred.getJSONArray("refusals")
            .put(JSONObject("""{"path":[3],"refusal":{"refusal":"later",$by}}"""))
            .put(JSONObject("""{"path":[],"refusal":{"refusal":"blocked","part":"tool","item":"batch",$by}}"""))
            .put(JSONObject("""{"path":[4],"refusal":{"refusal":"blocked","part":"tool","item":"shell",$by}}"""))
        val shell = listed.getJSONObject(0).getJSONObject("refusal")
        listed.put(JSONObject().put("path", JSONArray("[5]")).put("refusal", JSONObject(shell.toString()).put("reads", true)))
        transcript.apply(update("completed", JSONObject().put("output", deferred)))
        assertEquals(7, listed.length())
        val blocks = call().refusals
        assertEquals(listOf("shell" to true, "sheet:set" to false, "batch" to false, "shell" to false), blocks.map { it.item to it.reads })
        assertEquals("spc_1", blocks.last().space)
        assertTrue(call().opensByDefault())
    }

    @Test fun aNestedCallKeepsItsRefusal() {
        val entry = JSONObject().put("tool", "shell").put("status", "Error").put("output", output("refused"))
        val batch = JSONObject().put("Batch", JSONObject().put("entries", JSONArray().put(entry)))
        val batched = (toolBody(batch) as ToolBody.Calls).calls.single()
        assertEquals("shell", batched.refusal?.item)
        assertEquals("The space \"General\" blocks the tool shell", (batched.body as ToolBody.Text).text.text)

        val code = output("code-refused")
        val called = (toolBody(code) as ToolBody.Snippet).calls.single()
        assertEquals("sheet:set", called.refusal?.item)
        assertEquals("The space \"General\" blocks the tool sheet:set", called.error)
        val live = JSONObject().put("type", "code_progress").put("index", 0).put("call", code.getJSONObject("Code").getJSONArray("calls").getJSONObject(0))
        assertEquals(called, (null.progress(live, emptyList()) as ToolBody.Snippet).calls.single())
    }

    @Test fun storedBytesMustMatchTheTranscriptHashNotTheResponseHeader() {
        val bytes = "snapshot".encodeToByteArray()
        val hash = sha256(bytes)
        fun response() = Response.Builder().request(Request.Builder().url("https://example.org/").build())
            .protocol(Protocol.HTTP_1_1).code(200).message("OK").header("x-caudra-content-hash", hash).body(bytes.toResponseBody()).build()
        assertArrayEquals(bytes, imageBytes(response(), hash))
        assertThrows(IllegalArgumentException::class.java) { imageBytes(response(), sha256("other".encodeToByteArray())) }
    }

    @Test fun shellResultKeepsStreamsApartAndReportsItsExitOnlyInExecutionDetails() {
        transcript.apply(update("in_progress", JSONObject().put("toolName", "shell").put("card", JSONObject(SHELL_CARD)), "cargo test",
            JSONObject().put("command", "cargo test\n  --lib")))
        assertEquals("Running", call().summary().verb)
        assertEquals(ToolTone.Running, call().summary().tone)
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
        assertEquals(ToolSummary("Ran", "cargo test", "Command failed", ToolTone.Warning, null, null), summary)
        assertEquals("Command failed", summary.detail)
        assertEquals(listOf(
            Field("Status", "Command failed"), Field("Duration", "8.1s"), Field("Exit code", "101"),
            Field("Working directory", "crates/web"), Field("Timeout", "2m 0s"), Field("Filtering", "75% smaller"),
            Field("Result", "2 lines · ~40 tokens"),
        ), call.executionDetails().single().fields)
        assertTrue(call.expandable)
        assertFalse(call.opensByDefault())
        assertEquals("test result: FAILED", call.output)
    }

    @Test fun aMemoryReadRestsFolded() {
        transcript.apply(update("completed", JSONObject().put("toolName", "memory").put("output", output("memory-note"))))
        assertTrue(call().expandable)
        assertFalse(call().opensByDefault())
    }

    @Test fun commandFragmentsAccumulatePerCallUntilTheOriginalArrives() {
        fun fragment(id: String, text: String?) {
            val preview = JSONObject().put("body", text ?: JSONObject.NULL)
            val meta = JSONObject().put("toolName", "shell").put("card", JSONObject(SHELL_CARD)).put("preview", preview)
            transcript.apply(update(meta = meta, title = text).put("toolCallId", id))
        }
        fragment("c", "printf ")
        fragment("d", "echo ")
        fragment("c", "'%s'")
        fragment("c", null)
        fragment("c", " ")
        fragment("d", "ok")
        fragment("c", "hello")
        val calls = transcript.snapshot().filterIsInstance<ToolCall>()
        assertEquals(listOf("printf '%s' hello", "echo ok"), calls.map { it.script })
        assertEquals("printf '%s' hello", calls.first().summary().target)
        assertTrue(calls.all { it.scriptPreview })
        transcript.apply(update("in_progress", input = JSONObject().put("command", "printf '%s' hello!")))
        fragment("c", "late")
        val started = transcript.snapshot().first() as ToolCall
        assertEquals("printf '%s' hello!", started.script)
        assertFalse(started.scriptPreview)
    }

    @Test fun retryStartsANewBoundedCommandPreviewInTheSameRow() {
        val meta = JSONObject().put("toolName", "shell").put("card", JSONObject(SHELL_CARD))
        fun preview(text: String) = update("pending", meta.put("preview", JSONObject().put("body", text)))
        transcript.apply(preview("x".repeat(MAX_SCRIPT_CHARS)))
        transcript.apply(preview("more"))
        transcript.apply(preview("extra"))
        assertEquals("x".repeat(MAX_SCRIPT_CHARS) + "…", call().script)
        transcript.apply(update("failed", JSONObject().put("outcome", "cancelled")))
        transcript.apply(preview("echo ").put("sessionUpdate", "tool_call"))
        transcript.apply(preview("ready"))
        assertEquals("echo ready", call().script)
        assertNull(call().outcome)
    }

    @Test fun aDraftIsReplacedByTheOriginalCommandAndCutStreamsAreMarked() {
        val meta = JSONObject().put("toolName", "shell").put("card", JSONObject(SHELL_CARD))
        transcript.apply(update("pending", meta.put("preview", JSONObject().put("body", "echo \"name")), "shell"))
        assertTrue(call().scriptPreview)
        assertFalse(call().opensByDefault())
        val source = "echo \"name\""
        transcript.apply(update("in_progress", input = JSONObject().put("command", source)))
        assertFalse(call().scriptPreview)
        val output = JSONObject("""{"Shell":{"stdout":"ü","stdout_utf8_bytes":99,"stdout_capture_truncated":true,"exit_code":0,"duration_ms":410}}""")
        transcript.apply(update("completed", JSONObject().put("output", output)))
        assertEquals(source, call().script)
        assertNull(call().summary().detail)
        assertTrue(Field("Duration", "0.4s") in call().executionDetails().single().fields)
        assertEquals(listOf("stdout truncated: kept the last 2 bytes of 99 bytes"), (call().body as ToolBody.Shell).cuts)
        transcript.apply(update(input = JSONObject().put("command", "x".repeat(MAX_SCRIPT_CHARS + 1))))
        assertTrue(call().scriptPreview)
    }

    @Test fun executionDetailsFollowNestedBatchAndCodeCallsWithoutMixingTheirTimes() {
        val code = """{"Code":{"duration_ms":1500,"outcome":{"status":"timed_out","after_secs":2},"calls":[{"server":"data","tool":"read","status":"success","duration_ms":30}]}}"""
        val batch = JSONObject("""{"Batch":{"entries":[{"tool":"shell","status":"Error","summary":"test","output":$SHELL_OUTPUT},{"tool":"code","status":"Error","output":$code}]}}""")
        val call = ToolCall("c", "batch", "other", ToolStatus.Done, body = toolBody(batch), durationMs = 9000)
        val sections = call.executionDetails()
        assertEquals(listOf("9.0s", "8.1s", "1.5s", "<0.1s"), sections.map { row -> row.fields.single { it.label == "Duration" }.value })
        assertEquals("1 · Shell command · test", sections[1].title)
        assertEquals("2.1 · Data.read", sections[3].title)
        assertEquals(listOf(Field("Status", "Timed out"), Field("Duration", "1.5s"), Field("Timeout", "2s")), sections[2].fields)
    }

    @Test fun timeoutStatusDoesNotRequireTimingDataOrRepeatInTheOutput() {
        val snippet = body("""{"Code":{"outcome":{"status":"timed_out"}}}""") as ToolBody.Snippet
        val call = ToolCall("c", "code", "other", ToolStatus.Failed, body = snippet)
        assertEquals("Timed out", call.summary().detail)
        assertNull(snippet.ending)
        assertEquals(listOf(Field("Status", "Timed out")), call.executionDetails().single().fields)
        val shell = body(SHELL_OUTPUT) as ToolBody.Shell
        assertEquals("Stopped by signal", shell.copy(signal = 9).problem())
        assertEquals("Timed out", shell.copy(signal = 9, timedOut = true).problem())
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
        assertEquals("Not applied", failed.body.problem())
        assertFalse(failed.opensByDefault())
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
        assertEquals("Nothing found", empty.body.problem())
        val capped = body("""{"GrepResult":{"entries":[],"capped":{"files_scanned":10,"files_listed":3}}}""") as ToolBody.Search
        assertEquals(10, capped.scanned)
    }

    @Test fun batchesNestTheirCallsWithStatusesScriptsAndBodies() {
        val calls = (body(BATCH_OUTPUT) as ToolBody.Calls).calls
        assertEquals(listOf("file_read" to ToolTone.Done, "shell" to ToolTone.Failed), calls.map { it.name to it.tone })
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

    @Test fun queuedApprovalRunningAndCancelledCallsHaveSeparateStates() {
        transcript.apply(update("pending"))
        assertEquals(ToolTone.Queued, call().summary().tone)
        transcript.apply(update("in_progress", JSONObject().put("stage", "awaitingApproval")))
        assertEquals(ToolTone.Approval, call().summary().tone)
        transcript.apply(update("in_progress", JSONObject().put("stage", JSONObject.NULL)))
        assertEquals(ToolTone.Running, call().summary().tone)
        transcript.apply(update("failed", JSONObject().put("outcome", "cancelled")))
        assertEquals(ToolTone.Cancelled, call().summary().tone)
        assertEquals("Cancelled", call().summary().state)
    }

    @Test fun sparseBatchProgressKeepsNestedToolIdentityAndSettledWarnings() {
        transcript.apply(update("in_progress", JSONObject().put("toolName", "batch")))
        fun progress(index: Int, name: String, status: String, id: String = "c", output: String? = null) {
            val entry = JSONObject().put("tool", name).put("status", status).put("output", output?.let(::JSONObject))
            transcript.event(JSONObject().put("event", JSONObject().put("id", id).put("type", "batch_progress").put("index", index).put("entry", entry)))
        }
        fun calls() = (call().body as ToolBody.Calls).calls
        progress(2, "shell", "AwaitingApproval")
        progress(0, "batch", "Running")
        progress(0, "file_glob", "Pending", "c:0")
        assertEquals(listOf(0, 2), calls().map { it.index })
        assertEquals(listOf(ToolTone.Running, ToolTone.Approval), calls().map { it.tone })
        assertEquals(ToolTone.Queued, (calls().first().body as ToolBody.Calls).calls.single().tone)
        progress(2, "shell", "Success", output = SHELL_OUTPUT)
        progress(2, "shell", "Running")
        assertEquals(ToolTone.Warning, calls().last().tone)
        transcript.apply(update("completed", JSONObject().put("output", JSONObject(BATCH_OUTPUT))))
        assertFalse(call().opensByDefault())
        assertEquals(ToolTone.Warning, call().summary().tone)
        assertEquals("1 failed", call().summary().state)
        progress(2, "shell", "Running")
        assertEquals(listOf("file_read", "shell"), calls().map { it.name })
    }

    @Test fun todoPreviewsBecomeTheResultInPlace() {
        val todos = JSONArray().put(JSONObject().put("content", "Verify the output").put("status", "in_progress").put("priority", "high"))
        transcript.apply(update("pending", JSONObject().put("toolName", "todo_write").put("stage", "drafting")
            .put("preview", JSONObject().put("todos", todos).put("complete", false))))
        assertEquals(ToolBody.Todos(listOf(Todo("Verify the output", TodoState.Active, true))), call().body)
        assertEquals("Drafting", call().summary().state)
        assertFalse(call().opensByDefault())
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
        assertFalse(call().opensByDefault())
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
