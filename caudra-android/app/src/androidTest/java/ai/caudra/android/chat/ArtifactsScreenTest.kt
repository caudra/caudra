package ai.caudra.android.chat

import ai.caudra.android.CaudraTheme
import android.graphics.Bitmap
import android.graphics.Color
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.swipeLeft
import java.io.ByteArrayOutputStream
import org.junit.Rule
import org.junit.Test

private const val TIMEOUT_MS = 15_000L
private const val PAGE = "<body style='margin:0;background:#0000ff'>"
private const val PICTURE = "/project/chart.png"
private const val NOTES = "/project/notes.md"
private const val TEXT = "Ship the release"
private const val REPORT = "Build report"

private fun source(hash: Char) = ArtifactSource("$hash".repeat(64), PAGE.length, REPORT, false, null)

private fun page(hash: Char) = ShownMedia("page:$REPORT", MediaKind.Page, REPORT, MediaRole.Result, source(hash).hash, MediaView.Frame(source(hash)))

private fun file(path: String, kind: MediaKind, role: MediaRole, view: MediaView) =
    ShownMedia("file:$path", kind, path.substringAfterLast('/'), role, null, view)

private fun call(vararg media: ShownMedia) = ToolCall("tool:${media.first().id}", "Tool", "other", ToolStatus.Done, media = media.toList())

private fun png() = ByteArrayOutputStream().also { bytes ->
    Bitmap.createBitmap(400, 300, Bitmap.Config.ARGB_8888).apply { eraseColor(Color.RED) }.compress(Bitmap.CompressFormat.PNG, 100, bytes)
}.toByteArray()

class ArtifactsScreenTest {
    @get:Rule val ui = createComposeRule()

    private fun await(label: String) = ui.waitUntil(TIMEOUT_MS) { ui.onAllNodesWithText(label).fetchSemanticsNodes().isNotEmpty() }

    @Test fun theGridFiltersAndItsTilesOpenFullScreenWhereSwipingMovesOn() {
        val entries = listOf(
            call(file(NOTES, MediaKind.Markdown, MediaRole.Viewed, MediaView.ProjectFile(NOTES))),
            call(file(PICTURE, MediaKind.Image, MediaRole.Made, MediaView.Picture(ToolImage.File(PICTURE)))),
            call(page('a'), page('b')),
        )
        ui.setContent {
            CaudraTheme {
                CompositionLocalProvider(LocalArtifacts provides Artifacts { PAGE.toByteArray() }) {
                    ArtifactsScreen(entries, null, {}, { path, _ -> if (path == PICTURE) png() else TEXT.toByteArray() }) {}
                }
            }
        }
        ui.onNodeWithText("Page · 2 versions").assertExists()
        ui.onNodeWithText("notes.md").assertDoesNotExist()
        ui.onNodeWithText("Viewed 1").performClick()
        ui.onNodeWithText("notes.md").assertExists()
        ui.onNodeWithText(REPORT).performClick()
        await("Tap to interact")
        ui.onNodeWithText("Version 2 of 2").performClick()
        ui.onNodeWithText("Version 1").performClick()
        ui.onNodeWithText("Version 1 of 2").assertExists()
        await("Tap to interact")
        ui.onNodeWithText("Tap to interact").performTouchInput { swipeLeft(startX = centerX, endX = centerX - 800) }
        await("2 of 3")
        ui.waitUntil(TIMEOUT_MS) { runCatching { ui.onNodeWithContentDescription("chart.png").assertExists() }.isSuccess }
        ui.onNodeWithContentDescription("Next artifact").performClick()
        await(TEXT)
        ui.onNodeWithText("3 of 3").assertExists()
        ui.onNodeWithContentDescription("Close artifact").performClick()
        ui.onNodeWithText("Page · 2 versions").assertExists()
    }
}
