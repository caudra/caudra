package ai.caudra.android

import android.Manifest
import android.appwidget.AppWidgetManager
import android.content.Intent
import android.service.quicksettings.TileService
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

    @Test fun theSystemOffersTheAssistantTheTextMenuAndTheTile() {
        val packages = app.packageManager
        val assist = Intent(Intent.ACTION_ASSIST).setPackage(app.packageName)
        assertEquals(MainActivity::class.java.name, packages.resolveActivity(assist, 0)?.activityInfo?.name)
        val text = Intent(Intent.ACTION_PROCESS_TEXT).setType("text/plain").setPackage(app.packageName)
        val menu = packages.queryIntentActivities(text, 0).single()
        assertEquals("Ask Caudra", menu.loadLabel(packages).toString())
        assertEquals(AskTextActivity::class.java.name, menu.activityInfo.name)
        val tile = Intent(TileService.ACTION_QS_TILE).setPackage(app.packageName)
        assertEquals(Manifest.permission.BIND_QUICK_SETTINGS_TILE, packages.queryIntentServices(tile, 0).single().serviceInfo.permission)
    }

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
