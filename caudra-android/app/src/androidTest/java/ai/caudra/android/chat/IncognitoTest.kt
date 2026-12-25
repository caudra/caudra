package ai.caudra.android.chat

import ai.caudra.android.CaudraTheme
import ai.caudra.android.workspace.Place
import androidx.activity.ComponentActivity
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsFocused
import androidx.compose.ui.test.hasClickAction
import androidx.compose.ui.test.hasSetTextAction
import androidx.compose.ui.test.hasStateDescription
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createAndroidComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.swipeLeft
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.MainScope
import kotlinx.coroutines.cancel
import okhttp3.Protocol
import okhttp3.Request
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okio.ByteString
import org.json.JSONObject
import org.junit.After
import org.junit.Rule
import org.junit.Test

private const val INCOGNITO_PROTOCOL = "caudra.incognito"
private val PLACE = Place("app", "/project", "p")

private object Quiet : WebSocket {
    override fun request(): Request = Request.Builder().url("http://localhost/").build()
    override fun queueSize() = 0L
    override fun send(text: String) = true
    override fun send(bytes: ByteString) = true
    override fun close(code: Int, reason: String?) = true
    override fun cancel() = Unit
}

class IncognitoTest {
    @get:Rule val ui = createAndroidComposeRule<ComponentActivity>()
    private val scope = MainScope()
    private val connected = CompletableDeferred<WebSocketListener>()
    private val chat = PrivateChat(PrivateStart(PLACE, PrivateAccess(PRIVATE_STEPS), null), StartChoices({ null }, { _, _ -> }), scope, { _, path ->
        if (path.endsWith("/projects")) """[{"id":"p","root":"/project","name":"app"}]""" else """{"ticket":"once"}"""
    }) { _, _, listener -> Quiet.also { connected.complete(listener) } }

    @After fun close() = scope.cancel()

    private fun session(update: String) = push("""{"type":"session","update":$update}""")

    private fun push(text: String) = ui.runOnIdle { connected.getCompleted().onMessage(Quiet, text) }

    private fun call(id: String, tool: String, title: String, input: String = "{}") = session(
        """{"sessionUpdate":"tool_call","toolCallId":"$id","title":"$title","status":"in_progress","rawInput":$input,"_meta":{"caudra":{"toolName":"$tool"}}}""")

    private fun done(id: String, output: String) = session(
        """{"sessionUpdate":"tool_call_update","toolCallId":"$id","status":"completed","_meta":{"caudra":{"output":$output}}}""")

    @Test fun anEmptyChatIsReadyForTyping() {
        ui.setContent { CaudraTheme { Incognito(chat) {} } }
        ui.waitForIdle()
        ui.onNode(hasSetTextAction()).assertIsFocused()
    }

    @Test fun toolCallsLookAsTheyDoInRegularChats() {
        ui.setContent { CaudraTheme { Incognito(chat) {} } }
        ui.runOnIdle {
            chat.draft("Where is **main**?")
            chat.send()
            WindowCompat.getInsetsController(ui.activity.window, ui.activity.window.decorView).hide(WindowInsetsCompat.Type.ime())
        }
        ui.waitUntil(5_000) { connected.isCompleted }
        ui.runOnIdle {
            connected.getCompleted().onOpen(Quiet, Response.Builder().request(Quiet.request()).protocol(Protocol.HTTP_1_1).code(101).message("")
                .header("Sec-WebSocket-Protocol", INCOGNITO_PROTOCOL).build())
        }
        session("""{"sessionUpdate":"agent_thought_chunk","messageId":"t","content":{"type":"text","text":"Search first."}}""")
        call("r", "file_read", "src/main.rs")
        ui.onNode(hasText("Reading src/main.rs") and hasStateDescription("Running")).assertIsDisplayed()
        done("r", """{"ReadCode":{"path":"src/main.rs","start_line":7,"lines":["fn main() {","    println!(\"Hello\");","}"],"total_lines":9}}""")
        call("s", "shell", "git status", """{"command":"git status --short"}""")
        push("""{"type":"event","notification":{"sessionId":"incognito","runId":null,"event":{"type":"shellOutput","toolCallId":"s","tail":" M src/main.rs\n","lines":1}}}""")
        done("s", """{"Shell":{"stdout":" M src/main.rs\n","stderr":"","exit_code":0,"relative_workdir":"."}}""")
        call("b", "batch", "2 calls")
        done("b", """{"Batch":{"text":"","entries":[{"tool":"file_grep","summary":"Hello","status":"Success"},{"tool":"file_read","summary":"gone.rs","status":"Error"}]}}""")
        session("""{"sessionUpdate":"agent_message_chunk","messageId":"m","content":{"type":"text","text":"It is in [main](https://example.com), at line **7**."}}""")
        push("""{"type":"done","answer":"It is in main.","items":[]}""")
        ui.onNodeWithText("It is in main, at line 7.").assertIsDisplayed()
        val read = hasText("Read src/main.rs") and hasClickAction()
        ui.onNode(read).performScrollTo().performClick()
        ui.onNodeWithText("fn main() {").performScrollTo().assertIsDisplayed()
        ui.onNode(read).performTouchInput { swipeLeft() }
        ui.onNodeWithText("More").performClick()
        ui.onNodeWithText("Execution details").assertIsDisplayed()
        ui.onNodeWithText("Review passages").assertDoesNotExist()
    }
}
