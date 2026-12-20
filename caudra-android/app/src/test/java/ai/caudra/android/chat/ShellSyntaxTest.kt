package ai.caudra.android.chat

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class ShellSyntaxTest {
    private fun tokens(text: String, dark: Boolean = false, output: Boolean = false) = highlightShell(text, dark, output).let { styled ->
        assertEquals(text, styled.text)
        styled.spanStyles.associate { text.substring(it.start, it.end) to it.item.color }
    }

    @Test fun assignmentsOptionsPipelinesAndQuotedExpansionsKeepTheSourceIntact() {
        val text = "MODE='test' grep -n --color=auto \"\$HOME/\$(basename \"\$dir\")\" | head -n 10 2>&1 # results"
        val colors = tokens(text)
        assertEquals(colors["grep"], colors["head"])
        assertEquals(colors["head"], colors["basename"])
        assertEquals(colors["MODE"], colors["\$dir"])
        assertEquals(colors["--color"], colors["-n"])
        assertEquals(colors["|"], colors["2>&"])
        assertEquals(6, listOf("grep", "-n", "'test'", "# results", "\$HOME", "|").map { colors.getValue(it) }.distinct().size)
        assertNotEquals(colors.getValue("grep"), tokens(text, dark = true).getValue("grep"))
    }

    @Test fun shellHeredocsAreCommandsAndOtherBodiesStayLiteral() {
        val text = "sh <<'SH'\nprintf 'ok'\nSH\ncat <<-EOF\n\t# literal \$HOME\n\tEOF\necho a#b"
        val colors = tokens(text)
        assertEquals(colors.getValue("sh"), colors.getValue("printf"))
        assertEquals(colors.getValue("echo"), colors.getValue("cat"))
        assertEquals(colors.getValue("'ok'"), colors.getValue("\t# literal \$HOME\n"))
        assertTrue("#b" !in colors)
    }

    @Test fun incompleteAndDeeplyNestedCommandsStayBounded() {
        val text = "if [ \"\${name}\" ]; then echo \"\$(printf '你好')\"; fi"
        for (end in text.indices) tokens(text.take(end))
        tokens("$(".repeat(3000))
        assertTrue(highlightShell(";".repeat(MAX_SCRIPT_CHARS), false).spanStyles.size < MAX_SCRIPT_CHARS)
        assertTrue(tokens("echo " + "x".repeat(MAX_SCRIPT_CHARS)).isEmpty())
    }

    @Test fun onlyDiagnosticPrefixesAreColoredInOutput() {
        val colors = tokens("[build] warning: old\nERROR: failed\nPASS: ok\nnormal error --flag", output = true)
        assertEquals(setOf("warning", "ERROR", "PASS"), colors.keys)
        assertEquals(3, colors.values.distinct().size)
    }
}
