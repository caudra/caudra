package ai.caudra.android.chat

import java.io.File
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class PassagesTest {
    @Test fun toolActionsUseCompleteInputAndResultButNotPreviews() {
        val transcript = Transcript()
        val start = JSONObject().put("sessionUpdate", "tool_call").put("toolCallId", "a")
        val update = JSONObject().put("sessionUpdate", "tool_call_update").put("toolCallId", "a")
        val input = JSONObject().put("path", "test.txt")
        transcript.apply(start.put("rawInput", input))
        fun sources() = transcript.snapshot().single().passageSources()
        val call = PassageSource("tool:a", "Tool call", input.toString())
        assertEquals(listOf(call), sources())
        transcript.apply(update.put("rawOutput", "a".repeat(9000)))
        assertEquals(listOf(call), sources())
        transcript.apply(update.put("rawOutput", "complete"))
        assertEquals(listOf(call, PassageSource("tool:a", "Tool result", "complete")), sources())
        val output = JSONObject().put("deferred", true)
        transcript.apply(update.put("_meta", JSONObject().put("caudra", JSONObject().put("output", output))))
        assertEquals(listOf(call), sources())
        transcript.apply(update.put("rawInput", "b".repeat(9000)))
        assertEquals(emptyList<PassageSource>(), sources())
    }

    @Test fun copyingMarkdownClosesOnlyTheUnfinishedBlock() {
        val code = "````kt\n```\nmore"
        val closed = "$code\n````"
        assertEquals(closed, closeOpenBlocks(code))
        assertEquals(closed, closeOpenBlocks(closed))
        assertEquals("~~~\ncode\n~~~", closeOpenBlocks("~~~\ncode\n"))
        assertEquals("$$\na\n$$", closeOpenBlocks("$$\na"))
    }

    @Test fun compilesTheSharedWebAndTerminalExamplesExactly() {
        val examples = JSONArray(File("../../caudra-ui/testdata/review.json").readText())
        for (i in 0 until examples.length()) {
            val example = examples.getJSONObject(i)
            val input = example.getJSONArray("notes")
            val notes = List(input.length()) { index ->
                val note = input.getJSONObject(index)
                val label = when (val surface = note.getString("label")) {
                    "assistant reply" -> "Reply"
                    else -> surface.replaceFirstChar { it.uppercase() }
                }
                val quote = note.getString("quote")
                PassageNote(label, quote, note.getString("comment"), 0, passageLines(quote).lastIndex.coerceAtLeast(0))
            }
            val compiled = example.getString("compiled")
            assertEquals(example.getString("name"), compiled, compileReview(notes))
            val parsed = parseReview(compiled)
            if (notes.isEmpty()) {
                assertNull(parsed)
            } else {
                assertEquals(notes.map { it.label }, requireNotNull(parsed).map { it.label })
                assertEquals(compiled, compileReview(parsed))
            }
        }
    }

    @Test fun sourceLinesDropOnlyTheFinalTerminatorAndMessageQuotesIncludeBlanks() {
        assertEquals(emptyList<String>(), passageLines(""))
        assertEquals(listOf("first", "", "  last  ", ""), passageLines("first\r\n\r\n  last  \r\n\r\n"))
        assertEquals("> first\n>\n>   last  \n>", quoteMessage("first\r\n\r\n  last  \r\n"))
    }

    @Test fun parsedRangesAreRelativeToTheQuotedLines() {
        val notes = listOf(
            PassageNote("Reply", "**First**  \r\n\r\n- second", "  Explain.\n> Here.  ", 3, 5),
            PassageNote("Tool result", "", "No output.", 0, 0),
        )
        val block = compileReview(notes)
        val parsed = requireNotNull(parseReview(block.replace("\n", "\r\n")))
        assertEquals(PassageNote("Reply", "**First**\n\n- second", "Explain.\n> Here.", 0, 2), parsed.first())
        assertEquals(notes.last(), parsed.last())
        assertEquals(block, compileReview(parsed))
    }

    @Test fun malformedOrEmbeddedReviewsRemainText() {
        val note = PassageNote("Reply", "a", "why?", 0, 0)
        val block = compileReview(listOf(note, note.copy(label = "Thinking", comment = "Check.")))
        assertEquals("Before", reviewedMessage("Before\n\n$block")?.prefix)
        assertEquals(2, reviewedMessage("Before\n\n$block")?.notes?.size)
        assertNull(reviewedMessage("```\n\n$block"))
        assertNull(reviewedMessage("Before\n$block"))
        assertNull(reviewedMessage("$block\n\nAfter"))
        listOf(
            "ordinary prose",
            "<review>missing preamble</review>",
            "Before\n$block",
            "$block\nAfter",
            "```\n$block\n```",
            block.replace("thinking", "unknown"),
            block.replace("Check.", "\u0085"),
            block.replace("Check.", "> quote only"),
            block.replace("</note>\n\n", ""),
            block.replace("</note>\n\n", "</note>\n"),
            block.replace("</note>\n</review>", "</review>"),
            "$block\n$block",
        ).forEach { assertNull(it, parseReview(it)) }
    }
}
