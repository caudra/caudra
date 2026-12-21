package ai.caudra.android.chat

import ai.caudra.android.CaudraTheme
import android.animation.ValueAnimator
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.material3.Surface
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.asAndroidBitmap
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.captureToImage
import androidx.compose.ui.test.click
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.hasScrollAction
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.onRoot
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollToNode
import androidx.compose.ui.test.performTouchInput
import androidx.test.filters.SdkSuppress
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

private const val LINK = "https://example.org/notes"
private const val COLUMNS = 8

class MarkdownViewTest {
    @get:Rule val ui = createComposeRule()

    @SdkSuppress(minSdkVersion = 26)
    @Test fun onlyAppendedWordsRevealAndReopeningShowsTheFinishedTextImmediately() {
        val source = mutableStateOf("**Ready**")
        val visible = mutableStateOf(true)
        ui.mainClock.autoAdvance = false
        ui.setContent {
            CaudraTheme {
                val start = rememberStreamStart("reply", 1, true)
                Surface(Modifier.fillMaxWidth()) {
                    if (visible.value) Markdown(source.value, streaming = true, start = start)
                }
            }
        }
        fun frame() = ui.onRoot().captureToImage().asAndroidBitmap()
        val before = frame()
        ui.runOnIdle { source.value += " [notes]($LINK)" }
        ui.mainClock.advanceTimeByFrame()
        val arriving = frame()
        ui.mainClock.advanceTimeBy(80)
        val middle = frame()
        ui.mainClock.advanceTimeBy(160)
        val complete = frame()
        if (ValueAnimator.areAnimatorsEnabled()) {
            assertTrue(before.sameAs(arriving))
            assertFalse(middle.sameAs(arriving))
            assertFalse(middle.sameAs(complete))
        } else assertTrue(arriving.sameAs(complete))
        ui.runOnIdle { visible.value = false }
        ui.mainClock.advanceTimeByFrame()
        ui.runOnIdle { visible.value = true }
        ui.mainClock.advanceTimeByFrame()
        assertTrue(complete.sameAs(frame()))
        ui.onNodeWithText("Ready notes").assertIsDisplayed()
    }

    @SdkSuppress(minSdkVersion = 26)
    @Test fun newCodeAndTableBlocksFadeOnceWithoutRestartingForEachRow() {
        val source = mutableStateOf("Ready")
        ui.mainClock.autoAdvance = false
        ui.setContent { CaudraTheme { Surface { Markdown(source.value, streaming = true) } } }
        ui.runOnIdle { source.value += "\n\n```kotlin\nval n = 1\n```\n\n| One | Two |\n|---|---|\n| A | B |" }
        ui.mainClock.advanceTimeByFrame()
        fun frame() = ui.onRoot().captureToImage().asAndroidBitmap()
        val arriving = frame()
        ui.mainClock.advanceTimeBy(80)
        val middle = frame()
        ui.mainClock.advanceTimeBy(112)
        val complete = frame()
        if (ValueAnimator.areAnimatorsEnabled()) {
            assertFalse(arriving.sameAs(middle))
            assertFalse(middle.sameAs(complete))
        } else assertTrue(arriving.sameAs(complete))
        ui.runOnIdle { source.value += "\n| C | D |" }
        ui.mainClock.advanceTimeByFrame()
        val more = frame()
        ui.mainClock.advanceTimeBy(200)
        assertTrue(more.sameAs(frame()))
        ui.onNodeWithText("D").assertExists()
    }

    @Test fun streamedTableHeaderBecomesAScrollableTable() {
        val source = mutableStateOf("| Name | Value")
        val streaming = mutableStateOf(true)
        ui.setContent { CaudraTheme { Markdown(source.value, streaming = streaming.value) } }
        ui.onNodeWithText("Name").assertIsDisplayed()
        ui.onNodeWithText("Value").assertIsDisplayed()
        val header = (1..COLUMNS).joinToString(" | ", "| ", " |") { "Column $it" }
        val delimiter = (1..COLUMNS).joinToString(" | ", "| ", " |") { if (it == COLUMNS) "---:" else "---" }
        val row = (1..COLUMNS).joinToString(" | ", "| ", " |") { "a fairly long cell value number $it" }
        ui.runOnIdle {
            source.value = "$header\n$delimiter\n$row"
            streaming.value = false
        }
        ui.onNode(hasScrollAction()).performScrollToNode(hasText("Column $COLUMNS"))
        ui.onNodeWithText("Column $COLUMNS").assertIsDisplayed()
        ui.onNodeWithText("a fairly long cell value number $COLUMNS").assertIsDisplayed()
    }

    @Test fun unfinishedEmphasisRendersStyledOnlyWhileStreaming() {
        val streaming = mutableStateOf(true)
        ui.setContent { CaudraTheme { Markdown("Some **bold te", streaming = streaming.value) } }
        ui.onNodeWithText("Some bold te").assertIsDisplayed()
        ui.runOnIdle { streaming.value = false }
        ui.onNodeWithText("Some **bold te").assertIsDisplayed()
    }

    @Test fun footnoteOpensInPlaceAndReturnsToTheReference() {
        ui.setContent { CaudraTheme { Markdown("[^source]\n\n[^source]: **Evidence**") } }
        val reference = ui.onNodeWithText("[1]")
        val before = reference.getUnclippedBoundsInRoot()
        reference.performTouchInput { click() }
        ui.onNodeWithText("Footnote 1").assertIsDisplayed()
        ui.onNodeWithText("Close").performClick()
        ui.onNodeWithText("Footnote 1").assertDoesNotExist()
        assertEquals(before, reference.getUnclippedBoundsInRoot())
    }

    @Test fun tasksShowTheirStateAndLinksAskBeforeOpening() {
        ui.setContent { CaudraTheme { Markdown("- [x] shipped\n- [ ] next\n- [-] dropped\n\n[Read notes]($LINK)") } }
        ui.onNodeWithContentDescription(taskLabel(Task.Done)).assertIsDisplayed()
        ui.onNodeWithContentDescription(taskLabel(Task.Open)).assertIsDisplayed()
        ui.onNodeWithContentDescription(taskLabel(Task.Cancelled)).assertIsDisplayed()
        ui.onNodeWithText("shipped").assertIsDisplayed()
        ui.onNodeWithText("Read notes").performTouchInput { click() }
        ui.onNodeWithText(LINK).assertIsDisplayed()
        ui.onNodeWithText("Cancel").performClick()
        ui.onNodeWithText(LINK).assertDoesNotExist()
    }

    @Test fun localImagesOpenInTheViewerAndPrivateChatsKeepLinksInert() {
        var opened: String? = null
        val privateChat = mutableStateOf(false)
        ui.setContent {
            CaudraTheme {
                CompositionLocalProvider(LocalChatImage provides { opened = it }) {
                    Markdown(if (privateChat.value) "[Read notes]($LINK)" else "![chart](docs/chart.png)", privateChat = privateChat.value)
                }
            }
        }
        ui.onNodeWithText("Image: chart").performTouchInput { click() }
        ui.runOnIdle {
            assertEquals("docs/chart.png", opened)
            privateChat.value = true
        }
        ui.onNodeWithText("Read notes").performTouchInput { click() }
        ui.onNodeWithText(LINK).assertDoesNotExist()
    }
}
