package ai.caudra.android.apps

import kotlinx.coroutines.async
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.yield
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class AppsTest {
    private val summary = """{"name":"counter","description":"Keep score","revision":"v1","ui":true,
        "tools":[{"name":"bump","description":"Add one","read_only":false,"destructive":false}],"health":"ok"}"""
    private val app = parseApps("""{"apps":[$summary]}""").single()
    private val input = JSONObject("""{"number":1,"values":["a",null]}""")
    private val call = ToolCall(app.tools.single(), input)
    private val message = envelope("call").put("id", 1).put("tool", "bump").put("input", input)
    private val conflict = JSONObject("""{
        "reason":"confirm","tool":"bump","description":"Add one","destructive":false,
        "input":{"values":["a",null],"number":1},"approval":"first",
        "connections":[{"role":"scores","identity":"me","label":"My scores","service":"mcp",
            "connection":"primary","methods":["update*"]}]
    }""")

    @Test fun listSortsAttentionFirstAndSearchIncludesTools() {
        val failing = summary.replace("counter", "other").replace("\"ok\"", "\"failing\"")
        val apps = parseApps("""{"apps":[$summary,$failing]}""")
        assertEquals(listOf("other", "counter"), apps.map { it.name })
        assertTrue(apps.first().health.attention)
        assertTrue(app.matches("BUMP"))
        assertFalse(app.matches("missing"))
        assertThrows(IllegalArgumentException::class.java) {
            parseApps("""{"apps":[${summary.replace("counter", "../api")}]}""")
        }
    }

    @Test fun serverConfirmationBindsToOriginalCallAndNeverRemembers() {
        val request = call.confirmation(conflict, null)
        assertTrue(request.connections.single().contains("update (writes)"))
        assertFalse(call.body(app.revision, null).has("confirm"))
        val body = call.body(app.revision, request.approval)
        assertEquals("once", body.getString("confirm"))
        assertEquals("first", body.getString("approval"))
        assertEquals(app.revision, body.getString("revision"))
        assertThrows(IllegalArgumentException::class.java) { call.confirmation(conflict, "first") }
        assertEquals("new", call.confirmation(conflict.put("approval", "new"), "first").approval)
        assertThrows(IllegalArgumentException::class.java) { call.confirmation(conflict.put("tool", "delete"), null) }
        conflict.put("tool", "bump").getJSONObject("input").getJSONArray("values").put(0, "b")
        assertThrows(IllegalArgumentException::class.java) { call.confirmation(conflict, null) }
    }

    @Test fun queuedReviewsCannotShareADecision() = runTest {
        val reviews = Reviews()
        val first = async { reviews.ask(call) }
        val second = async { reviews.ask(call) }
        yield()
        val old = requireNotNull(reviews.current)
        old.answer.complete(false)
        assertFalse(first.await())
        yield()
        assertTrue(reviews.current !== old)
        assertFalse(old.answer.complete(true))
        assertFalse(second.isCompleted)
        second.cancelAndJoin()
        assertNull(reviews.current)
    }

    @Test fun childCanOnlyRunPublishedToolsAndCannotProvideItsOwnApproval() {
        message.put("approval", "forged").put("confirm", "remember")
        val event = frameEvent(message, app, emptySet()) as FrameEvent.Call
        assertFalse(event.request.body(app.revision, null).has("approval"))
        assertEquals(1L, event.id)
        assertNull(frameEvent(message, app, setOf(1L)))
        val result = reply(event.id, Outcome.Success(2))
        assertEquals("reply", result.getString("kind"))
        assertEquals(2, result.getInt("value"))
        val unknown = frameEvent(message.put("tool", "other"), app, emptySet()) as FrameEvent.Refused
        assertEquals("unknown_tool", unknown.failure.kind)
        assertThrows(IllegalArgumentException::class.java) { frameEvent(message.put("id", "1"), app, emptySet()) }
    }

    @Test fun pendingAndUtf8InputBoundsApplyBeforeSending() {
        val busy = frameEvent(message, app, (2L..17L).toSet()) as FrameEvent.Refused
        assertEquals("busy", busy.failure.kind)
        message.put("input", "é".repeat(MAX_INPUT_BYTES / 2))
        val invalid = frameEvent(message, app, emptySet()) as FrameEvent.Refused
        assertEquals("invalid_input", invalid.failure.kind)
    }

    @Test fun ticketsAndResourcePathsStayOnOneOriginAndCapability() {
        val origin = "https://hub.test"
        val ticket = JSONObject().put("url", "/apps/frame/one").put("frame", "one")
        assertEquals("$origin/apps/frame/one", parseTicket(origin, ticket).url)
        assertThrows(IllegalArgumentException::class.java) { parseTicket("$origin/other", ticket) }
        assertThrows(IllegalArgumentException::class.java) { parseTicket(origin, ticket.put("frame", "other")) }
        val files = "$origin/apps/files/cap/"
        val sandbox = "sandbox allow-scripts allow-forms; default-src 'none'; script-src 'nonce-random' $files; " +
            "style-src $files; connect-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'self'"
        val scripts = "script-src 'sha256-abc=' $files"
        assertEquals(files, filesPrefix(origin, listOf(sandbox, scripts)))
        assertNull(filesPrefix(origin, listOf(sandbox)))
        assertNull(filesPrefix(origin, listOf(sandbox.replace("allow-forms", "allow-same-origin"), scripts)))
        assertNull(filesPrefix("https://different.test", listOf(sandbox, scripts)))
        assertTrue(allowedFile(files, "${files}app/ui/index.js"))
        assertTrue(allowedFile(files, "${files}runtime/styles.css"))
        listOf("app/../x.js", "app/%2e%2e/x.js", "runtime//x.js", "app/main.js?x", "app/x.html").forEach {
            assertFalse(allowedFile(files, files + it))
        }
        assertFalse(allowedFile(files, "$origin/apps/files/other/app/ui.js"))
    }
}
