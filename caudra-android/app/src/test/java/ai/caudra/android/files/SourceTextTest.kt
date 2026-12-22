package ai.caudra.android.files

import androidx.compose.ui.text.TextRange
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class SourceTextTest {
    @Test fun reversedSelectionEndingAtTheNextLineStartExcludesThatLine() {
        val lines = SourceLines("one\r\ntwo\nthree\n")
        val range = lines.range(TextRange(9, 1))
        assertEquals(1..2, range)
        assertEquals(TextRange(0, 9), lines.offsets(range))
        assertEquals("src/a.kt:1-2", range.reference("src/a.kt"))
        assertEquals("src/a.kt:4", lines.range(TextRange(lines.text.length)).reference("src/a.kt"))
        assertEquals(1..1, SourceLines("").range(TextRange.Zero))
    }

    @Test fun draftContainsOnlyTheSelectedLogicalLinesEvenWhenTheBufferIsDirty() {
        val lines = SourceLines("private\n    val a = 1\n    val b = 2\nprivate")
        val range = lines.range(TextRange(13, 30))
        val prompt = lines.prompt("a.kt", range, "Combine these values.", dirty = true)
        assertTrue(prompt.contains("Combine these values."))
        assertTrue(prompt.contains("a.kt:2-3"))
        assertTrue(prompt.contains("unsaved"))
        assertTrue(prompt.endsWith("        val a = 1\n        val b = 2"))
        assertFalse(prompt.contains("private"))
        assertTrue(lines.prompt("a.kt", range, null, false).startsWith("Explain"))
    }

    @Test fun literalMatchesAreCaseInsensitiveAndNavigablePastTheHighlightBudget() {
        assertArrayEquals(intArrayOf(1, 5), matchOffsets("A.B a.b", ".b"))
        assertEquals(300, matchOffsets("aa".repeat(300), "aa").size)
        assertTrue(matchOffsets("lines", "").isEmpty())
    }

    @Test fun tokenColorsDoNotChangeSourceTextOrInterpretCommentMarkersInsideStrings() {
        val source = "val url = \"https://example.org\" // note\n"
        val day = highlightSource("a.kt", source, false)
        val night = highlightSource("a.kt", source, true)
        assertEquals(source, day.text)
        assertEquals(listOf("val", "\"https://example.org\"", "// note\n"), day.spanStyles.map { source.substring(it.start, it.end) })
        assertNotEquals(day.spanStyles, night.spanStyles)
        assertTrue(highlightSource("file.txt", source, true).spanStyles.isEmpty())
        assertTrue(highlightSource("script.py", "# comment\nreturn 42", false).spanStyles.size == 3)
    }
}
