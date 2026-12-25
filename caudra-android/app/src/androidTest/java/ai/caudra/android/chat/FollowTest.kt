package ai.caudra.android.chat

import ai.caudra.android.CaudraTheme
import android.os.SystemClock
import android.view.InputDevice
import android.view.MotionEvent
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.layout.LayoutCoordinates
import androidx.compose.ui.layout.onPlaced
import androidx.compose.ui.layout.positionInRoot
import androidx.compose.ui.unit.dp
import androidx.test.core.app.ActivityScenario
import androidx.test.platform.app.InstrumentationRegistry
import java.util.concurrent.CopyOnWriteArrayList
import kotlin.math.abs
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

private const val WAIT_MS = 5_000L
private const val FRAME_MS = 16L
private const val STEP = 12f

/** Reads where each drawn frame has the live reply, with real touches and frames: Compose's test clock hides a late correction. */
class FollowTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val paragraphs = mutableIntStateOf(30)
    private val later = mutableIntStateOf(0)
    private val running = mutableStateOf(true)
    private val tops = CopyOnWriteArrayList<Float>()
    private lateinit var scenario: ActivityScenario<ComponentActivity>
    private lateinit var list: LazyListState
    private var reply: LayoutCoordinates? = null
    private var down = 0L
    private var y = 0f

    @Before fun show() {
        scenario = ActivityScenario.launch(ComponentActivity::class.java)
        onMain { scenario.onActivity { it.setContent { CaudraTheme { Live() } } } }
        await("the reply") { tops.isNotEmpty() }
    }

    @After fun close() {
        touch(MotionEvent.ACTION_CANCEL)
        onMain { scenario.onActivity { it.setContent {} } }
        scenario.close()
    }

    @Composable
    private fun Live() {
        list = rememberLazyListState()
        val text = (1..paragraphs.intValue).joinToString("\n\n") { "Paragraph $it" }
        Box(Modifier.fillMaxSize().drawWithContent {
            list.layoutInfo
            reply?.takeIf { it.isAttached }?.let { tops += it.positionInRoot().y }
            drawContent()
        }) {
            ConversationList(list, running.value, { Text("Working", Modifier.height(48.dp)) }) {
                val newer = (later.intValue downTo 1).map { Message("later$it", Role.Agent, "Row $it") }
                items(newer + Message("live", Role.Agent, text), key = { it.key }) { entry ->
                    Box(if (entry.key == "live") Modifier.onPlaced { reply = it } else Modifier) { EntryRow(entry, { emptyList() }, false, {}, {}, streaming = entry.key == "live") }
                }
            }
        }
    }

    private fun onMain(block: () -> Unit) = instrumentation.runOnMainSync(block)

    private fun await(what: String, ready: () -> Boolean) {
        val end = SystemClock.uptimeMillis() + WAIT_MS
        while (!ready()) {
            assertTrue("Waited for $what", SystemClock.uptimeMillis() < end)
            Thread.sleep(FRAME_MS)
        }
    }

    private fun touch(action: Int): Boolean {
        if (action == MotionEvent.ACTION_DOWN) down = SystemClock.uptimeMillis()
        val event = MotionEvent.obtain(down, SystemClock.uptimeMillis(), action, 500f, y, 0).apply { source = InputDevice.SOURCE_TOUCHSCREEN }
        return instrumentation.uiAutomation.injectInputEvent(event, true).also { event.recycle() }
    }

    private fun drag(from: Float, step: Float, moves: Int, grow: Boolean) {
        y = from
        await("the touch") { touch(MotionEvent.ACTION_DOWN) }
        repeat(moves) { move ->
            y += step
            touch(MotionEvent.ACTION_MOVE)
            if (grow && move % 8 == 7) onMain { paragraphs.intValue++ }
            Thread.sleep(FRAME_MS)
        }
        repeat(10) { touch(MotionEvent.ACTION_MOVE); Thread.sleep(FRAME_MS) }
    }

    private fun moves() = tops.zipWithNext { before, after -> after - before }

    @Test fun aGrowingReplyNeverMovesAgainstTheReadersFinger() {
        onMain { list.dispatchRawDelta(900f) }
        await("the list to scroll") { list.canScrollBackward }
        Thread.sleep(200)
        tops.clear()
        drag(1700f, -STEP, 40, grow = true)
        assertTrue("Jumped up or down: ${moves()}", moves().size > 5 && moves().all { it <= 1f })
        tops.clear()
        touch(MotionEvent.ACTION_UP)
        drag(800f, STEP, 40, grow = true)
        assertTrue("Jumped up or down: ${moves()}", moves().size > 5 && moves().all { it >= -1f })
        touch(MotionEvent.ACTION_UP)
    }

    @Test fun scrollingUpLetsGoAndStoppingNearTheEndFollowsAgain() {
        drag(800f, STEP, 8, grow = false)
        touch(MotionEvent.ACTION_UP)
        assertTrue("Let go", list.canScrollBackward)
        val held = tops.last()
        repeat(4) { onMain { paragraphs.intValue++ }; Thread.sleep(100) }
        assertEquals(held, tops.last(), 1f)
        assertTrue("Still let go", list.canScrollBackward)

        onMain { list.requestScrollToItem(1, 100) }
        await("the row near the end") { list.firstVisibleItemIndex == 1 }
        drag(1700f, -STEP, 6, grow = false)
        assertTrue("Not at the end yet", list.canScrollBackward)
        touch(MotionEvent.ACTION_UP)
        await("the end") { !list.canScrollBackward }
        onMain { paragraphs.intValue += 3 }
        Thread.sleep(200)
        assertTrue("Follows the end", !list.canScrollBackward)
    }

    @Test fun newRowsLeaveAReaderJustOffTheEndInPlace() {
        onMain { list.dispatchRawDelta(20f) }
        await("the list to scroll") { list.canScrollBackward }
        Thread.sleep(200)
        assertEquals(0, list.firstVisibleItemIndex)
        tops.clear()
        repeat(3) { onMain { later.intValue++ }; Thread.sleep(100) }
        assertTrue("Jumped: ${moves()}", tops.isNotEmpty() && moves().all { abs(it) <= 1f })
        assertTrue("Still let go", list.canScrollBackward)
    }

    @Test fun aTurnThatEndsTakesAReaderJustOffTheEndToTheEnd() {
        onMain { list.dispatchRawDelta(60f) }
        await("the list to scroll") { list.canScrollBackward }
        onMain { running.value = false }
        await("the end") { !list.canScrollBackward }
    }

    @Test fun aFingerThatSlipsBackStaysLetGo() {
        drag(800f, STEP, 8, grow = false)
        y -= 2f
        touch(MotionEvent.ACTION_MOVE)
        touch(MotionEvent.ACTION_UP)
        Thread.sleep(500)
        assertTrue("Still let go", list.canScrollBackward)
    }
}
