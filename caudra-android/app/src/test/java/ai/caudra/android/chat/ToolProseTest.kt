package ai.caudra.android.chat

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

private const val RUST = "fn main() {\n    println!(\"```\");\n}"
private const val REPORT = "Found **two** call sites."
private const val SHELL_LOG = "running 2 tests\n```\ntest ok\n"
private const val ANSWER = "**Done**: see `src/a.rs`"
private const val ANSWER_PREVIEW = "Done: see src/a.rs"
private const val UNTRUSTED_HTML = "<script>alert(1)</script>\n\n<img src=x onerror=alert(2)>"
private const val MCP_JSON = """{"number": 12, "state": "open"}"""
private const val LONG_LINE_CHARS = 5000
private const val PROSE_PAGES = 4
private const val EXTRA_LINES = 1000

private fun markdown(text: String) = JSONObject().put("Markdown", JSONObject().put("text", text))

private fun prose(body: ToolBody?): String {
    val text = body as ToolBody.Text
    assertTrue(text.prose)
    return text.text.text
}

private fun card(kind: String, result: JSONObject?, reports: List<String> = emptyList()) = JSONObject()
    .put("kind", kind).put("task_id", "t-$kind").put("label", "Task $kind").put("state", "succeeded")
    .put("result", result ?: JSONObject.NULL).put("reports", JSONArray(reports))

private fun tasks(vararg cards: JSONObject) = (toolBody(JSONObject().put("Tasks", JSONArray(cards.toList()))) as ToolBody.Tasks).items

private fun mcp(vararg blocks: JSONObject) =
    toolBody(JSONObject().put("Mcp", JSONObject().put("blocks", JSONArray(blocks.toList())))) as ToolBody.Fields

private fun block(kind: String, text: String) = JSONObject().put("kind", kind).put("text", text)

class ToolProseTest {
    @Test fun taskAnswersRenderAsMarkdownWithExactFencesAndWholeLines() {
        val long = "x".repeat(LONG_LINE_CHARS)
        val text = prose(toolBody(markdown("## Findings\n\n$long\n\n````rust\n$RUST\n````\n")))
        val blocks = parseMarkdown(text)
        assertEquals(Block.Heading(listOf(Span("Findings")), 2), blocks[0])
        assertEquals(Block.Paragraph(listOf(Span(long))), blocks[1])
        assertEquals(Block.Code("rust", RUST), blocks[2])
    }

    @Test fun nestedBatchAnswersStayMarkdown() {
        val entry = JSONObject().put("tool", "task").put("status", "Success").put("summary", "").put("output", markdown(ANSWER))
        val batch = JSONObject().put("Batch", JSONObject().put("entries", JSONArray().put(entry)).put("text", ""))
        assertEquals(ANSWER, prose((toolBody(batch) as ToolBody.Calls).calls.single().body))
    }

    @Test fun taskControlResultsKeepNarrativeLogsAndDataApart() {
        val (agent, shell, structured) = tasks(
            card("agent", JSONObject().put("output", ANSWER).put("success", true), listOf(REPORT)),
            card("shell", JSONObject().put("output", SHELL_LOG).put("is_error", false)),
            card("agent", JSONObject().put("output", JSONObject().put("answer", 42))),
        )
        val preview = requireNotNull(agent.preview)
        assertEquals(ANSWER_PREVIEW, preview.joinToString("") { it.text })
        assertEquals(Marks.Bold, preview.first().marks)
        assertEquals(Marks.Code, preview.last().marks)
        assertEquals(ANSWER, agent.result?.text)
        assertEquals(listOf(REPORT), agent.reports.map { it.text })
        assertEquals(listOf(Block.Code("", SHELL_LOG.removeSuffix("\n"))), parseMarkdown(shell.result!!.text))
        val data = parseMarkdown(structured.result!!.text).single() as Block.Code
        assertEquals(JSON_LANGUAGE, data.language)
        assertEquals(42, JSONObject(data.text).getInt("answer"))
    }

    @Test fun failedAndRunningTasksShowTheErrorOrNothing() {
        val (failed, running) = tasks(card("agent", JSONObject().put("error", "boom").put("output", JSONObject.NULL)), card("agent", null))
        assertEquals("boom", failed.result?.text)
        assertNull(running.result)
        assertNull(running.preview)
    }

    @Test fun instructionsAndMemoryNotesBecomeTitledMarkdownSections() {
        val instructions = JSONObject().put("Instructions", JSONObject().put("blocks", JSONArray().put(JSONObject().put("path", "AGENTS.md").put("content", "# Rules\n- Test"))))
        assertEquals(listOf("AGENTS.md" to "# Rules\n- Test"), (toolBody(instructions) as ToolBody.Sections).sections.map { it.title to it.text.text })
        val note = JSONObject().put("name", "release.md").put("body", REPORT)
        val memory = JSONObject().put("Memory", JSONObject().put("kind", "notes").put("notes", JSONArray().put(note)))
        assertEquals(listOf("release.md" to REPORT), (toolBody(memory) as ToolBody.Sections).sections.map { it.title to it.text.text })
    }

    @Test fun mcpTextIsMarkdownJsonIsCodeAndLinksStayPlain() {
        assertTrue(mcp(block("text", REPORT)).prose)
        assertEquals(listOf(Block.Code(JSON_LANGUAGE, MCP_JSON)), parseMarkdown(mcp(block("text", MCP_JSON)).text!!.text))
        val linked = mcp(block("text", REPORT), JSONObject().put("kind", "resource_link").put("uri", "https://example.test/12"))
        assertFalse(linked.prose)
    }

    @Test fun skillBodiesAreMarkdownUnderTheirLocation() {
        val skill = toolBody(JSONObject().put("Skill", JSONObject().put("location", "builtin:test").put("body", REPORT))) as ToolBody.Fields
        assertEquals("builtin:test", skill.title)
        assertTrue(skill.prose)
        assertEquals(REPORT, skill.text?.text)
    }

    @Test fun untrustedHtmlStaysInertText() {
        val blocks = parseMarkdown(prose(toolBody(markdown(UNTRUSTED_HTML))))
        assertTrue(blocks.all { it is Block.Paragraph })
        assertEquals(UNTRUSTED_HTML, blocks.joinToString("\n\n") { (it as Block.Paragraph).spans.joinToString("") { span -> span.text } })
    }

    @Test fun longProseIsBoundedAndCountsWhatItLeavesOut() {
        val shownLines = PROSE_PAGES * SHOWN_LINES
        val lines = proseOf((1..shownLines + EXTRA_LINES).joinToString("\n"))
        assertEquals(shownLines, lines.lines.size)
        assertEquals(EXTRA_LINES, lines.hidden)
        val chars = proseOf("y".repeat(PROSE_PAGES * SHOWN_CHARS + 1))
        assertEquals(PROSE_PAGES * SHOWN_CHARS, chars.text.length)
        assertEquals(1, chars.hidden)
    }

    @Test fun fencesOutgrowTheBackticksTheyHold() {
        val fenced = codeFence("", SHELL_LOG)
        assertTrue(fenced.startsWith("````\n"))
        assertEquals(listOf(Block.Code("", SHELL_LOG.removeSuffix("\n"))), parseMarkdown(fenced))
    }
}
