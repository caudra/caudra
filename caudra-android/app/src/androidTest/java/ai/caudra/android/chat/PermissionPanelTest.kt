package ai.caudra.android.chat

import ai.caudra.android.CaudraTheme
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.height
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.ProgressBarRangeInfo
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.hasProgressBarRangeInfo
import androidx.compose.ui.test.hasScrollAction
import androidx.compose.ui.test.hasSetTextAction
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.swipeUp
import androidx.compose.ui.unit.dp
import androidx.test.platform.app.InstrumentationRegistry
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import org.json.JSONArray
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test

class PermissionPanelTest {
    @get:Rule val ui = createComposeRule()
    private val controller = ChatController(object : ChatLink {
        override suspend fun fresh(path: String, body: JSONObject): String = error(path)
        override suspend fun request(method: String, path: String, body: JSONObject?): String = error(method)
        override suspend fun socket(path: String, protocols: List<String>, listener: WebSocketListener): WebSocket = error(path)
    }, null, Outbox(InstrumentationRegistry.getInstrumentation().targetContext.cacheDir, "test"))

    @After fun close() = controller.close()

    private fun ask(command: String, targets: Boolean = true): PermissionAsk {
        val meta = JSONObject().put("permissionTool", "shell")
        if (targets) meta.put("permissionTargets", JSONArray().put(JSONObject()
            .put("kind", "command").put("access", "execute").put("target", command)))
        val call = JSONObject().put("title", "shell").put("rawInput", JSONObject().put("command", command))
            .put("_meta", JSONObject().put("caudra", meta))
        val options = JSONArray("""[{"kind":"allow_once","optionId":"once","name":"Allow once"},{"kind":"allow_always","optionId":"always","name":"Always allow"}]""")
        val params = JSONObject().put("sessionId", "s").put("toolCall", call).put("options", options)
        return parseAsk(Inbound.Request(RpcId.Number(7), REQUEST_PERMISSION, params)) as PermissionAsk
    }

    @Test fun aRunningTurnIsNotASettingsRequest() {
        val choices = listOf(ControlChoice("first", "First", null), ControlChoice("second", "Second", null))
        val model = ControlOption(MODEL_OPTION, "Model", null, "first", listOf(ControlGroup(null, choices, null)), null)
        val controls = ChatControls(listOf(model), null, null)
        val running = ChatState(Phase.Ready, "s", running = true, controls = controls)
        val state = mutableStateOf(running)
        ui.setContent { CaudraTheme {
            ControlsSheet(controls, state.value, {}, { id, value ->
                assertEquals(MODEL_OPTION, id)
                assertEquals("second", value)
                state.value = running.copy(configuring = true)
            })
        } }
        val spinner = ui.onNode(hasProgressBarRangeInfo(ProgressBarRangeInfo.Indeterminate))
        spinner.assertDoesNotExist()
        ui.onNodeWithText("Model").assertIsEnabled().performClick()
        ui.onNodeWithText("Second").performClick()
        spinner.assertIsDisplayed()
        ui.runOnIdle { state.value = running }
        spinner.assertDoesNotExist()
    }

    @Test fun skippingAnAnswerNeedsReviewAndCustomAnswersClearSinglePicks() {
        val params = JSONObject("""{"sessionId":"s","question":{"questions":[{"question":"Which region?","options":[{"label":"Europe"}]}]}}""")
        val request = parseAsk(Inbound.Request(RpcId.Number(8), NATIVE_QUESTION, params))!!
        ui.setContent { CaudraTheme { AskPanel(request, 1, controller) } }
        ui.onNodeWithText("Review answers").performClick()
        ui.onNodeWithText("No answer").assertIsDisplayed()
        ui.onNodeWithText("Keep editing").performClick()
        ui.onNodeWithText("Europe").performClick()
        ui.onNodeWithText("Other answer").assertDoesNotExist()
        ui.onNodeWithText("Write another answer").performClick()
        ui.onNodeWithText("Other answer").performTextInput("Asia")
        ui.onNodeWithText("Send answer").assertIsEnabled()
        ui.onNodeWithText("Europe").performClick()
        ui.onNodeWithText("Asia").assertDoesNotExist()
    }

    @Test fun questionActionsStayPinnedAndNotesDoNotSkipReview() {
        val options = JSONArray()
        repeat(12) { options.put(JSONObject().put("label", "Choice $it")) }
        val question = JSONObject().put("header", "Web packages").put("question", "Run `bun install`?").put("options", options)
        val params = JSONObject().put("sessionId", "s").put("question", JSONObject().put("questions", JSONArray().put(question)))
        val request = parseAsk(Inbound.Request(RpcId.Number(9), NATIVE_QUESTION, params))!!
        ui.setContent { CaudraTheme { Box(Modifier.height(380.dp)) { AskPanel(request, 1, controller) } } }
        ui.onNodeWithText("Web packages").assertIsDisplayed()
        ui.onNodeWithText("The agent asks").assertDoesNotExist()
        ui.onNodeWithText("Run bun install?").assertIsDisplayed()
        ui.onNodeWithText("Choice 0").performClick()
        val send = ui.onNodeWithText("Send answer").assertIsDisplayed().assertIsNotEnabled()
        val bottom = send.getUnclippedBoundsInRoot().bottom
        ui.onNodeWithText("Add note").performClick()
        ui.onNode(hasSetTextAction()).performTextInput("Only for this project")
        ui.onNodeWithText("Save").performClick()
        ui.onNodeWithText("Edit note").assertIsDisplayed()
        send.assertIsNotEnabled()
        repeat(4) { ui.onNode(hasScrollAction()).performTouchInput { swipeUp() } }
        ui.onNodeWithText("Only for this project").assertIsDisplayed()
        send.assertIsDisplayed().assertIsEnabled()
        assertEquals(bottom, send.getUnclippedBoundsInRoot().bottom)
    }

    @Test fun replacementRequiresFreshScrollAndConfirmation() {
        val request = mutableStateOf(ask("pwd"))
        ui.setContent { CaudraTheme { Box(Modifier.height(480.dp)) { AskPanel(request.value, 1, controller) } } }
        ui.onNodeWithText("Allow once").assertIsEnabled()
        ui.onNodeWithText("Always allow").performClick()
        ui.onNodeWithText("Confirm: Always allow").assertIsDisplayed()
        ui.runOnIdle { request.value = ask(List(28) { "echo line $it" }.joinToString("\n")) }
        ui.onNodeWithText("Confirm: Always allow").assertDoesNotExist()
        ui.onNodeWithText("Allow once").assertIsDisplayed().assertIsNotEnabled()
        ui.onNodeWithText("Deny").assertIsDisplayed().assertIsEnabled()
        repeat(4) { ui.onNode(hasScrollAction()).performTouchInput { swipeUp() } }
        ui.onNodeWithText("Allow once").assertIsEnabled()
        ui.runOnIdle { request.value = ask("pwd", targets = false) }
        ui.onNodeWithText("Allow once").assertDoesNotExist()
        ui.onNodeWithText("Always allow").assertDoesNotExist()
        ui.onNodeWithText("Deny").assertIsEnabled()
    }
}
