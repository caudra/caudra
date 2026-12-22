package ai.caudra.android

import ai.caudra.android.files.FileIcons
import ai.caudra.android.files.FilesApi
import ai.caudra.android.files.Opened
import ai.caudra.android.files.ProjectFiles
import ai.caudra.android.files.ProjectFilesState
import ai.caudra.android.files.sha256
import ai.caudra.android.workspace.Place
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.click
import androidx.compose.ui.test.hasSetTextAction
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.longClick
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.onRoot
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.test.performTextReplacement
import androidx.compose.ui.test.performTextInputSelection
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.text.TextRange
import androidx.test.platform.app.InstrumentationRegistry
import kotlinx.coroutines.CompletableDeferred
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

private const val START = "fun main() {\n    val a = 1\n    val b = 2\n}\n"

class ProjectFilesTest {
    @get:Rule val ui = createComposeRule()
    private val place = Place("App", "/repo", "project", "tree", "main")
    private var draft = ""
    private var listing = CompletableDeferred(Unit)
    private val source = START + "\n".repeat(100) + "fun end() = 0"
    private val api = FilesApi({ method, path, _ ->
        check(method == "GET")
        if (path.endsWith("git/status")) """{"staged":[],"unstaged":[{"path":"Main.kt","status":"M"}],"conflicts":[],"untracked":[],"truncated":false}"""
        else {
            listing.await()
            """{"entries":[{"path":"Main.kt","kind":"file"}]}"""
        }
    }, place) { Opened.Text(source, sha256(source.encodeToByteArray())) }
    private val files = ProjectFilesState(api)

    @After fun close() = files.dispose()

    private fun browse() {
        ui.runOnIdle { files.start() }
        ui.setContent { CaudraTheme { ProjectFiles(files, place, { draft = it }) {} } }
        ui.waitUntil { files.marks["Main.kt"] == "M" }
        ui.onNodeWithText("Modified").assertIsDisplayed()
    }

    private fun open() {
        browse()
        ui.onNodeWithText("Main.kt").performClick()
    }

    @Test fun generatedThemeResolvesLongestExtensionsAndLightAndOpenVariants() {
        val icons = FileIcons(InstrumentationRegistry.getInstrumentation().targetContext.assets)
        fun file(name: String, dark: Boolean = true) = icons.resolve(name, false, false, dark)
        assertNotEquals(file("a.ts"), file("a.d.ts"))
        assertEquals(file("a.d.ts"), file("ABC.D.TS"))
        assertNotEquals(file("package.json"), file("file.json"))
        assertNotEquals(file(".rubocop.yml"), file(".rubocop.yml", false))
        assertNotEquals(icons.resolve("src", true, false, true), icons.resolve("src", true, true, true))
        assertTrue(icons.bitmap(file("Main.kt")).width > 0)
    }

    private fun layout(): TextLayoutResult {
        val results = mutableListOf<TextLayoutResult>()
        ui.onNodeWithText(source).performSemanticsAction(SemanticsActions.GetTextLayoutResult) { it(results) }
        return results.single()
    }

    @Test fun pullingRefreshesTheFolderWithoutHidingItsFiles() {
        browse()
        ui.runOnIdle { listing = CompletableDeferred() }
        ui.onNodeWithText("Main.kt").pullDown()
        ui.runOnIdle { assertTrue(files.refreshing(files.directory)) }
        ui.onNodeWithText("Main.kt").assertIsDisplayed()
        ui.runOnIdle { listing.complete(Unit) }
        ui.waitUntil { !files.refreshing(files.directory) }
        ui.onNodeWithText("Main.kt").assertIsDisplayed()
    }

    @Test fun numberGutterExtendsTheSelectionAcrossLines() {
        open()
        val result = layout()
        val field = ui.onNodeWithText(source).fetchSemanticsNode().boundsInRoot
        fun number(row: Int) = Offset(field.left / 2, field.top + result.getLineBaseline(row))
        ui.onRoot().performTouchInput { click(number(1)) }
        ui.onRoot().performTouchInput { longClick(number(2)) }
        ui.onNodeWithContentDescription("More actions").performClick()
        ui.onNodeWithText("Main.kt:2-3").assertIsDisplayed()
        ui.onNodeWithText("Explain with agent").performClick()
        ui.runOnIdle {
            assertTrue(draft.startsWith("Explain"))
            assertTrue(draft.contains("val b = 2"))
            assertFalse(files.file!!.dirty)
        }
    }

    @Test fun findMovesToTheNextMatchAndWrapsWithoutEditing() {
        open()
        assertTrue(layout().layoutInput.text.spanStyles.any { it.item.color != Color.Unspecified })
        ui.onNodeWithContentDescription("Find in file").performClick()
        ui.onNodeWithText("Find in file").performTextInput("FUN")
        ui.onNodeWithText("1 of 2").assertIsDisplayed()
        val highlights = layout().layoutInput.text.spanStyles.filter { it.item.background != Color.Unspecified }
        assertEquals(2, highlights.size)
        assertNotEquals(highlights.first().item.background, highlights.last().item.background)
        ui.onNodeWithContentDescription("Next match").performClick()
        ui.onNodeWithText("2 of 2").assertIsDisplayed()
        ui.waitUntil { files.file!!.scroll.value > 0 }
        ui.onNodeWithContentDescription("Next match").performClick()
        ui.onNodeWithText("1 of 2").assertIsDisplayed()
        ui.onNodeWithContentDescription("Close find").performClick()
        ui.runOnIdle {
            assertFalse(files.file!!.dirty)
            assertEquals(source, files.file!!.text.text.toString())
        }
    }

    @Test fun selectedLinesOpenAnEditableRequestWithoutSavingTheFile() {
        open()
        ui.onNode(hasSetTextAction()).performTextReplacement(START)
        ui.onNode(hasSetTextAction()).performTextInputSelection(TextRange(16, 36))
        ui.onNodeWithContentDescription("More actions").performClick()
        ui.onNodeWithText("Main.kt:2-3").assertIsDisplayed()
        ui.onNodeWithText("Request changes").performClick()
        ui.onNodeWithText("What should change?").performTextInput("Rename both values.")
        ui.runOnIdle { assertTrue(draft.isEmpty()) }
        ui.onNodeWithText("Review draft").performClick()
        ui.runOnIdle {
            assertTrue(draft.contains("Rename both values."))
            assertTrue(draft.contains("Main.kt:2-3"))
            assertTrue(draft.contains("val a = 1"))
            assertFalse(draft.contains("fun main"))
            assertTrue(files.file!!.dirty)
        }
    }
}
