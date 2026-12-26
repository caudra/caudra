package ai.caudra.android.chat

import android.content.ActivityNotFoundException
import android.content.Intent
import android.speech.RecognizerIntent
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.platform.LocalContext

/** Opens the phone's own speech recognition, which passes on what it [heard]. Null when the phone has none. */
@Composable
internal fun rememberDictation(failed: (String) -> Unit, heard: (String) -> Unit): (() -> Unit)? {
    val context = LocalContext.current
    val request = remember {
        Intent(RecognizerIntent.ACTION_RECOGNIZE_SPEECH).putExtra(RecognizerIntent.EXTRA_LANGUAGE_MODEL, RecognizerIntent.LANGUAGE_MODEL_FREE_FORM)
    }
    val recognizer = rememberLauncherForActivityResult(ActivityResultContracts.StartActivityForResult()) { result ->
        result.data?.getStringArrayListExtra(RecognizerIntent.EXTRA_RESULTS)?.firstOrNull()?.takeIf(String::isNotBlank)?.let(heard)
    }
    val available = remember(context) { request.resolveActivity(context.packageManager) != null }
    return if (!available) null else ({
        try {
            recognizer.launch(request)
        } catch (_: ActivityNotFoundException) {
            failed("This phone has no speech recognition.")
        }
    })
}
