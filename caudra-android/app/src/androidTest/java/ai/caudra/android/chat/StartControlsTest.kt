package ai.caudra.android.chat

import ai.caudra.android.CaudraTheme
import ai.caudra.android.workspace.Place
import android.view.WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE
import androidx.activity.ComponentActivity
import androidx.activity.enableEdgeToEdge
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.width
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsFocused
import androidx.compose.ui.test.hasSetTextAction
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.dp
import androidx.test.platform.app.InstrumentationRegistry
import kotlinx.coroutines.MainScope
import kotlinx.coroutines.cancel
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import org.json.JSONObject
import org.junit.Assert.assertTrue
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test

private const val CATALOG = """{"defaultModel":"a/one","models":[
    {"id":"a/one","name":"One","providerName":"A","efforts":["low","high"],"defaultEffort":"low"},{"id":"b/two","name":"Two","providerName":"B","efforts":["max"]}]}"""
private val project = Place("app", "/project", "p")

class StartControlsTest {
    @get:Rule val ui = createAndroidComposeRule<ComponentActivity>()
    private val scope = MainScope()
    private val stored = mutableMapOf<String, String?>()
    private val choices = StartChoices(stored::get, stored::set)
    private val models = ModelCatalog.parse(JSONObject(CATALOG))
    private val controller = ChatController(object : ChatLink {
        override suspend fun fresh(path: String, body: JSONObject): String = error(path)
        override suspend fun request(method: String, path: String, body: JSONObject?): String = error(method)
        override suspend fun socket(path: String, protocols: List<String>, listener: WebSocketListener): WebSocket = error(path)
    }, null, Outbox(InstrumentationRegistry.getInstrumentation().targetContext.cacheDir, "test"))

    @After fun close() {
        controller.close()
        scope.cancel()
    }

    private fun choose(option: String, choice: String) {
        ui.onNodeWithContentDescription("Session controls").performClick()
        ui.onNodeWithText(option).performClick()
        ui.onNodeWithText(choice).performScrollTo().performClick()
    }

    @Test fun aNarrowHeaderOffersArtifactsOnceTheChatHoldsOne() {
        val media = ShownMedia("file:notes.md", MediaKind.Markdown, "notes.md", MediaRole.Made, null, MediaView.ProjectFile("notes.md"))
        val state = mutableStateOf(ChatState(Phase.Ready, title = "Fix the release build", sessionId = "ses_1", entries = listOf(Message("user:1", Role.User, "Hello"))))
        var opened = false
        ui.setContent { CaudraTheme {
            Box(Modifier.width(360.dp)) {
                Chat(state.value, Draft(), {}, emptyList(), {}, controller, project = "caudra", onBack = {}, queue = {},
                    handoff = null, startPrivate = null, onReview = {}, onNext = null, onSwitch = {}, session = null, presented = null,
                    onArtifacts = { opened = true }) {}
            }
        } }
        ui.onNodeWithContentDescription(ARTIFACTS).assertDoesNotExist()
        ui.runOnIdle { state.value = state.value.copy(entries = state.value.entries + ToolCall("tool:1", "Write", "edit", ToolStatus.Done, media = listOf(media))) }
        ui.onNodeWithText("Fix the release build").assertIsDisplayed()
        ui.onNodeWithContentDescription(ARTIFACTS).performClick()
        ui.runOnIdle { assertTrue(opened) }
    }

    @Test fun aNewSessionShowsWhatItStartsWithBeforeItExists() {
        val state = ChatState(Phase.Ready, places = listOf(project), place = project, start = choices.controls("self", models))
        ui.setContent { CaudraTheme {
            Box(Modifier.width(320.dp)) {
                Chat(state, Draft(), {}, emptyList(), {}, controller, project = null, onBack = {}, queue = {},
                    handoff = null, startPrivate = {}, onReview = null, onNext = null, onSwitch = null, session = null, presented = null) {}
            }
        } }
        ui.onNodeWithText("One · low · Permissions: Default").assertIsDisplayed()
        ui.onNodeWithContentDescription("Session controls").performClick()
        for (option in listOf("Model", "Effort", "Permissions")) ui.onNodeWithText(option).assertIsEnabled()
    }

    @Test fun typingStartsOnceTheProjectIsKnown() {
        val state = mutableStateOf(ChatState(Phase.Connecting))
        var started = 0
        val typing = mutableStateOf<(() -> Unit)?>(null)
        typing.value = {
            started++
            typing.value = null
        }
        ui.setContent { CaudraTheme {
            Chat(state.value, Draft(), {}, emptyList(), {}, controller, project = null, onBack = {}, queue = {},
                handoff = null, startPrivate = null, onReview = null, onNext = null, onSwitch = null, session = null, presented = null, typing = typing.value) {}
        } }
        ui.runOnIdle { assertEquals(0, started) }
        state.value = ChatState(Phase.Connecting, places = listOf(project), place = project)
        ui.waitForIdle()
        ui.onNode(hasSetTextAction()).assertIsFocused()
        assertEquals(1, started)
    }

    @Test fun incognitoRemembersModelEffortAndConfirmedPermissions() {
        val scale = mutableStateOf(1f)
        val chat = PrivateChat(PrivateStart(project, PrivateAccess(2, yolo = true), models), choices, scope,
            { method, _ -> error(method) }, { path, _, _ -> error(path) })
        ui.runOnUiThread {
            ui.activity.enableEdgeToEdge()
            ui.activity.window.setSoftInputMode(SOFT_INPUT_ADJUST_RESIZE)
        }
        ui.setContent { CaudraTheme {
            CompositionLocalProvider(LocalDensity provides Density(LocalDensity.current.density, scale.value)) { Incognito(chat) {} }
        } }
        ui.onNodeWithText("One · low · Permissions: Ask").assertIsDisplayed()
        choose("Model", "Two")
        ui.runOnIdle { assertEquals("b/two", chat.state.value.controls?.option(MODEL_OPTION)?.current) }
        scale.value = 2f
        ui.waitForIdle()
        ui.onNodeWithText("Effort").performScrollTo().performClick()
        ui.onNodeWithText("max").performScrollTo().performClick()
        ui.onNodeWithText("Permissions").performScrollTo().performClick()
        ui.onNodeWithText("YOLO").performScrollTo().performClick()
        ui.runOnIdle { assertEquals(false, chat.state.value.yolo) }
        ui.onNodeWithText("Use YOLO").performClick()
        ui.runOnIdle { assertEquals(true, chat.state.value.yolo) }
        assertEquals(false, choices.controls("self", models).elevated)
    }
}
