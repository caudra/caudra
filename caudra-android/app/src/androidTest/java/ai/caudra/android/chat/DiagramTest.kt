package ai.caudra.android.chat

import ai.caudra.android.CaudraTheme
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.graphics.asAndroidBitmap
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.captureToImage
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onAllNodesWithContentDescription
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.test.filters.SdkSuppress
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

private const val LABEL = "Mermaid diagram"
private const val WAIT = 10000L
private const val OPEN = "```mermaid\nflowchart LR\n A --> B\n B --"

class DiagramTest {
    @get:Rule val ui = createComposeRule()

    @SdkSuppress(minSdkVersion = 26)
    @Test fun growingDiagramRendersBeforeProseAndOpensTheNativeViewer() {
        val source = mutableStateOf(OPEN)
        ui.setContent {
            CaudraTheme {
                CompositionLocalProvider(LocalDiagrams provides rememberDiagrams("test")) { Markdown(source.value, streaming = true) }
            }
        }
        ui.waitUntil(WAIT) { ui.onAllNodesWithContentDescription(LABEL).fetchSemanticsNodes().isNotEmpty() }
        fun frame() = ui.onNodeWithContentDescription(LABEL).captureToImage().asAndroidBitmap()
        val before = frame()
        ui.runOnIdle { source.value += "> C\n```\n\nStill streaming" }
        ui.waitUntil(WAIT) { !before.sameAs(frame()) }
        ui.onNodeWithText("Still streaming").assertIsDisplayed()
        ui.onNodeWithText("Diagram source").performClick()
        ui.onNodeWithText("Copy source").assertExists()
        ui.onNodeWithContentDescription("Full screen").performClick()
        ui.waitUntil(WAIT) { ui.onAllNodesWithContentDescription("Zoom in").fetchSemanticsNodes().isNotEmpty() }
        ui.onNodeWithContentDescription("Zoom in").performClick()
        ui.onNodeWithText("Fit image").performClick()
        ui.onNodeWithContentDescription("Close image").performClick()
        ui.onNodeWithContentDescription("Export diagram as PNG").assertIsDisplayed()
    }

    @Test fun badSourceFallsBackAndPrivateAndHtmlBlocksStayInert() {
        val privateChat = mutableStateOf(false)
        val source = mutableStateOf("```mermaid\nnot a diagram\n```")
        ui.setContent {
            CaudraTheme {
                CompositionLocalProvider(LocalDiagrams provides rememberDiagrams("test")) { Markdown(source.value, privateChat = privateChat.value) }
            }
        }
        ui.waitUntil(WAIT) { ui.onAllNodesWithText("Retry").fetchSemanticsNodes().isNotEmpty() }
        ui.onNodeWithText("not a diagram").assertIsDisplayed()
        val html = "<script>alert(1)</script>"
        ui.runOnIdle { privateChat.value = true; source.value = "$OPEN> C\n```\n\n$html" }
        ui.onNodeWithContentDescription(LABEL).assertDoesNotExist()
        ui.onNodeWithText(html).assertIsDisplayed()
        ui.onNodeWithText("flowchart LR", substring = true).assertIsDisplayed()
    }

    @Test fun workerCachesOnlyInlineSizesAndBoundsBurstAndSource() = runBlocking {
        lateinit var worker: Diagrams
        ui.setContent { worker = rememberDiagrams("test") }
        ui.waitForIdle()
        val sequence = Diagram("sequenceDiagram\n Client->>Server: Fetch\n Server-->>Client: Done", 340, mapOf("bg" to "#ffffff"))
        val first = requireNotNull(worker.draw(sequence))
        assertSame(first, worker.draw(sequence))
        val large = requireNotNull(worker.draw(sequence.copy(large = true)))
        assertTrue(large.width > first.width)
        assertNull(worker.draw(sequence.copy(source = "x".repeat(DIAGRAM_LIMIT + 1))))
        val edges = (0..500).joinToString("\n", "flowchart TD\n") { "A$it --> B$it" }
        assertNull(worker.draw(sequence.copy(source = edges)))
        val jobs = withContext(Dispatchers.Main.immediate) {
            List(24) { i -> async { worker.draw(sequence.copy(width = 300 + i)) } }.awaitAll()
        }
        assertTrue(jobs.count { it != null } in 1..9)
    }
}
