package ai.caudra.android.computers

import ai.caudra.android.review.Notice
import ai.caudra.android.review.Tone
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.ui.Modifier

private const val NOT_READY = "A session can start only while Caudra in this computer is connected and may use a model."

@Composable
internal fun NewSessionScreen(control: ComputerControl, place: String, back: () -> Unit) = ComputerPage(NEW_SESSION, back) {
    val form = control.sessions.draft
    val target = control.target
    val access = control.funding?.access
    LaunchedEffect(target) { control.readServers() }
    Column(Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(gutter), verticalArrangement = Arrangement.spacedBy(gutter)) {
        Muted(place)
        if (form == null || target == null || access == null) Notice(NOT_READY, tone = Tone.Warning)
        if (form == null) return@Column
        PromptField(form)
        ProblemField(FOLDER, form.folder, { form.folder = it }, FOLDER_INVALID.takeIf { form.directory == null }, !form.busy, FOLDER_HINT)
        if (access != null) TurnOptions(form, access, control.servers)
        RetentionChoices(form.retention, !form.busy) { form.retention = it }
        TurnRefusal(form)
        val ready = target != null && access != null && form.directory != null && form.prompt.isNotBlank() && !form.busy
        Button({ if (target != null && access != null) control.sessions.start(target, access, form) }, enabled = ready) {
            BusyLabel(START_SESSION, form.busy)
        }
    }
}
