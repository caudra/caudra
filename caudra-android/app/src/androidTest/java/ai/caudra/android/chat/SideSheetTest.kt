package ai.caudra.android.chat

import ai.caudra.android.CaudraTheme
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsFocused
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.hasSetTextAction
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTextInput
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

class SideSheetTest {
    @get:Rule val ui = createComposeRule()

    @Test fun formSuggestionNeedsAnExplicitApplyAndNeverEditsChat() {
        val params = JSONObject("""{"sessionId":"s","question":{"questions":[{"question":"Which region?","options":[{"label":"eu"}]}]}}""")
        val request = parseAsk(Inbound.Request(RpcId.Number(7), NATIVE_QUESTION, params)) as QuestionAsk
        val form = SideForm.from(request, source = false)!!
        val state = ChatState(phase = Phase.Ready, asks = listOf(request))
        val side = SideConversation().apply {
            features = listOf("btw", "btw/clarify", "btw/suggest", "btw/summarize")
            show(form)
            val reply = JSONObject().put("asideId", "1")
            accepted(SideQuestion("Why?", form = form), reply)
            receive(BTW_ENDED, reply.put("outcome", "answered").put("answer", "Location matters"))
        }
        var applied = false
        ui.setContent { CaudraTheme {
            if (side.open) SideSheet(side, state, ask = {
                assertEquals(SideAction.Suggest, it.action)
                assertEquals(form, it.form)
                val reply = JSONObject("""{"asideId":"2","outcome":"answered","answer":"Raw reply","suggestion":{"answers":[{"question":1,"pick":["eu"],"why":"Closest to users"}]}}""")
                side.accepted(it, reply)
                side.receive(BTW_ENDED, reply)
                true
            }, stop = {}, read = { error("No tool") }, reconnect = {}, insert = { error("Changed main draft") }, apply = { applied = true })
        } }
        ui.onNodeWithText("Suggest an answer").performClick()
        ui.onNodeWithText("Use in chat").assertDoesNotExist()
        ui.onNodeWithText("Raw reply").assertDoesNotExist()
        ui.onNodeWithText("eu").assertIsDisplayed()
        ui.onNodeWithText("Closest to users").assertIsDisplayed()
        ui.onNodeWithText("Apply to form").assertIsDisplayed()
        ui.runOnIdle { assertFalse(applied) }
        ui.onNodeWithText("Apply to form").performClick()
        ui.runOnIdle { assertTrue(applied) }
    }

    @Test fun aSideQuestionAboutAPlanEndsInARevisionForTheMessageBox() {
        val side = SideConversation().apply {
            features = listOf("btw", "btw/summarize")
            show(plan = true)
            val reply = JSONObject().put("asideId", "1")
            accepted(SideQuestion("Why?"), reply)
            receive(BTW_ENDED, reply.put("outcome", "answered").put("answer", "Because"))
        }
        val waits = mutableStateOf(true)
        var inserted = ""
        ui.setContent { CaudraTheme {
            if (side.open) SideSheet(side, ChatState(phase = Phase.Ready), ask = {
                val params = it.params("s", fresh = false, tasks = false)
                assertEquals("plan", params.getJSONObject("summarize").getString("target"))
                assertEquals("", params.getString("question"))
                val reply = JSONObject().put("asideId", "2").put("outcome", "answered").put("answer", "Split step 2")
                side.accepted(it, reply)
                side.receive(BTW_ENDED, reply)
                true
            }, stop = {}, read = { error("No tool") }, reconnect = {}, insert = { inserted = it; true }, planWaits = waits.value)
        } }
        ui.onNodeWithText("Refine plan").assertIsDisplayed()
        waits.value = false
        ui.onNodeWithText("Summarize for chat").assertIsDisplayed()
        waits.value = true
        ui.onNodeWithText("Refine plan").performClick()
        ui.onNodeWithText("Use in chat").performClick()
        ui.runOnIdle {
            assertEquals("Split step 2", inserted)
            assertFalse(side.open)
        }
    }

    @Test fun closingKeepsTheAnswerAndFollowUpWhileTheMainChatRuns() {
        val side = SideConversation().apply { features = listOf("btw", "btw/newThread") }
        val main = ChatState(phase = Phase.Ready, running = true)
        val sent = mutableListOf<String>()
        val run = JSONObject().put("asideId", "7").put("runId", 7)
        ui.setContent { CaudraTheme {
            SideButton(side)
            if (side.open) SideSheet(side, main, ask = {
                sent += it.text
                side.accepted(it, if (sent.size == 1) run else JSONObject().put("asideId", "8").put("runId", 8))
                true
            }, stop = { side.receive(BTW_ENDED, run.put("outcome", "cancelled")) }, read = { error("No tool") },
                reconnect = { error("Online") }, insert = { error("Changed main draft") })
        } }
        ui.onNodeWithContentDescription("Side question").performClick()
        ui.onNodeWithContentDescription("Send side question").assertIsNotEnabled()
        ui.onNode(hasSetTextAction()).performTextInput("Why?")
        ui.onNodeWithContentDescription("Send side question").performClick()
        ui.onNodeWithContentDescription("New thread").assertIsNotEnabled()
        ui.onNode(hasSetTextAction()).performTextInput("Where?")
        ui.onNodeWithContentDescription("Close side question").performClick()
        ui.runOnIdle {
            assertTrue(side.busy)
            side.receive(BTW_UPDATE, run.put("type", "text").put("text", "Partial answer"))
            side.active?.flush()
        }
        ui.onNodeWithContentDescription("Side question").performClick()
        ui.onNodeWithText("Partial answer").assertIsDisplayed()
        ui.onNodeWithText("Where?").assertIsDisplayed()
        ui.onNodeWithContentDescription("Stop side question").performClick()
        ui.onNodeWithText("Stopped").assertIsDisplayed()
        ui.onNodeWithContentDescription("Send side question").performClick()
        ui.runOnIdle { assertEquals(listOf("Why?", "Where?"), sent) }
    }

    @Test fun aNewThreadLeavesTheCursorInTheQuestionBox() {
        val side = SideConversation().apply {
            features = listOf("btw", "btw/newThread")
            show()
            val reply = JSONObject().put("asideId", "1")
            accepted(SideQuestion("Why?"), reply)
            receive(BTW_ENDED, reply.put("outcome", "answered").put("answer", "Because"))
        }
        ui.setContent { CaudraTheme {
            if (side.open) SideSheet(side, ChatState(phase = Phase.Ready), ask = { true }, stop = {}, read = { error("No tool") },
                reconnect = {}, insert = { true })
        } }
        ui.onNodeWithContentDescription("New thread").performClick()
        ui.onNodeWithText("Because").assertDoesNotExist()
        ui.onNode(hasSetTextAction()).assertIsFocused()
    }
}
