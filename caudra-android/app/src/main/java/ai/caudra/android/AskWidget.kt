package ai.caudra.android

import android.appwidget.AppWidgetManager
import android.appwidget.AppWidgetProvider
import android.content.Context
import android.widget.RemoteViews

class AskWidget : AppWidgetProvider() {
    override fun onUpdate(context: Context, manager: AppWidgetManager, ids: IntArray) = manager.updateAppWidget(ids, views(context))

    internal fun views(context: Context) = RemoteViews(context.packageName, R.layout.ask_widget).apply {
        setOnClickPendingIntent(android.R.id.background, context.pendingShortcut(NEW_SESSION))
        setOnClickPendingIntent(R.id.repeat, context.pendingShortcut(REPEAT))
        setOnClickPendingIntent(R.id.incognito, context.pendingShortcut(INCOGNITO))
    }
}
