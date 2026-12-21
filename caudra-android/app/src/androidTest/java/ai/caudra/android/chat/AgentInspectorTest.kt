package ai.caudra.android.chat

import ai.caudra.android.CaudraTheme
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertTouchWidthIsEqualTo
import androidx.compose.ui.test.assertWidthIsAtLeast
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.hasAnySibling
import androidx.compose.ui.test.hasContentDescription
import androidx.compose.ui.test.hasScrollToIndexAction
import androidx.compose.ui.test.hasSetTextAction
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.swipeLeft
import androidx.compose.ui.unit.dp
import androidx.test.espresso.Espresso.pressBack
import androidx.test.platform.app.InstrumentationRegistry
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

private const val READER = "Find callers"
private const val CHECKER = "Check results"
private const val INPUT = "Only direct callers"
private const val REDIRECT_ACTION = "Interrupt and redirect"
private const val STOP_ACTION = "Stop agent"
private const val ACTIONS = "Agent actions"
private const val ROOT = "parent"

class AgentInspectorTest {
    @get:Rule val ui = createComposeRule()
    private val controller = ChatController(object : ChatLink {
        override suspend fun fresh(path: String, body: JSONObject): String = error(path)
        override suspend fun request(method: String, path: String, body: JSONObject?): String = error(method)
        override suspend fun socket(path: String, protocols: List<String>, listener: WebSocketListener): WebSocket = error(path)
    }, null, Outbox(InstrumentationRegistry.getInstrumentation().targetContext.cacheDir, "agent-test"))
    private val work = controller.children
    private val requests = mutableListOf<Pair<String, JSONObject>>()
    private val parent = mutableStateOf(ChatState(Phase.Ready, sessionId = ROOT, entries =
        List(25) { Message("m$it", Role.Agent, "Reply $it") } + ToolCall("tool:read", READER, "other", ToolStatus.Running, tool = "task")))

    @After fun close() = ui.runOnIdle { controller.close() }

    private fun attach() {
        ui.runOnUiThread {
            work.attach(ChildRpc { method, params ->
                requests.add(method to params)
                when (method) {
                    TASK_GUIDE -> JSONObject().put("taskId", params.getString("taskId")).put("state", "running")
                        .put("guidance", if (params.getBoolean("interrupt")) "replacing" else "queued")
                    SUBAGENT_CANCEL -> JSONObject().put("outcome", "stopped")
                    else -> error(method)
                }
            }, ROOT)
            work.ready(listOf(GUIDE_FEATURE))
            listOf("read" to READER, "check" to CHECKER).forEachIndexed { index, (id, name) ->
                work.receive(SUBAGENT_SPAWNED, JSONObject().put("sessionId", ROOT).put("subagentId", id)
                    .put("childSessionId", "$ROOT/$id").put("parentSessionId", ROOT).put("parentToolCallId", id)
                    .put("description", name).put("parentPromptId", "turn").put("startedAt", index + 10))
                work.receive(SESSION_UPDATE, JSONObject().put("sessionId", "$ROOT/$id").put("update", JSONObject()
                    .put("sessionUpdate", "agent_message_chunk").put("messageId", "m1")
                    .put("content", JSONObject().put("type", "text").put("text", "Working on **$name**"))))
            }
            work.flush()
        }
    }

    private fun show() {
        attach()
        ui.setContent { CaudraTheme {
            val list = rememberLazyListState()
            val children by work.state.collectAsState()
            var opened by remember { mutableStateOf<AgentInspection?>(null) }
            val actions = Delegations(children, ROOT) { opened = AgentInspection(it, list) }
            CompositionLocalProvider(LocalDelegations provides actions) {
                Box(Modifier.height(350.dp)) { Conversation(parent.value, list, false, {}, {}, {}) { emptyList() } }
            }
            opened?.let { view -> AgentInspector(view, children, parent.value, controller) {
                view.restore(list, parent.value.entries)
                opened = null
            } }
        } }
    }

    @Test fun narrowChatOpensRunningWorkWithoutLosingControlsOrTheParentDraft() {
        attach()
        val shell = ToolCall("tool:build", "Build", "execute", ToolStatus.Running, "Compiling", previewOnly = true, tool = "shell", script = "cargo build")
        fun reply(end: Int) = Message("agent:live", Role.Agent, (1..end).joinToString("\n\n") { "Paragraph $it" })
        val entries = parent.value.entries + shell
        ui.runOnUiThread {
            controller.side.features = listOf("btw")
            parent.value = parent.value.copy(running = true, entries = entries + reply(40), controls = ChatControls(emptyList(), null, null))
        }
        ui.setContent { CaudraTheme {
            Box(Modifier.width(320.dp)) {
                Chat(parent.value, Draft(INPUT), {}, emptyList(), {}, controller, project = null, onBack = {}, queue = {},
                    handoff = null, startPrivate = null, onReview = null, onNext = {}, onSwitch = null, session = null, presented = null) {}
            }
        } }
        ui.onNodeWithContentDescription("Session controls").assertWidthIsAtLeast(48.dp)
        ui.onNodeWithText("Elevated").assertIsDisplayed()
        ui.onNodeWithContentDescription("Next waiting").assertTouchWidthIsEqualTo(48.dp)
        ui.onNodeWithContentDescription("Side question").assertTouchWidthIsEqualTo(48.dp)
        ui.onNode(hasScrollToIndexAction()).performTouchInput {
            down(Offset(centerX, height / 5f))
            moveBy(Offset(0f, height / 3f))
            advanceEventTime(200)
            up()
        }
        ui.onNodeWithContentDescription("Jump to latest").assertIsDisplayed()
        val anchor = ui.onNodeWithText("Paragraph 31")
        val before = anchor.getUnclippedBoundsInRoot().top
        val button = ui.onNode(hasText("3 running") or hasContentDescription("3 running"))
        button.assertWidthIsAtLeast(48.dp).performClick()
        ui.onNodeWithText("Main chat").performClick()
        ui.onNodeWithText("Compiling").assertIsDisplayed()
        ui.onNodeWithText(CHECKER).performClick()
        ui.onNodeWithText("Working on $CHECKER").assertIsDisplayed()
        ui.runOnIdle { parent.value = parent.value.copy(entries = entries + reply(44)) }
        ui.onNodeWithContentDescription("Back to conversation").performClick()
        assertEquals(before, anchor.getUnclippedBoundsInRoot().top)
        ui.onNodeWithText(INPUT).assertIsDisplayed()
        button.performClick()
        ui.runOnIdle { parent.value = parent.value.copy(phase = Phase.Offline("Disconnected")) }
        button.assertDoesNotExist()
        ui.onNodeWithText("Running now").assertDoesNotExist()
    }

    @Test fun swipeKeepsGuidanceOnItsAgentAndBackRestoresTheReadingPosition() {
        show()
        val before = ui.onNodeWithText("Reply 24").getUnclippedBoundsInRoot().top
        ui.onNodeWithText(READER).performClick()
        ui.onNodeWithText("Working on $READER").assertIsDisplayed().performTouchInput { swipeLeft() }
        ui.onNodeWithText("Working on $CHECKER").assertIsDisplayed()
        ui.onNode(hasSetTextAction()).performTextInput(INPUT)
        ui.onNodeWithContentDescription("Previous agent").performClick()
        ui.onNodeWithText(INPUT).assertDoesNotExist()
        ui.onNodeWithContentDescription("Next agent").performClick()
        ui.onNodeWithText(INPUT).assertIsDisplayed()
        ui.onNodeWithContentDescription("Send guidance").performClick()
        ui.runOnIdle {
            val (method, params) = requests.single()
            assertEquals(TASK_GUIDE, method)
            assertEquals(ROOT, params.getString("sessionId"))
            assertEquals("check", params.getString("taskId"))
            assertFalse(params.getBoolean("interrupt"))
            assertEquals(INPUT, params.getString("message"))
            parent.value = parent.value.copy(entries = parent.value.entries + Message("new", Role.Agent, "Another reply"))
        }
        ui.onNodeWithContentDescription("Back to conversation").performClick()
        assertEquals(before, ui.onNodeWithText("Reply 24").getUnclippedBoundsInRoot().top)
    }

    @Test fun redirectAndStopRequireConfirmationAndNeverTargetTheParent() {
        show()
        ui.onNodeWithText(READER).performClick()
        ui.onNodeWithContentDescription(ACTIONS).performClick()
        ui.onNodeWithText(STOP_ACTION).performClick()
        ui.onNodeWithText("Cancel").performClick()
        ui.onNodeWithContentDescription(ACTIONS).performClick()
        ui.onNodeWithText(REDIRECT_ACTION).performClick()
        ui.runOnIdle { assertTrue(requests.isEmpty()) }
        ui.onNode(hasSetTextAction() and hasAnySibling(hasText("New instructions"))).performTextInput(INPUT)
        ui.onNodeWithText(REDIRECT_ACTION).performClick()
        ui.runOnIdle {
            val (method, params) = requests.single()
            assertEquals(TASK_GUIDE, method)
            assertTrue(params.getBoolean("interrupt"))
            assertEquals("read", params.getString("taskId"))
        }
        ui.onNodeWithContentDescription(ACTIONS).performClick()
        ui.onNodeWithText(STOP_ACTION).performClick()
        ui.runOnIdle { assertEquals(1, requests.size) }
        ui.onNodeWithText(STOP_ACTION).performClick()
        ui.runOnIdle {
            val (method, params) = requests.last()
            assertEquals(SUBAGENT_CANCEL, method)
            assertEquals("read", params.getString("subagentId"))
            assertEquals(ROOT, params.getString("sessionId"))
        }
        pressBack()
        ui.onNodeWithText("Reply 24").assertIsDisplayed()
    }
}
