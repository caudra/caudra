package ai.caudra.android.chat

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class TextTest {
    @Test fun diffsListRemovalsBeforeAdditionsAndWholeFilesAsAdded() {
        val diff = lineDiff("a\nb\nc\n", "a\nx\nc\n").lines.toList()
        assertEquals(listOf(Change.Same, Change.Removed, Change.Added, Change.Same), diff.map { it.change })
        val created = lineDiff("", "one\ntwo")
        assertEquals(2, created.total)
        assertTrue(created.lines.all { it.change == Change.Added })
    }

    @Test fun clippingCountsWhatItHides() {
        val long = (1..SHOWN_LINES + 3).joinToString("\n")
        val clipped = clipText(long)
        assertEquals(3, clipped.hidden)
        assertFalse(clipped.uncut)
        assertTrue(clipText("short").uncut)
    }

    @Test fun invisibleAndControlCharactersAreUnsafe() {
        assertTrue(safeText("café ✓"))
        assertFalse(safeText("a\u200db"))
        assertFalse(safeText("a\u00adb"))
        assertFalse(safeText("tab\there"))
        assertTrue(safeBlock("tab\there\nnext"))
        assertFalse(safeBlock("carriage\rreturn"))
        assertFalse(safePreview(JSONObject().put("k", JSONArray().put("\u2066"))))
        assertFalse(safePreview(9_007_199_254_740_993L))
        assertTrue(safePreview(1.5))
    }

    @Test fun jsonReadsAndWritesAsTheBrowserDoes() {
        assertTrue(strictJson("""{"kind":"known","symbolic_paths":["/a"]}"""))
        assertFalse(strictJson("{kind: known}"))
        assertFalse(strictJson("""["a",]"""))
        assertEquals("[\n  \"a/b\",\n  {\n    \"k\": null\n  }\n]", jsStringify(JSONArray().put("a/b").put(JSONObject().put("k", JSONObject.NULL))))
        assertEquals("\"\\u0001\\n\"", jsQuote("\u0001\n"))
    }

    @Test fun repliesSplitIntoProseHeadingsAndCode() {
        val parsed = blocks("# Title\nSome `code` and **bold**\n```kotlin\nval x = 1\n```\nafter\n```\nopen")
        assertEquals(
            listOf(
                Block.Heading("Title"),
                Block.Prose("Some `code` and **bold**"),
                Block.Code("kotlin", "val x = 1"),
                Block.Prose("after"),
                Block.Code("", "open"),
            ),
            parsed,
        )
        assertEquals(
            listOf(Span("Some ", Style.Plain), Span("code", Style.Code), Span(" and ", Style.Plain), Span("bold", Style.Bold), Span(" **", Style.Plain)),
            spans("Some `code` and **bold** **"),
        )
    }
}
