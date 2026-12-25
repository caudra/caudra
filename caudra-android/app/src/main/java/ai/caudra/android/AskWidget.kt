package ai.caudra.android

import android.app.PendingIntent
import android.appwidget.AppWidgetManager
import android.appwidget.AppWidgetProvider
import android.content.Context
import android.widget.RemoteViews

private const val NEW_SESSION_REQUEST = 1
private const val INCOGNITO_REQUEST = 2
private const val REPEAT_REQUEST = 3

class AskWidget : AppWidgetProvider() {
    override fun onUpdate(context: Context, manager: AppWidgetManager, ids: IntArray) = manager.updateAppWidget(ids, views(context))

    internal fun views(context: Context): RemoteViews {
        fun open(id: String, request: Int) = PendingIntent.getActivity(context, request, context.shortcutIntent(id), PendingIntent.FLAG_IMMUTABLE)
        return RemoteViews(context.packageName, R.layout.ask_widget).apply {
            setOnClickPendingIntent(android.R.id.background, open(NEW_SESSION, NEW_SESSION_REQUEST))
            setOnClickPendingIntent(R.id.repeat, open(REPEAT, REPEAT_REQUEST))
            setOnClickPendingIntent(R.id.incognito, open(INCOGNITO, INCOGNITO_REQUEST))
        }
    }
}
