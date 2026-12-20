package ai.caudra.android.chat

import ai.caudra.android.CaudraTheme
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.hasSetTextAction
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performTextInput
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

class SideSheetTest {
    @get:Rule val ui = createComposeRule()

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
}
