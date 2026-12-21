package ai.caudra.android.chat

import ai.caudra.android.network.Session
import ai.caudra.android.workspace.Place
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.input.TextFieldValue
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

private const val PROJECTS = "/api/n/node%2B1/projects"
private const val QUICK_OPEN = "/api/n/node%2B1/worktrees/tree%201/quick-open"

class ComposerSuggestionsTest {
    @Test fun onlyOffersMainComposerCommandsSupportedByTheSession() {
        val side = SideConversation()
        fun commands(query: String = "") = commandSuggestions(query, side).map { it.insert }
        assertTrue(commands().isEmpty())
        side.features = listOf("btw", "btw/newThread", "btw/summarize")
        assertEquals(listOf("/btw"), commands())
        side.features += "btw/catchUp"
        assertEquals(listOf("/btw", "/catchup"), commands())
        assertEquals(listOf("/catchup"), commands("Ca"))
        assertEquals(listOf(SideAction.Ask, SideAction.CatchUp), commands().map { sideCommand(it)?.action })
        side.begin(SideQuestion("What changed?"))
        assertTrue(commands().isEmpty())
    }

    @Test fun ignoresEmailPathsSelectionsAndUnrelatedComposition() {
        for (text in listOf("", "someone@example", "see /b", "/usr/bin", "@file ", "@\"two words\"")) {
            assertNull(text, composerToken(TextFieldValue(text, TextRange(text.length))))
        }
        assertNull(composerToken(TextFieldValue("@foo", TextRange(1, 4))))
        assertNull(composerToken(TextFieldValue("see @foo", TextRange(8), TextRange(0, 3))))
    }

    @Test fun completingAtTheCaretReplacesTheWholeWordAndKeepsTheRest() {
        val field = TextFieldValue("see @readme next", TextRange(7), TextRange(5, 7))
        val token = requireNotNull(composerToken(field))
        assertEquals("re", token.query)
        val result = token.complete(field.text, fileSuggestion("docs/Read me.md").insert)
        val prefix = "see @\"docs/Read me.md\" "
        assertEquals(prefix + "next", result.text)
        assertEquals(TextRange(prefix.length), result.selection)
        assertNull(result.composition)
        assertNull(composerToken(result))
    }

    @Test fun completingAtTheEndLeavesSpaceToType() {
        val field = TextFieldValue("  /b", TextRange(4))
        val token = requireNotNull(composerToken(field))
        assertTrue(token.command)
        val completed = token.complete(field.text, "/btw")
        assertEquals("  /btw ", completed.text)
        assertEquals(TextRange(completed.text.length), completed.selection)
        assertEquals("@src/main.kt", fileSuggestion("src/main.kt").insert)
    }

    @Test fun searchesTheSessionWorktreeAndOnlyOffersSafePathsBelowItsWorkingDirectory() = runTest {
        val session = Session("s", "node+1", "Chat", "app", "", "idle", 0, cwd = "/repo/app/src")
        val calls = mutableListOf<String>()
        val files = ComposerFiles(session) { path ->
            calls += path
            if (path == PROJECTS) {
                """[{"name":"App","id":"p","worktrees":[{"root":"/repo","id":"main"},{"root":"/repo/app","id":"tree 1"}]}]"""
            } else {
                """["src/a+b.kt","src/../other","src/.git/config","src2/no","/abs","src/hidden\nname",3]"""
            }
        }
        assertEquals(listOf("a+b.kt"), files.find(null, "a+b"))
        files.find(null, "next")
        assertEquals(listOf(PROJECTS, "$QUICK_OPEN?q=src%2Fa%2Bb&limit=30", "$QUICK_OPEN?q=src%2Fnext&limit=30"), calls)
    }

    @Test fun beforeSessionCreationUsesTheSelectedProjectAndSkipsUnknownLocations() = runTest {
        val files = ComposerFiles(null) { path ->
            assertEquals("/api/n/self/worktrees/project/quick-open?q=&limit=30", path)
            """["README.md"]"""
        }
        assertTrue(files.find(null, "").isEmpty())
        assertTrue(files.find(Place("Home", "/home", ""), "").isEmpty())
        assertEquals(listOf("README.md"), files.find(Place("App", "/repo", "project"), ""))
    }
}
