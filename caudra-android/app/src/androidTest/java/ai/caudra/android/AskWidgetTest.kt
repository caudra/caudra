package ai.caudra.android

import android.appwidget.AppWidgetManager
import android.view.View
import android.view.View.MeasureSpec.EXACTLY
import android.view.View.MeasureSpec.makeMeasureSpec
import android.widget.FrameLayout
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

private const val MIN_TARGET_DP = 48

class AskWidgetTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val app = instrumentation.targetContext

    @Test fun theNarrowestWidgetKeepsEveryTarget() = instrumentation.runOnMainSync {
        val info = AppWidgetManager.getInstance(app).installedProviders.single { it.provider.className == AskWidget::class.java.name }
        val density = app.resources.displayMetrics.density
        val widget = AskWidget().views(app).apply(app, FrameLayout(app))
        widget.measure(makeMeasureSpec(info.minResizeWidth, EXACTLY), makeMeasureSpec(info.minHeight, EXACTLY))
        widget.layout(0, 0, widget.measuredWidth, widget.measuredHeight)
        val ask = widget.findViewById<View>(android.R.id.background)
        val repeat = widget.findViewById<View>(R.id.repeat)
        val incognito = widget.findViewById<View>(R.id.incognito)
        assertEquals("New session like the last one", repeat.contentDescription)
        assertEquals("New incognito chat", incognito.contentDescription)
        for (target in listOf(ask, repeat, incognito)) {
            assertTrue(target.hasOnClickListeners())
            assertTrue(target.height >= MIN_TARGET_DP * density)
        }
        assertTrue(ask.width - repeat.width - incognito.width >= MIN_TARGET_DP * density)
    }
}
