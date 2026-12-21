package ai.caudra.android.chat

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

private const val VIEWPORT = 1000
private const val MARGIN = 50
private const val PIXEL = 0.5f

class ConversationSearchTest {
    private val prompt = Message("user:1", Role.User, "One needle, two needles")
    private val thought = Message("thought:2", Role.Thought, "Looking")
    private val reply = Message("agent:2", Role.Agent, "Found the NEEDLE")

    @Test fun wrapsInBothDirectionsAndCountsEachEntryOnce() {
        val rows = listOf(prompt, thought, reply)
        val first = findInConversation(rows, "  Needle ", null)!!
        assertEquals(prompt.key, first.key)
        assertEquals(1, first.position)
        assertEquals(2, first.count)
        assertEquals(reply.key, first.next)
        assertEquals(reply.key, first.previous)
        val last = findInConversation(rows, "needle", first.previous)!!
        assertEquals(2, last.position)
        assertEquals("NEEDLE", last.match)
        assertEquals(prompt.key, last.next)
        assertNull(findInConversation(rows, "   ", null))
        assertNull(findInConversation(rows, reply.key, null))
    }

    @Test fun keepsTheSelectionWhenEarlierRowsStartMatchingAndFallsBackOnReplacement() {
        val changed = thought.copy(text = "A needle")
        val rows = listOf(prompt, changed, reply, Message("user:3", Role.User, "Another needle"))
        val kept = findInConversation(rows, "needle", reply.key)!!
        assertEquals(3, kept.position)
        assertEquals(changed.key, kept.previous)
        assertEquals(rows.last().key, kept.next)
        val replaced = listOf(changed, reply.copy(text = "Try again"))
        val fallback = findInConversation(replaced, "needle", kept.key)!!
        assertEquals(changed.key, fallback.key)
        assertEquals(changed.key, fallback.next)
        assertEquals(changed.key, fallback.previous)
        assertEquals("Thinking", fallback.label)
    }

    @Test fun findsTextAcrossChunksAndDropsAReplacedToolResult() {
        val transcript = Transcript()
        fun result(text: String) = JSONObject().put("sessionUpdate", "tool_call_update")
            .put("toolCallId", "c").put("title", "Build app").put("rawOutput", text)
        transcript.apply(result("Build app\nfailed"))
        transcript.apply(chunk("agent_message_chunk", "It fai", "a"))
        val title = findInConversation(transcript.snapshot(), "build", null)!!
        assertEquals(1, title.count)
        assertEquals("Tool", title.label)
        val initial = findInConversation(transcript.snapshot(), "failed", null)!!
        assertEquals("tool:c", initial.key)
        assertEquals("Tool output", initial.label)
        assertEquals("Build app ", initial.before)
        transcript.apply(chunk("agent_message_chunk", "led", "a"))
        assertEquals(2, findInConversation(transcript.snapshot(), "failed", initial.key)!!.count)
        transcript.apply(result("passed"))
        val updated = findInConversation(transcript.snapshot(), "failed", initial.key)!!
        assertEquals("agent:a", updated.key)
        assertEquals(1, updated.count)
    }

    @Test fun searchesTheWholeMessageButOnlyReturnsTheContextOfTheLiteralMatch() {
        val padding = "x".repeat(100_000)
        val long = reply.copy(text = "$padding[a-z]+$padding")
        val found = findInConversation(listOf(long), "[a-z]+", null)!!
        assertTrue(found.before.startsWith("…"))
        assertTrue(found.after.endsWith("…"))
        assertTrue(found.before.length + found.after.length < 100)
        assertEquals("[a-z]+", found.match)
    }

    @Test fun highlightsEveryCaseInsensitiveOccurrenceWithoutOverlap() {
        assertEquals(listOf(0..1, 3..4), matchRanges("Aa aA", "aa"))
        assertEquals(listOf(0..1, 2..3), matchRanges("aaaa", "aa"))
        assertEquals(emptyList<IntRange>(), matchRanges("text", ""))
        assertEquals(MAX_HIGHLIGHTS, matchRanges("x".repeat(MAX_HIGHLIGHTS * 2), "x").size)
    }

    @Test fun findExpandsMarkdownPagesOnlyAsFarAsTheMatch() {
        val line = "filler\n"
        val text = line.repeat(SHOWN_LINES * 2) + "needle\n" + line.repeat(SHOWN_LINES)
        assertEquals(3, pagesShowing(text, 1, "NEEDLE"))
        assertEquals(1, pagesShowing(text, 1, "absent"))
        assertEquals(1, pagesShowing(line.repeat(SHOWN_LINES * 10) + "needle", 1, "needle"))
    }

    @Test fun aRowThatFitsMovesOnlyAsFarAsNeededToShowAllOfIt() {
        assertEquals(0f, revealDelta(100, 200, null, VIEWPORT, MARGIN))
        assertEquals((MARGIN + 50).toFloat(), revealDelta(-50, 200, 10f..30f, VIEWPORT, MARGIN))
        assertEquals((VIEWPORT - MARGIN - 1100).toFloat(), revealDelta(900, 200, null, VIEWPORT, MARGIN))
    }

    @Test fun aLongRowPutsAnOffscreenMatchOnTheReadingLine() {
        val delta = revealDelta(-3000, 5000, 2500f..2540f, VIEWPORT, MARGIN)
        assertEquals(VIEWPORT * READING_LINE, -3000 + delta + 2500f, PIXEL)
        assertEquals(0f, revealDelta(-2000, 5000, 2100f..2140f, VIEWPORT, MARGIN))
    }

    @Test fun aLongRowNeverLeavesAGapAboveItsTopOrBelowItsBottom() {
        assertEquals((MARGIN + 2000).toFloat(), revealDelta(-2000, 5000, 20f..60f, VIEWPORT, MARGIN))
        assertEquals((MARGIN + 2000).toFloat(), revealDelta(-2000, 5000, null, VIEWPORT, MARGIN))
        val bottom = revealDelta(0, 5000, 4980f..5000f, VIEWPORT, MARGIN)
        assertEquals((VIEWPORT - MARGIN).toFloat(), bottom + 5000)
    }

    @Test fun clippingKeepsSupplementaryCharactersIntact() {
        val pair = "\uD840\uDC00"
        val padding = pair.repeat(100)
        val row = prompt.copy(text = "${padding}xmatchx$padding")
        val hit = findInConversation(listOf(row), "match", null)!!
        assertEquals("…x", hit.before.replace(pair, ""))
        assertEquals("x…", hit.after.replace(pair, ""))
    }
}
