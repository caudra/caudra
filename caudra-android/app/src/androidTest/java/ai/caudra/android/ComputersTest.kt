package ai.caudra.android

import ai.caudra.android.computers.ALLOW_MODELS
import ai.caudra.android.computers.ALLOW_ONCE
import ai.caudra.android.computers.ANSWERING
import ai.caudra.android.computers.COMPUTERS
import ai.caudra.android.computers.Computers
import ai.caudra.android.computers.ComputersApi
import ai.caudra.android.computers.ComputersModel
import ai.caudra.android.computers.DATA_MOVES
import ai.caudra.android.computers.DELETE_COPY
import ai.caudra.android.computers.DELETE_COPY_CONFIRM
import ai.caudra.android.computers.DOWNLOAD_BUILD
import ai.caudra.android.computers.HubCall
import ai.caudra.android.computers.NO_SPENDING
import ai.caudra.android.computers.READ_ONLY_COPY
import ai.caudra.android.computers.RUN_HERE_RESTARTS
import ai.caudra.android.computers.SAVE_ACCESS
import ai.caudra.android.computers.STOP_TURN
import ai.caudra.android.computers.TURN_OFF
import ai.caudra.android.computers.TURN_OFF_CONFIRM
import ai.caudra.android.computers.TURN_ON
import ai.caudra.android.computers.placeText
import ai.caudra.android.network.ServerError
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.assertIsOff
import androidx.compose.ui.test.hasScrollToNodeAction
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performScrollToNode
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.MutableStateFlow
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

private const val HUB = "Desk"
private const val COMPUTER = "dev"
private const val SESSION = "Fix the build"
private const val NOT_ALLOWED = "Not allowed on this machine"
private const val DISABLED = """{"state":"disabled","hub":"hub"}"""
private const val CONNECTED = """{"state":"connected","hub":"hub","enrollment":4,"boot":1}"""
private const val NO_FUNDING = """{"view":{"review":{},"access":null,"default_initiation":"hub","default_retention":"hub"}}"""

class ComputersTest {
    @get:Rule val ui = createComposeRule()
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private val sent = mutableListOf<JSONObject>()
    private var node = DISABLED
    private var archives = "[[1]]"
    private var answering = "[]"
    private var turn: String? = null
    private val model = ComputersModel(ComputersApi(HubCall { _, path, body, _ -> answer(path, body) }), MutableStateFlow(emptyMap()), HUB, scope)

    @After fun close() = scope.cancel()

    private fun actions() = sent.map { it.getString("action") }

    private suspend fun answer(path: String, body: JSONObject?): String {
        if (body == null) return when (path) {
            "/api/nodes" -> """[{"id":"mini","kind":"remote","online":true,"label":"Mac mini","revoked_at":null}]"""
            "/api/n/self/computers" -> """[{"id":"c1","name":"$COMPUTER","state":"running","lifecycle":{"kind":"independent","boot":1,"revision":10}}]"""
            "/api/n/mini/computers" -> throw ServerError(403, """{"error":"$NOT_ALLOWED","reason":"scope"}""")
            else -> """{"node_id":"hub"}"""
        }
        sent += body
        return when (listOfNotNull(body.getString("action"), body.optJSONObject("request")?.getString("action")).joinToString("/")) {
            "status" -> node
            "builds" -> """{"view":{"version":"1","revision":"r","archives":$archives,"url":"u","download":{"state":"idle"}}}"""
            "funding/inspect" -> NO_FUNDING
            "models" -> """{"choices":[{"model":"m","account":"a","output_cap":8,"maximum":{"tokens":10,"cost_micros":20}}]}"""
            "archive/list" -> """{"view":{"state":"list","sessions":[{"enrollment":4,"session":"s1","title":"$SESSION","model":"m",
                "updated_at":9,"turns":1,"incomplete":false}],"answering":$answering}}"""
            "archive/read" -> """{"view":{"state":"transcript","incomplete":false,"revision":1,"next":null,
                "items":[{"id":"1","partial":false,"content":{"user":{"text":"What broke?"}}}]}}"""
            "session/watch" -> turn?.also { turn = null } ?: awaitCancellation()
            "session/answer" -> awaitCancellation()
            else -> "{}"
        }
    }

    private fun show() {
        ui.setContent { CaudraTheme { Computers(model) {} } }
        waitFor(COMPUTER)
    }

    private fun waitFor(text: String) = ui.waitUntil { ui.onAllNodesWithText(text).fetchSemanticsNodes().isNotEmpty() }

    private fun openComputer() {
        show()
        ui.onNodeWithText(COMPUTER).performClick()
        ui.waitUntil { model.control?.status != null && model.control?.builds != null }
    }

    private fun reach(text: String) = ui.onNode(hasScrollToNodeAction()).performScrollToNode(hasText(text))

    private fun openSession() {
        openComputer()
        ui.waitUntil { model.control?.sessions?.sessions != null }
        reach(SESSION)
        ui.onNodeWithText(SESSION).performClick()
        waitFor("What broke?")
    }

    @Test fun aMachineThatRefusesShowsWhyBesideTheOthers() {
        show()
        waitFor(NOT_ALLOWED)
        ui.onNodeWithText("Mac mini").assertIsDisplayed()
        ui.onNodeWithText(COMPUTER).assertIsDisplayed()
    }

    @Test fun turningOnSaysWhatItDoesFirst() {
        openComputer()
        for (text in listOf(RUN_HERE_RESTARTS, DATA_MOVES, NO_SPENDING)) ui.onNodeWithText(text).assertExists()
        ui.onNodeWithText(TURN_ON).assertIsEnabled()
        ui.runOnIdle { assertFalse("enable" in actions()) }
    }

    @Test fun aMissingBuildDownloadsOnlyAfterATap() {
        archives = "[]"
        openComputer()
        ui.onNodeWithText(TURN_ON).assertIsNotEnabled()
        ui.runOnIdle { assertTrue(sent.none { it.optBoolean("download") }) }
        ui.onNodeWithText(DOWNLOAD_BUILD).performScrollTo().performClick()
        ui.waitUntil { sent.any { it.optBoolean("download") } }
    }

    @Test fun turningOffAsksFirst() {
        node = CONNECTED
        openComputer()
        ui.onNodeWithText(TURN_OFF).performScrollTo().performClick()
        ui.runOnIdle { assertFalse("disable" in actions()) }
        ui.onNodeWithText(TURN_OFF_CONFIRM).performClick()
        ui.waitUntil { "disable" in actions() }
    }

    @Test fun modelAccessPreselectsNothing() {
        node = CONNECTED
        openComputer()
        waitFor(ALLOW_MODELS)
        ui.onNodeWithText(ALLOW_MODELS).performScrollTo().performClick()
        waitFor("m")
        ui.onNodeWithText("m").assertIsOff()
        ui.onNodeWithText(SAVE_ACCESS).performScrollTo().assertIsNotEnabled()
    }

    @Test fun aKeptCopyIsReadOnlyAndSaysWhereItRan() {
        openSession()
        ui.onNodeWithText(placeText(COMPUTER, HUB)).assertIsDisplayed()
        reach(READ_ONLY_COPY)
        ui.onNodeWithText(READ_ONLY_COPY).assertIsDisplayed()
        ui.onNodeWithContentDescription(DELETE_COPY).performClick()
        ui.runOnIdle { assertEquals(0, archiveDeletes()) }
        ui.onNodeWithText(DELETE_COPY_CONFIRM).performClick()
        ui.waitUntil { archiveDeletes() == 1 }
        waitFor(COMPUTER)
    }

    private fun archiveDeletes() = sent.count { it.optJSONObject("request")?.getString("action") == "delete" }

    @Test fun anApprovalIsAnsweredOnceAndTheTurnCanStop() {
        node = CONNECTED
        answering = """["s1"]"""
        turn = """{"view":{"turn":{"host":"hub","id":"c1","session":"s1"},"started_ms":1,"status":{"state":"running"},"events":[],"next":1,"revision":1,
            "asks":[{"id":"a1","tool":"shell","input":"make","scopes":["make"],"cut":false}]}}"""
        openSession()
        waitFor(ALLOW_ONCE)
        ui.onNodeWithContentDescription(ANSWERING).assertExists()
        reach(ALLOW_ONCE)
        ui.onNodeWithText(ALLOW_ONCE).performClick()
        ui.onNodeWithText(ALLOW_ONCE).assertIsNotEnabled()
        reach(STOP_TURN)
        ui.onNodeWithText(STOP_TURN).assertIsEnabled()
    }

    @Test fun backLeadsFromASessionToTheList() {
        openSession()
        ui.onNodeWithContentDescription("All sessions").performClick()
        ui.onNodeWithContentDescription("Back").performClick()
        ui.onNodeWithText(COMPUTERS).assertIsDisplayed()
    }
}
