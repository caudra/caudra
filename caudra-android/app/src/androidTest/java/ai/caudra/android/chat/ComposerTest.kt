package ai.caudra.android.chat

import ai.caudra.android.CaudraTheme
import ai.caudra.android.workspace.Place
import android.app.Activity
import android.content.Intent
import android.speech.RecognizerIntent
import androidx.activity.compose.LocalActivityResultRegistryOwner
import androidx.activity.result.ActivityResultRegistry
import androidx.activity.result.ActivityResultRegistryOwner
import androidx.activity.result.contract.ActivityResultContract
import androidx.compose.foundation.layout.Column
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.hasSetTextAction
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.test.performTextReplacement
import androidx.core.app.ActivityOptionsCompat
import androidx.test.platform.app.InstrumentationRegistry
import java.io.File
import java.util.UUID
import kotlinx.coroutines.flow.filterNotNull
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Rule
import org.junit.Test

class ComposerTest {
    @get:Rule val ui = createComposeRule()

    @Test fun commandsAndFilesEditTheDraftButNeverSend() {
        val side = SideConversation().apply { features = listOf("btw", "btw/catchUp") }
        val state = ChatState(Phase.Ready, "session", place = Place("App", "/app", "project"), queueReady = true)
        val draft = mutableStateOf(Draft())
        val files = ComposerFiles(null) { """["docs/Release notes.md"]""" }
        ui.setContent { CaudraTheme {
            Column {
                Composer(draft.value, { draft.value = it }, state, files, side, { error("Sent") }, { error("Queued") }, { error("Stopped") })
            }
        } }
        val field = ui.onNode(hasSetTextAction())
        field.performClick().performTextInput("/b")
        ui.onNodeWithText("/btw · Ask on the side").performClick()
        field.performTextInput("What changed?")
        ui.runOnIdle { assertEquals("/btw What changed?", draft.value.text) }
        field.performTextReplacement("Check @Rel")
        ui.waitUntil(5000) { ui.onAllNodesWithText("docs/Release notes.md").fetchSemanticsNodes().isNotEmpty() }
        ui.onNodeWithText("docs/Release notes.md").performClick()
        ui.runOnIdle { assertEquals(Draft("Check @\"docs/Release notes.md\" "), draft.value) }
    }

    @Test fun dictationFillsAnEmptyDraftAndMakesRoomForSend() {
        val state = ChatState(Phase.Ready, "session", place = Place("App", "/app", "project"), queueReady = true)
        val draft = mutableStateOf(Draft())
        val recognizer = object : ActivityResultRegistry(), ActivityResultRegistryOwner {
            override val activityResultRegistry get() = this
            override fun <I, O> onLaunch(requestCode: Int, contract: ActivityResultContract<I, O>, input: I, options: ActivityOptionsCompat?) {
                assertEquals(RecognizerIntent.ACTION_RECOGNIZE_SPEECH, (input as Intent).action)
                dispatchResult(requestCode, Activity.RESULT_OK, Intent().putStringArrayListExtra(RecognizerIntent.EXTRA_RESULTS, arrayListOf("fix the build")))
            }
        }
        ui.setContent { CaudraTheme {
            CompositionLocalProvider(LocalActivityResultRegistryOwner provides recognizer) {
                Column { Composer(draft.value, { draft.value = it }, state, null, SideConversation(), { error("Sent") }, { error("Queued") }, { error("Stopped") }) }
            }
        } }
        ui.onNodeWithContentDescription("Send").assertDoesNotExist()
        ui.onNodeWithContentDescription("Dictate").performClick()
        ui.runOnIdle { assertEquals("fix the build", draft.value.text) }
        ui.onNodeWithContentDescription("Send").assertIsEnabled()
        ui.onNodeWithContentDescription("Dictate").assertDoesNotExist()
    }

    @Test fun encryptedDraftAndFileReopenInAFreshStoreAndForgetErasesThem() = runBlocking {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val server = UUID.randomUUID().toString()
        val file = File(app.noBackupFilesDir, "drafts-$server.v1")
        val draft = Draft("Check this before release", listOf(readAttachment("notes.txt", "example".byteInputStream())))
        val route = "self/session"
        val first = DraftStore(SealedRows(app, "drafts-$server.v1"))
        try {
            first[route] = draft
            first.flush().join()
            assertFalse(file.readBytes().decodeToString().contains(draft.text))
            val second = DraftStore(SealedRows(app, "drafts-$server.v1"))
            try {
                assertEquals(setOf(route), second.saved.filterNotNull().first())
                assertEquals(draft, second[route])
            } finally {
                second.forget()
            }
            assertFalse(file.exists())
        } finally {
            first.forget()
        }
    }
}
