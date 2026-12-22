package ai.caudra.android.files

import ai.caudra.android.network.ServerError
import ai.caudra.android.workspace.Place
import java.io.IOException
import kotlinx.coroutines.test.runTest
import okhttp3.Protocol
import okhttp3.Request
import okhttp3.Response
import okhttp3.ResponseBody.Companion.toResponseBody
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

private const val PREFIX = "/api/n/node%2B1/worktrees/tree%201/"
private const val HELLO = "hello\n"
private const val HELLO_HASH = "5891b5b522d5df086d0ff0b110fbd9d21bb4fc7163af34d08286a2e846f6be03"
private const val SAVED_HASH = "a948904f2f0f479b8f8197694b30184b0d2ed1c1cd2a1ec0fb85d299a192a447"
private const val STALE = 412
private const val BUSY = 409

private val place = Place("App", "/repo", "project", tree = "tree 1", branch = "main", node = "node+1")

private fun entry(path: String, kind: String = "file", bytes: Long = 6) =
    JSONObject().put("path", path).put("kind", kind).put("symlink", false).put("bytes", bytes).put("modified_ms", 0).put("ignored", false)

private fun tree(vararg entries: JSONObject, truncated: Boolean = false) =
    JSONObject().put("entries", JSONArray(entries.toList())).put("truncated", truncated).toString()

private fun response(bytes: ByteArray, binary: Boolean = false, hash: String = sha256(bytes)) = Response.Builder()
    .request(Request.Builder().url("https://example.org").build()).protocol(Protocol.HTTP_1_1).code(200).message("OK")
    .header("x-caudra-content-hash", hash).header("x-caudra-binary", binary.toString()).body(bytes.toResponseBody()).build()

private class FakeServer(private val reply: (String, String, JSONObject?) -> String) {
    val calls = mutableListOf<Pair<String, String>>()
    val bodies = mutableListOf<JSONObject>()

    fun api(at: Place = place) = FilesApi({ method, path, body ->
        calls += method to path
        body?.let(bodies::add)
        reply(method, path, body)
    }, at) { path ->
        calls += "GET" to path
        opened(response(reply("GET", path, null).encodeToByteArray()))
    }
}

class FilesApiTest {
    @Test fun gitMarksStayInTheCheckoutAndConflictsTakePriorityOnParentFolders() = runTest {
        val server = FakeServer { _, _, _ -> """{
            "staged":[{"path":"src/new.kt","status":"A"}],"unstaged":[{"path":"src/ui/a.kt","status":"M"}],
            "conflicts":[{"path":"src/c.kt","status":"U"}],"truncated":false,
            "untracked":[{"path":"assets/","status":"A"},{"path":"../escape","status":"A"}]
        }""" }
        assertEquals(mapOf("src" to "U", "src/new.kt" to "A", "src/c.kt" to "U", "src/ui" to "M",
            "src/ui/a.kt" to "M", "assets" to "?"), server.api().status().marks())
        assertEquals(listOf("GET" to "${PREFIX}git/status"), server.calls)
    }

    @Test fun pathsStayInsideTheWorktree() {
        listOf("a.txt", "src/main.kt", ".github/ci.yml", "dir/.gitignore").forEach { assertTrue(it, safePath(it)) }
        listOf(
            "", "/etc/passwd", "a//b", "a/", "./a", "a/../../b", "..", ".git/config", "src/.GIT/x", "a\\b", "c:x",
            "a\u0000b", ".caudra-tmp-1",
        ).forEach { assertFalse(it, safePath(it)) }
        assertEquals("src", parentOf("src/main.kt"))
        assertEquals(ROOT, parentOf("main.kt"))
    }

    @Test fun listingKeepsOnlyDirectChildrenOfTheRequestedFolder() = runTest {
        val server = FakeServer { _, _, _ ->
            tree(entry("src/lib", "directory"), entry("src/a.kt"), entry("src/odd", "unknown"), entry("other/b.kt"),
                entry("src/../x"), entry("src/deep/c.kt"), entry("src/.git", "directory"), entry("src/a.kt", "directory"), truncated = true)
        }
        val listing = server.api().list("src")
        assertEquals(listOf("src/lib", "src/a.kt", "src/odd"), listing.entries.map(Entry::path))
        assertEquals(listOf(Kind.Directory, Kind.File, Kind.Unknown), listing.entries.map(Entry::kind))
        assertTrue(listing.truncated)
        assertEquals(listOf("GET" to "${PREFIX}tree?path=src"), server.calls)
    }

    @Test fun folderProjectsUseTheProjectAndOtherPlacesHaveNoFiles() = runTest {
        val server = FakeServer { _, _, _ -> tree() }
        server.api(Place("Notes", "/notes", "project 2")).list(ROOT)
        assertEquals(listOf("GET" to "/api/n/self/worktrees/project%202/tree?path="), server.calls)
        assertFalse(server.api(Place("Home", "/home", "")).available)
        assertTrue(runCatching { server.api().list("../up") }.exceptionOrNull() is IllegalArgumentException)
    }

    @Test fun readsRefuseBinaryAndOversizedFilesAndHashTheText() = runTest {
        val replies = mutableMapOf("${PREFIX}read?path=dir%2Fa%20b.txt" to HELLO)
        val server = FakeServer { _, path, _ -> replies.getValue(path) }
        val api = server.api()
        val file = Entry("dir/a b.txt", Kind.File, false, 6, false)
        assertEquals(Opened.Text(HELLO, HELLO_HASH), api.open(file))
        replies["${PREFIX}read?path=dir%2Fa%20b.txt"] = "a\u0000b"
        assertEquals(Opened.Binary, api.open(file))
        replies["${PREFIX}read?path=dir%2Fa%20b.txt"] = "bad \uFFFD byte"
        assertTrue(api.open(file) is Opened.Text)
        assertEquals(Opened.Binary, opened(response(byteArrayOf(-1))))
        assertEquals(Opened.Binary, opened(response(HELLO.encodeToByteArray(), binary = true)))
        assertTrue(runCatching { opened(response(HELLO.encodeToByteArray(), hash = SAVED_HASH)) }.exceptionOrNull() is IOException)
        val calls = server.calls.size
        assertEquals(Opened.TooLarge, api.open(file.copy(bytes = MAX_EDIT_BYTES + 1)))
        assertEquals(calls, server.calls.size)
        assertEquals(Opened.TooLarge, opened(response(ByteArray(MAX_EDIT_BYTES.toInt() + 1))))
    }

    @Test fun savesSendTheExpectedVersionAndReportConflicts() = runTest {
        var stale = false
        val server = FakeServer { _, _, _ ->
            if (stale) throw ServerError(STALE, """{"error":"changed"}""")
            JSONObject().put("hash", SAVED_HASH).toString()
        }
        val api = server.api()
        assertEquals(Saved.Written(SAVED_HASH), api.save("a.txt", "hello world\n", HELLO_HASH))
        assertEquals(listOf("POST" to "${PREFIX}write"), server.calls)
        val body = server.bodies.single()
        assertEquals("a.txt", body.getString("path"))
        assertEquals("hello world\n", body.getString("contents"))
        assertEquals(HELLO_HASH, body.getString("expected_hash"))
        stale = true
        assertEquals(Saved.Stale, api.save("a.txt", "mine", HELLO_HASH))
        assertTrue(runCatching { api.save("a.txt", "mine", "") }.exceptionOrNull() is IllegalArgumentException)
        assertTrue(runCatching { api.save("a.txt", "x".repeat(MAX_EDIT_BYTES.toInt() + 1), HELLO_HASH) }.exceptionOrNull() is IOException)
        assertEquals(2, server.calls.size)
    }

    @Test fun unconfirmedSavesAndOtherRefusalsAreErrors() = runTest {
        var reply: () -> String = { """{"hash":"nope"}""" }
        val api = FakeServer { _, _, _ -> reply() }.api()
        assertTrue(runCatching { api.save("a.txt", "x", HELLO_HASH) }.exceptionOrNull() is IOException)
        reply = { throw ServerError(BUSY, """{"error":"busy"}""") }
        val error = runCatching { api.save("a.txt", "x", HELLO_HASH) }.exceptionOrNull()
        assertEquals(BUSY, (error as ServerError).status)
    }
}
