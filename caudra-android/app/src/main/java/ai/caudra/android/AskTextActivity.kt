package ai.caudra.android

import android.app.Activity
import android.content.Intent
import android.os.Bundle

/**
 * Takes the text selected in another app to the app's own task. That app asks for a result, which would
 * otherwise open a second [MainActivity] in its task.
 */
class AskTextActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // Incognito text must not reach a saved draft.
        if (referrer?.host == packageName) return finish()
        val text = intent.getCharSequenceExtra(Intent.EXTRA_PROCESS_TEXT)?.toString()
        startActivity(shortcutIntent(NEW_SESSION).putExtra(Intent.EXTRA_PROCESS_TEXT, text).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
        finish()
    }
}
