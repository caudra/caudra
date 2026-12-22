package ai.caudra.android.workspace

import java.io.IOException
import kotlinx.coroutines.test.runTest
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

private const val BOARD = "/api/n/node%2B1/worktrees/tree%201/board"
private const val STATUS = "/api/n/node%2B1/worktrees/tree%201/git/status"
private const val CATALOG = "/api/integrations"
private const val FIRST_PAGE = "/api/integrations/issues?connection=gh&query=&repo=team%2Fapp"
private const val ISSUE = "/api/integrations/issues/%237?connection=gh&repo=team%2Fapp"
private const val LINK = "/api/n/node%2B1/worktrees/tree%201/board/card/link"

private val place = Place("App", "/repo", "project", tree = "tree 1", branch = "main", node = "node+1")
private val lanes = listOf("todo" to "To do", "doing" to "In-Progress", "review" to "Code review", "done" to "Done")

private fun card(id: String, lane: String, revision: Long = 1, archived: Boolean = false, sessions: List<String> = emptyList()) = JSONObject()
    .put("id", id).put("lane", lane).put("title", " Fix $id ").put("description", "Details of $id\n").put("labels", JSONArray())
    .put("revision", revision).put("createdAt", 0).put("updatedAt", 0).put("archivedAt", if (archived) 5 else JSONObject.NULL)
    .put("sessions", JSONArray(sessions.map { JSONObject().put("session", it).put("how", "launched").put("linkedAt", 0).put("title", "").put("cwd", "") }))
    .put("refs", JSONArray())

private fun board(vararg cards: JSONObject) = JSONObject().put("repository", "r").put("clock", 1)
    .put("lanes", JSONArray(lanes.map { (id, name) -> JSONObject().put("id", id).put("name", name).put("done", id == "done") }))
    .put("cards", JSONArray(cards.toList())).toString()

private fun issue(key: String, done: Boolean = false) = JSONObject().put("key", key).put("title", "Bug $key ").put("state", if (done) "closed" else "open")
    .put("done", done).put("kind", JSONObject.NULL).put("url", "https://github.com/team/app/issues/${key.drop(1)}")
    .put("assignee", JSONObject.NULL).put("updated_at", "2026-01-01T00:00:00Z").put("labels", JSONArray())

private fun page(next: String?, vararg items: JSONObject) = JSONObject().put("items", JSONArray(items.toList())).put("next_cursor", next ?: JSONObject.NULL).toString()

private fun catalog() = JSONObject()
    .put("integrations", JSONArray(listOf(
        JSONObject().put("id", "jira").put("capabilities", JSONObject().put("issues", true).put("repositories", false)),
        JSONObject().put("id", "github").put("capabilities", JSONObject().put("issues", true).put("repositories", true)),
    )))
    .put("connections", JSONArray(listOf(
        JSONObject().put("id", "j").put("integration", "jira").put("host", "github.com"),
        JSONObject().put("id", "gh").put("integration", "github").put("host", " GitHub.com"),
    ))).toString()

private class FakeServer(private val replies: Map<String, String>) {
    val calls = mutableListOf<Pair<String, String>>()
    val bodies = mutableListOf<JSONObject>()
    val api = QueueApi { method, path, body ->
        calls += method to path
        body?.let(bodies::add)
        replies[path] ?: throw IOException("Unexpected $path")
    }
}

class QueueApiTest {
    @Test fun allLanesIncludeDoneAndLongListsInServerOrderButNotArchivedCards() = runTest {
        val cards = (1..28).map { card("c$it", "todo") }
        val server = FakeServer(mapOf(BOARD to board(*cards.toTypedArray(), card("old", "todo", archived = true), card("shipped", "done"))))
        val shown = server.api.board(place)
        assertEquals(lanes.map { it.first }, shown.lanes.map { it.id })
        assertEquals(cards.map { it.getString("id") }, shown.inLane("todo").map { it.id })
        assertTrue(shown.inLane("doing").isEmpty())
        assertEquals("shipped", shown.inLane("done").single().id)
        assertEquals(listOf("GET" to BOARD), server.calls)
    }

    @Test fun writesUseTheSelectedNodeAndReturnTheWholeBoard() = runTest {
        val data = board(card("a", "todo", revision = 9).put("labels", JSONArray(listOf("ui, mobile"))))
        val server = FakeServer(mapOf(BOARD to data, "$BOARD/card/create" to data, "$BOARD/card/update" to data,
            "$BOARD/card/move" to data, "$BOARD/card/delete" to board()))
        val api = server.api
        val created = api.save(place, null, "todo", "  title  ", "details", listOf("ui, mobile")).cards.single()
        assertEquals(listOf("ui, mobile"), created.labels)
        api.save(place, created, "todo", "edited", "", emptyList())
        api.move(place, created, "done")
        api.move(place, created, "todo", before = "b")
        assertTrue(api.delete(place, created).cards.isEmpty())
        assertEquals(listOf("create", "update", "update", "move", "delete").map { "POST" to "$BOARD/card/$it" },
            server.calls.filter { it.first == "POST" })
        val (create, edit, move, reorder, delete) = server.bodies
        assertEquals("todo", create.getString("lane"))
        assertEquals("title", create.getString("title"))
        assertEquals("ui, mobile", create.getJSONArray("labels").getString(0))
        assertEquals(9L, edit.getLong("revision"))
        assertEquals("", edit.getString("description"))
        assertFalse(edit.has("lane"))
        assertEquals("done", move.getString("lane"))
        assertEquals(9L, move.getLong("revision"))
        assertEquals("b", reorder.getString("before"))
        assertFalse(reorder.has("after"))
        assertEquals("a", delete.getString("card"))
    }

    @Test fun changedCardIsNotDeletedAndStaleWritesNeverReplay() = runTest {
        val shown = FakeServer(mapOf(BOARD to board(card("a", "todo")))).api.board(place).cards.single()
        val server = FakeServer(mapOf(BOARD to board(card("a", "doing", revision = 2))))
        assertEquals(CARD_CHANGED, runCatching { server.api.delete(place, shown) }.exceptionOrNull()?.message)
        assertEquals(listOf("GET" to BOARD), server.calls)
        assertTrue(runCatching { server.api.save(place, shown, "todo", "edit", "", emptyList()) }.isFailure)
        assertEquals(1, server.bodies.size)
    }

    @Test fun cardHandoffAsksForTheCardAndTracksItsRevisionAndLane() = runTest {
        val item = FakeServer(mapOf(BOARD to board(card("c1", "todo")))).api.board(place).cards.single().item(place, "To do")
        val shown = FakeServer(mapOf(BOARD to board(card("c1", "todo", revision = 3)))).api.read(item)
        val instruction = "Keep board card `c1` current with the `board` module of the `code` tool: " +
            "move it to \"In-Progress\" when you start and to \"Code review\" when you finish. Never move it to a done lane."
        assertEquals("Fix c1\n\nDetails of c1\n\n$instruction", shown.text)
        assertEquals("3:todo", shown.stamp)
        val same = FakeServer(mapOf(BOARD to board(card("c1", "todo", revision = 3)))).api.read(item)
        val moved = FakeServer(mapOf(BOARD to board(card("c1", "doing", revision = 4)))).api.read(item)
        assertTrue(shown.unchanged(same))
        assertFalse(shown.unchanged(moved))
        assertEquals("In-Progress", moved.item.detail)
    }

    @Test fun readRefusesAnArchivedOrMissingCard() = runTest {
        val item = QueueItem("Fix c1", "To do", true, "c1", place)
        for (reply in listOf(board(), board(card("c1", "todo", archived = true)), board(card("c1", "done")))) {
            val error = runCatching { FakeServer(mapOf(BOARD to reply)).api.read(item) }.exceptionOrNull()
            assertEquals(CARD_GONE, (error as IOException).message)
        }
    }

    @Test fun issuesPageThroughTheRepositoryForgeSkippingDoneAndRepeated() = runTest {
        val second = "$FIRST_PAGE&cursor=c%202"
        val server = FakeServer(mapOf(
            STATUS to JSONObject().put("remote", JSONObject().put("host", "github.com").put("path", "team/app")).toString(),
            CATALOG to catalog(),
            FIRST_PAGE to page("c 2", issue("#1"), issue("#1"), issue("#2", done = true)),
            second to page(null, issue("#1"), issue("#3")),
        ))
        val items = requireNotNull(server.api.issues(place))
        assertEquals(listOf("#1", "#3"), items.map(QueueItem::key))
        assertEquals("#1: Bug #1 ", items.first().title)
        assertTrue(items.all { !it.card && it.connection == "gh" && it.repo == "team/app" })
        assertEquals(listOf(STATUS, CATALOG, FIRST_PAGE, second), server.calls.map { it.second })
    }

    @Test fun issuesAreUnavailableWithoutARemoteOrForge() = runTest {
        val noRemote = FakeServer(mapOf(STATUS to JSONObject().put("remote", JSONObject.NULL).toString()))
        assertEquals(null, noRemote.api.issues(place))
        val elsewhere = FakeServer(mapOf(CATALOG to catalog()))
        assertEquals(null, elsewhere.api.issues(place.copy(remote = Remote("gitlab.com", "team/app"))))
        assertEquals(listOf(CATALOG), elsewhere.calls.map { it.second })
    }

    @Test fun issueHandoffIsStampedWithItsText() = runTest {
        val detail = issue("#7").put("body", "\nSteps\n").put("reporter", JSONObject.NULL).put("created_at", "2026-01-01T00:00:00Z").put("comments_list", JSONArray())
        val item = QueueItem("#7: Bug #7 ", "open", false, "#7", place, "gh", "team/app")
        val handoff = FakeServer(mapOf(ISSUE to detail.toString())).api.read(item)
        assertEquals("#7: Bug #7\n\nhttps://github.com/team/app/issues/7\n\nSteps", handoff.text)
        assertEquals(handoff.text, handoff.stamp)
        for (changed in listOf(issue("#6"), issue("#7", done = true))) {
            assertTrue(runCatching { FakeServer(mapOf(ISSUE to changed.toString())).api.read(item) }.exceptionOrNull() is IOException)
        }
    }

    @Test fun ambiguousCardIdsAreRejectedBeforeDisplay() = runTest {
        val server = FakeServer(mapOf(BOARD to board(card("c", "todo"), card("c", "doing"))))
        assertTrue(runCatching { server.api.board(place) }.exceptionOrNull() is IOException)
    }

    @Test fun linkMarksTheSessionLaunchedAndRequiresItOnTheCard() = runTest {
        val linked = FakeServer(mapOf(LINK to board(card("c1", "todo", sessions = listOf("s1")))))
        linked.api.link("node+1", "tree 1", "c1", "s1")
        assertEquals(listOf("POST" to LINK), linked.calls)
        val body = linked.bodies.single()
        assertEquals(listOf<Any>(3, "c1", "s1", true), listOf(body.length(), body.get("card"), body.get("session"), body.get("launched")))
        val ignored = FakeServer(mapOf(LINK to board(card("c1", "todo"))))
        assertEquals(UNLINKED, runCatching { ignored.api.link("node+1", "tree 1", "c1", "s1") }.exceptionOrNull()?.message)
    }

    @Test fun relativePathSegmentsNeverReachTheServer() = runTest {
        val server = FakeServer(emptyMap())
        for (tree in listOf("", "..", ".")) {
            assertTrue(runCatching { server.api.board(place.copy(tree = tree)) }.exceptionOrNull() is IOException)
        }
        assertTrue(runCatching { server.api.link(".", "tree", "c1", "s1") }.exceptionOrNull() is IOException)
        assertEquals(emptyList<Pair<String, String>>(), server.calls)
    }
}
