package ai.caudra.android.chat

import ai.caudra.android.CaudraTheme
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.click
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.hasScrollAction
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollToNode
import androidx.compose.ui.test.performTouchInput
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test

private const val LINK = "https://example.org/notes"
private const val COLUMNS = 8

class MarkdownViewTest {
    @get:Rule val ui = createComposeRule()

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
