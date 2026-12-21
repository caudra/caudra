package ai.caudra.android.terminal

import ai.caudra.terminal.ClipboardPolicy
import ai.caudra.terminal.Frame
import ai.caudra.terminal.TerminalConfig
import ai.caudra.terminal.TerminalEmulator
import ai.caudra.terminal.TerminalSize
import ai.caudra.terminal.defaultTheme
import android.graphics.Bitmap
import android.graphics.Canvas
import androidx.compose.foundation.Canvas as ComposeCanvas
import androidx.compose.foundation.layout.requiredSize
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.drawscope.drawIntoCanvas
import androidx.compose.ui.graphics.nativeCanvas
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.test.captureToImage
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.test.filters.SdkSuppress
import androidx.test.platform.app.InstrumentationRegistry
import com.google.zxing.BarcodeFormat
import com.google.zxing.BinaryBitmap
import com.google.zxing.RGBLuminanceSource
import com.google.zxing.common.HybridBinarizer
import com.google.zxing.qrcode.QRCodeReader
import com.google.zxing.qrcode.QRCodeWriter
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

private const val PAYLOAD = "Caudra terminal"
private const val GRID = "terminal-grid"
private val zoom = listOf(9f, 15.5f, 23f, 32f)

class TerminalGridTest {
    @get:Rule val ui = createComposeRule()
    private val grid = TerminalGrid(InstrumentationRegistry.getInstrumentation().targetContext)

    private fun frame(text: String, columns: Int, rows: Int): Frame {
        val size = TerminalSize(columns.toUShort(), rows.toUShort(), 1u, 2u)
        val config = TerminalConfig(size, 0u, defaultTheme(), ClipboardPolicy.COPY_ONLY, false)
        return TerminalEmulator(config).use { terminal ->
            terminal.feed(text.toByteArray())
            terminal.render(true).also(grid::update)
        }
    }

    @SdkSuppress(minSdkVersion = 26)
    @Test fun halfBlockQrDecodesFromWindowScreenshotsAfterZoom() {
        val qr = QRCodeWriter().encode(PAYLOAD, BarcodeFormat.QR_CODE, 0, 0)
        val text = (0 until qr.height step 2).joinToString("\r\n") { y ->
            buildString {
                append("\u001b[30;107m")
                for (x in 0 until qr.width) {
                    val upper = qr[x, y]
                    val lower = y + 1 < qr.height && qr[x, y + 1]
                    append(when {
                        upper && lower -> '█'
                        upper -> '▀'
                        lower -> '▄'
                        else -> ' '
                    })
                }
            }
        }
        val frame = frame(text + "\r\n\u001b[0m├──", qr.width, (qr.height + 1) / 2 + 1)
        val size = mutableFloatStateOf(zoom.first())
        ui.setContent {
            grid.measure(size.floatValue)
            with(LocalDensity.current) {
                val width = (grid.cellWidth * frame.columns.toInt()).toDp()
                val height = (grid.cellHeight * frame.rows.toInt()).toDp()
                ComposeCanvas(Modifier.testTag(GRID).requiredSize(width, height)) {
                    drawIntoCanvas { grid.draw(it.nativeCanvas, frame, "", false) }
                }
            }
        }
        for (scale in zoom) {
            ui.runOnIdle { size.floatValue = scale }
            val image = ui.onNodeWithTag(GRID).captureToImage()
            assertEquals(qr.width * grid.cellWidth, image.width)
            assertEquals(grid.cellWidth * 2, grid.cellHeight)
            val pixels = IntArray(image.width * image.height)
            image.readPixels(pixels)
            val qrHeight = image.height - grid.cellHeight
            val branch = (qrHeight until image.height).first { pixels[it * image.width + grid.cellWidth] == frame.foreground.toInt() }
            for (x in grid.cellWidth until 3 * grid.cellWidth) assertEquals(frame.foreground.toInt(), pixels[branch * image.width + x])
            val source = RGBLuminanceSource(image.width, qrHeight, pixels)
            assertEquals(PAYLOAD, QRCodeReader().decode(BinaryBitmap(HybridBinarizer(source))).text)
        }
    }

    private fun render(frame: Frame): Bitmap {
        val bitmap = Bitmap.createBitmap(grid.cellWidth * frame.columns.toInt(), grid.cellHeight * frame.rows.toInt(), Bitmap.Config.ARGB_8888)
        grid.draw(Canvas(bitmap), frame, "", false)
        return bitmap
    }

    @Test fun treesBlocksAndBrailleStayOnThePixelGrid() {
        val frame = frame("│  ███\r\n├──▀▄█\r\n│  ███\r\n└──⠁⢀⣿", 6, 4)
        val fg = frame.foreground.toInt()
        val bg = frame.background.toInt()
        for (size in zoom) {
            grid.measure(size)
            val w = grid.cellWidth
            val h = grid.cellHeight
            val bitmap = render(frame)
            val x = (0 until w).first { bitmap.getPixel(it, 0) == fg }
            val y = (h until 2 * h).first { bitmap.getPixel(2 * w, it) == fg }
            for (row in 0..y + 2 * h) assertEquals(fg, bitmap.getPixel(x, row))
            for (column in x until 3 * w) {
                assertEquals(fg, bitmap.getPixel(column, y))
                assertEquals(fg, bitmap.getPixel(column, y + 2 * h))
            }
            for (row in 0 until 3 * h) for (column in 3 * w until 6 * w) {
                val empty = column / w == 3 && row in h + w until 2 * h || column / w == 4 && row in h until h + w
                assertEquals(if (empty) bg else fg, bitmap.getPixel(column, row))
            }
            for (dot in 0..7) for (column in 3..5) {
                val pixel = bitmap.getPixel(column * w + (1 + dot % 2 * 2) * w / 4, 3 * h + (1 + dot / 2 * 2) * h / 8)
                assertEquals(column == 5 || column == 3 && dot == 0 || column == 4 && dot == 7, pixel != bg)
            }
        }
    }

    @Test fun mixedWidthTextDoesNotMoveFollowingColumns() {
        val frame = frame("A漢e\u0301│B\r\nA界\uFE00x│B\r\nA𝚊éz│B\r\nAxyz│B", 6, 4)
        assertTrue(grid.visibleText().startsWith("A漢e\u0301│B\nA界\uFE00x│B"))
        for (size in zoom) {
            grid.measure(size)
            val bitmap = render(frame)
            for (column in 1..3) {
                assertTrue((0 until grid.cellHeight).any { y ->
                    (0 until grid.cellWidth).any { x -> bitmap.getPixel(column * grid.cellWidth + x, y) != frame.background.toInt() }
                })
            }
            for (y in 0 until grid.cellHeight) for (x in 4 * grid.cellWidth until bitmap.width) {
                for (row in 0..2) assertEquals(bitmap.getPixel(x, y + grid.cellHeight * 3), bitmap.getPixel(x, y + grid.cellHeight * row))
            }
        }
    }

    @Test fun boldAndRegularAsciiStayAlignedAcrossLongRuns() {
        val columns = 80
        val row = "M".repeat(columns)
        val frame = frame("$row\r\n\u001b[1m$row", columns, 2)
        for (size in zoom) {
            grid.measure(size)
            val bitmap = render(frame)
            val w = grid.cellWidth
            val first = IntArray(w * bitmap.height)
            val last = IntArray(first.size)
            bitmap.getPixels(first, 0, w, 0, 0, w, bitmap.height)
            bitmap.getPixels(last, 0, w, bitmap.width - w, 0, w, bitmap.height)
            assertTrue(first.any { it != frame.background.toInt() })
            assertTrue("ASCII drift at $size px", first.contentEquals(last))
        }
    }
}
