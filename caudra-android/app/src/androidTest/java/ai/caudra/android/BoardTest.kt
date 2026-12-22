package ai.caudra.android

import ai.caudra.android.network.ServerError
import ai.caudra.android.workspace.Catalog
import ai.caudra.android.workspace.Launches
import ai.caudra.android.workspace.Place
import ai.caudra.android.workspace.ProjectQueue
import ai.caudra.android.workspace.QueueApi
import ai.caudra.android.workspace.QueueRoute
import android.content.Context
import androidx.compose.material3.Text
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.hasAnyAncestor
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.isDialog
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithContentDescription
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.test.performTextReplacement
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.swipeLeft
import androidx.compose.ui.test.swipeRight
import androidx.test.platform.app.InstrumentationRegistry
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

private const val PATH = "/api/n/self/worktrees/tree/board"
private val checkout = Place("App", "/repo", "project", "tree", "main")
private val columns = listOf("Ideas", "In progress", "Verify", "Shipped")

private fun card(id: String, lane: String, title: String) = JSONObject().put("id", id).put("lane", lane)
    .put("title", title).put("description", "").put("revision", 1).put("archivedAt", JSONObject.NULL)
    .put("labels", JSONArray()).put("sessions", JSONArray())

class BoardTest {
    @get:Rule val ui = createComposeRule()
    private val cards = mutableListOf(card("a", "Ideas", "Polish onboarding"), card("b", "Shipped", "Add sign-in"))
    private val posts = mutableListOf<String>()
    private val route = QueueRoute(checkout)
    private var stale = false

    private fun show() {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val api = QueueApi { method, path, body ->
            if (method == "POST") {
                val action = path.removePrefix("$PATH/card/")
                posts.add(action)
                if (stale) {
                    stale = false
                    val latest = cards.first().put("description", "New instructions").put("revision", 2)
                    throw ServerError(409, JSONObject().put("current", latest).toString())
                }
                requireNotNull(body)
                when (action) {
                    "create" -> cards.add(card("new", body.getString("lane"), body.getString("title")))
                    "update" -> {
                        val current = cards.single { it.getString("id") == body.getString("card") }
                        assertEquals(current.getLong("revision"), body.getLong("revision"))
                        for (key in listOf("title", "description", "labels", "lane")) if (body.has(key)) current.put(key, body.get(key))
                        current.put("revision", current.getLong("revision") + 1)
                    }
                    "move" -> {
                        val row = cards.single { it.getString("id") == body.getString("card") }
                        cards.remove(row)
                        val sibling = if (body.has("before")) body.getString("before") else body.getString("after")
                        val index = cards.indexOfFirst { it.getString("id") == sibling }
                        cards.add(if (body.has("before")) index else index + 1, row)
                    }
                    "delete" -> cards.removeAll { it.getString("id") == body.getString("card") }
                    else -> error(action)
                }
            }
            if (path.endsWith("/git/status")) "{}" else JSONObject().put("lanes", JSONArray(columns.map { name ->
                JSONObject().put("name", name).put("id", name).put("done", name == columns.last())
            })).put("cards", JSONArray(cards)).toString()
        }
        val launches = Launches(api, app.getSharedPreferences("board-test", Context.MODE_PRIVATE)) {}
        ui.setContent { CaudraTheme {
            ProjectQueue(route, api, launches, {}) { launch, _ -> Text(launch.shown.text) }
        } }
        ui.waitUntil { route.lane != null }
    }

    private fun tap(text: String) = ui.onNodeWithText(text).performClick()
    private fun submit(text: String) {
        tap(text)
        ui.waitUntil { route.card == null }
    }
    private fun sheet(text: String) = ui.onNode(hasText(text) and hasAnyAncestor(isDialog()))

    @Test fun selectedCheckoutOpensItsOwnBoardEvenWithoutSessions() {
        var opened: Place? = null
        ui.setContent { CaudraTheme {
            Workspace(emptyList(), Filter.All, {}, {}, project = checkout.key, board = { opened = it }) { Catalog(listOf(checkout)) }
        } }
        tap("Board")
        ui.runOnIdle { assertEquals(checkout, opened) }
    }

    @Test fun swipePeeksAtAdjacentLanesAndReachesEmptyAndDoneLanes() {
        show()
        val first = ui.onNodeWithTag("lane:Ideas").getUnclippedBoundsInRoot()
        val next = ui.onNodeWithTag("lane:In progress").assertIsDisplayed().getUnclippedBoundsInRoot()
        assertTrue(next.left > first.right)
        for (lane in columns.dropLast(1)) ui.onNodeWithTag("lane:$lane").performTouchInput { swipeLeft() }
        ui.onNodeWithText("Add sign-in").assertIsDisplayed()
        ui.onNodeWithTag("lane:Shipped").performTouchInput { swipeRight() }
        ui.runOnIdle { assertEquals("Verify", route.lane) }
        ui.onNode(hasText("No cards yet") and hasAnyAncestor(hasTestTag("lane:Verify"))).assertIsDisplayed()
        ui.onNodeWithContentDescription("Add card to Verify").assertIsDisplayed()
    }

    @Test fun reorderWithoutChangingLanes() {
        cards[0].put("description", "Explain **hub setup** before asking for notification permission.").put("labels", JSONArray(listOf("Android", "Design")))
        cards.add(card("c", "Ideas", "Check large text"))
        cards.add(card("d", "In progress", "Improve terminal input"))
        show()
        ui.onNodeWithText("Check large text").assertIsDisplayed()
        ui.onNodeWithText("Explain hub setup", substring = true).assertIsDisplayed()
        tap("Check large text")
        tap("Move")
        submit("Move up")
        val moved = ui.onNodeWithText("Check large text").getUnclippedBoundsInRoot()
        assertTrue(moved.top < ui.onNodeWithText("Polish onboarding").getUnclippedBoundsInRoot().top)
        tap("Check large text")
        tap("Move")
        submit("Move down")
        ui.runOnIdle { assertEquals(listOf("move", "move"), posts) }
    }

    @Test fun createEditMoveAndConfirmDeleteInDoneLane() {
        show()
        ui.onNodeWithContentDescription("Add card to Ideas").performClick()
        ui.onNodeWithText("Create card").assertIsNotEnabled()
        ui.onNodeWithText("Title").performTextInput("Review copy")
        submit("Create card")
        tap("Review copy")
        tap("Edit")
        ui.onNodeWithText("Title").performTextReplacement("Review Android copy")
        ui.onNodeWithText("Description").performTextInput("Check wording")
        ui.onNodeWithText("Label").performScrollTo().performTextInput("Android")
        submit("Save changes")
        ui.onNodeWithText("Android").assertIsDisplayed()
        tap("Review Android copy")
        tap("Move")
        sheet("Shipped").performScrollTo().performClick()
        ui.waitUntil { route.card == null }
        ui.runOnIdle { assertEquals("Shipped", route.lane) }
        tap("Review Android copy")
        ui.onNodeWithText("Start session").assertDoesNotExist()
        tap("Delete")
        tap("Cancel")
        ui.runOnIdle { assertEquals(3, cards.size) }
        tap("Delete")
        submit("Delete card")
        ui.onNodeWithText("Review Android copy").assertDoesNotExist()
        ui.runOnIdle { assertEquals(listOf("create", "update", "update", "delete"), posts) }
    }

    @Test fun aConflictKeepsTheDraftAndDoesNotReplayTheWrite() {
        stale = true
        show()
        tap("Polish onboarding")
        tap("Edit")
        ui.onNodeWithText("Title").performTextReplacement("My unsaved title")
        tap("Save changes")
        ui.onNodeWithText("changed elsewhere", substring = true).assertIsDisplayed()
        tap("Reapply my edits")
        ui.onNodeWithText("New instructions").assertIsDisplayed()
        ui.onNodeWithContentDescription("Close card").performClick()
        tap("Keep editing")
        ui.onNodeWithText("My unsaved title").assertIsDisplayed()
        ui.runOnIdle { assertEquals(listOf("update"), posts) }
        submit("Save changes")
        ui.runOnIdle {
            assertEquals("My unsaved title", cards.first().getString("title"))
            assertEquals("New instructions", cards.first().getString("description"))
        }
    }

    @Test fun startFromCardStillOpensThePromptForReview() {
        show()
        tap("Polish onboarding")
        tap("Start in new worktree")
        ui.waitUntil { route.selected != null }
        ui.onNodeWithText("Keep board card", substring = true).assertIsDisplayed()
        ui.runOnIdle { assertTrue(route.selected?.fresh == true && posts.isEmpty()) }
    }
}
