package ai.caudra.android.chat

import ai.caudra.android.CaudraTheme
import android.graphics.Bitmap
import android.graphics.pdf.PdfDocument
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onAllNodesWithContentDescription
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.swipeLeft
import androidx.compose.ui.test.swipeRight
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.height
import androidx.test.platform.app.InstrumentationRegistry
import java.io.ByteArrayOutputStream
import kotlin.io.encoding.Base64
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

class AttachmentGalleryTest {
    @get:Rule val ui = createComposeRule()

    private fun image(name: String): Attachment {
        val bitmap = Bitmap.createBitmap(4608, 256, Bitmap.Config.ARGB_8888)
        val stream = ByteArrayOutputStream()
        bitmap.compress(Bitmap.CompressFormat.PNG, 100, stream)
        bitmap.recycle()
        return Attachment("first", name, "image/png", Base64.encode(stream.toByteArray()), stream.size())
    }

    private fun pdf(pages: Int): Attachment {
        val document = PdfDocument()
        repeat(pages) { document.finishPage(document.startPage(PdfDocument.PageInfo.Builder(200, 300, it + 1).create())) }
        val stream = ByteArrayOutputStream()
        document.writeTo(stream)
        document.close()
        return Attachment("report", "report.pdf", PDF_TYPE, Base64.encode(stream.toByteArray()), stream.size())
    }

    private fun awaitImage(name: String) {
        ui.waitUntil(5000) { ui.onAllNodesWithContentDescription(name).fetchSemanticsNodes().isNotEmpty() }
        ui.onNodeWithContentDescription(name).assertIsDisplayed()
    }

    @Test fun zoomKeepsWideImagesCenteredOnTheShortAxisAndFitClearsPan() {
        val zoom = ImageZoom()
        zoom.resize(IntSize(400, 800), 1600, 400)
        zoom.transform(2f, Offset(-300f, 300f))
        assertEquals(Offset(-200f, 0f), zoom.offset)
        zoom.transform(0.5f)
        assertEquals(Offset.Zero, zoom.offset)
    }

    @Test fun swipePagesOnlyAtFitAndButtonsResetZoom() {
        val first = image("wide.png")
        val second = first.copy(id = "other", name = "other.png")
        ui.setContent { CaudraTheme { AttachmentStrip(listOf(first, second)) {} } }
        val thumbnail = ui.onNodeWithContentDescription("Preview wide.png, image 1 of 2")
        assertTrue(thumbnail.getUnclippedBoundsInRoot().height <= 96.dp)
        thumbnail.performClick()
        awaitImage(first.name)
        ui.onNodeWithContentDescription("Previous image").assertIsNotEnabled()
        ui.onNodeWithContentDescription("Zoom in").performClick()
        ui.onNodeWithContentDescription(first.name).performTouchInput { swipeLeft() }
        ui.onNodeWithText("Image 1 of 2").assertIsDisplayed()
        ui.onNodeWithContentDescription("Zoom out").assertIsEnabled()
        ui.onNodeWithText("Fit image").performClick()
        ui.onNodeWithContentDescription(first.name).performTouchInput { swipeLeft() }
        awaitImage(second.name)
        ui.onNodeWithContentDescription("Next image").assertIsNotEnabled()
        ui.onNodeWithContentDescription(second.name).performTouchInput { swipeRight() }
        awaitImage(first.name)
        ui.onNodeWithContentDescription("Zoom in").performClick()
        ui.onNodeWithContentDescription("Next image").performClick()
        awaitImage(second.name)
        ui.onNodeWithContentDescription("Zoom out").assertIsNotEnabled()
    }

    @Test fun gallerySkipsDocumentsAndRemovesTheSelectedImageEvenWhenNamesMatch() {
        val first = image("photo.png")
        val second = first.copy(id = "second")
        val text = Attachment("notes", "notes.txt", TEXT_TYPE, "hello", 5)
        val third = first.copy(id = "third", name = "third.png")
        val files = mutableStateOf(listOf(first, second, text, third))
        ui.setContent { CaudraTheme { AttachmentStrip(files.value) { files.value -= it } } }
        ui.onNodeWithContentDescription("Preview photo.png, image 2 of 3").performClick()
        ui.onNodeWithText("Image 2 of 3").assertIsDisplayed()
        ui.onNodeWithContentDescription("Remove image photo.png").performClick()
        ui.runOnIdle { assertEquals(listOf(first, text, third), files.value) }
        awaitImage(third.name)
        ui.onNodeWithContentDescription("Previous image").performClick()
        awaitImage(first.name)
        ui.onNodeWithContentDescription("Close image").performClick()
        ui.onNodeWithContentDescription("Remove photo.png, image 1 of 2").performClick()
        ui.onNodeWithText(text.name).performClick()
        ui.onNodeWithText(text.data).assertIsDisplayed()
        ui.onNodeWithText("Close").performClick()
        ui.onNodeWithContentDescription("Preview third.png").performClick()
        awaitImage(third.name)
        ui.onNodeWithContentDescription("Next image").assertDoesNotExist()
        ui.onNodeWithContentDescription("Remove image third.png").performClick()
        ui.onNodeWithContentDescription("Close image").assertDoesNotExist()
        ui.runOnIdle { assertEquals(listOf(text), files.value) }
    }

    @Test fun sentFilesOpenNativePreviewsAndNameTheOnesWithoutContents() {
        val note = Attachment("notes", "notes.txt", TEXT_TYPE, "hello", 5)
        val files = listOf(image("photo.png"), note, pdf(2)).map { it.sentFile() } + SentFile(FileKind.Pdf, "old.pdf")
        val message = Message("user:a", Role.User, "Check", SentContent("Check", files, more = false))
        ui.setContent { CaudraTheme { EntryRow(message, { error("No output") }, true, {}, {}) } }
        ui.onNodeWithContentDescription("Preview photo.png").performClick()
        awaitImage("photo.png")
        ui.onNodeWithContentDescription("Close image").performClick()
        ui.onNodeWithText(note.name).performClick()
        ui.onNodeWithText(note.data).assertIsDisplayed()
        ui.onNodeWithText("Close").performClick()
        ui.onNodeWithText("report.pdf").performClick()
        awaitImage("Page 1 of report.pdf")
        ui.onNodeWithContentDescription("Previous page").assertIsNotEnabled()
        ui.onNodeWithContentDescription("Next page").performClick()
        awaitImage("Page 2 of report.pdf")
        ui.onNodeWithContentDescription("Next page").assertIsNotEnabled()
        ui.onNodeWithContentDescription("Close PDF").performClick()
        ui.onNodeWithText("PDF · Preview unavailable").assertIsDisplayed()
    }

    @Test fun pdfPreviewsLeaveNoFileBehindAndReportDamage() {
        val cache = InstrumentationRegistry.getInstrumentation().targetContext.cacheDir
        openPdf(cache, Base64.decode(pdf(1).data)).use { assertEquals(1, it.pageCount) }
        val broken = Attachment("broken", "broken.pdf", PDF_TYPE, Base64.encode("%PDF-broken".encodeToByteArray()), 11)
        ui.setContent { CaudraTheme { AttachmentStrip(listOf(broken)) {} } }
        ui.onNodeWithText(broken.name).performClick()
        ui.waitUntil(5000) { ui.onAllNodesWithText(PDF_UNREADABLE).fetchSemanticsNodes().isNotEmpty() }
        assertTrue(cache.list().orEmpty().none { it.startsWith(PDF_STAGING_PREFIX) })
    }

    @Test fun failedPreviewKeepsNavigationAndRespectsDisabledRemoval() {
        val good = image("good.png")
        val broken = good.copy(id = "broken", name = "broken.png", data = "bm90IGEgcG5n")
        ui.setContent { CaudraTheme { AttachmentStrip(listOf(broken, good), enabled = false) { error("Disabled") } } }
        ui.onNodeWithContentDescription("Remove broken.png, image 1 of 2").assertIsNotEnabled()
        ui.onNodeWithContentDescription("Preview broken.png, image 1 of 2").performClick()
        ui.waitUntil(5000) { ui.onAllNodesWithText("Couldn’t open this image", substring = true).fetchSemanticsNodes().isNotEmpty() }
        ui.onNodeWithContentDescription("Remove image broken.png").assertIsNotEnabled()
        ui.onNodeWithContentDescription("Next image").performClick()
        awaitImage(good.name)
    }
}
