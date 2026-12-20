package ai.caudra.android.review

import ai.caudra.android.network.Server
import ai.caudra.android.network.ServerClient
import ai.caudra.android.network.ServerError
import java.io.IOException
import java.net.URLEncoder
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.withContext
import org.json.JSONException
import org.json.JSONObject

private const val NOT_FOUND = 404
private const val RECENT_COMMITS = 20
private const val GRAPH_PAGE = 100
private const val INTEGRATIONS = "/api/integrations"
private const val UNREADABLE = "The server sent a reply this app cannot read."
private const val FAILED = "Something went wrong."

internal object Notes {
    const val NO_REMOTE = "No remote"
    const val REMOTE_UNKNOWN = "Remote unknown"
    const val BRANCH_UNKNOWN = "Branch unknown"
    const val AMBIGUOUS = "Multiple pull request candidates"
    const val NO_PR = "No linked pull request"
    const val MOVED_PR = "The pull request head moved"
    const val OTHER_CHECKS = "Checks ran on a different commit"
    const val OTHER_PR = "The pull request is at another commit"
    const val UNTESTED = "The forge did not identify the tested commit."
    const val EDITS = "Checks do not cover uncommitted edits"
    const val MOVED = "The checkout moved. Refresh the receipt."
    const val NO_HUB = "This server does not offer code host integrations."
    const val NOT_CONNECTED = "No code host is connected for this repository."
    const val OFFLINE = "Could not reach the code host service."
    const val RETRY = "Retry after"
    const val NO_REVISION = "Revision unknown"
}

private fun encode(value: String): String = URLEncoder.encode(value, "UTF-8").replace("+", "%20")

private fun withQuery(path: String, query: List<Pair<String, String>>) =
    if (query.isEmpty()) path else path + "?" + query.joinToString("&") { (key, value) -> "$key=${encode(value)}" }

private fun serverReason(error: ServerError): JSONObject? = try {
    JSONObject(error.body).takeIf { it.has("error") }
} catch (_: JSONException) {
    null
}

internal fun failure(error: Throwable): String = when (error) {
    is ServerError -> serverReason(error)?.optString("error")?.takeIf { it.isNotBlank() } ?: error.message ?: FAILED
    is JSONException, is IllegalArgumentException -> UNREADABLE
    else -> error.message ?: FAILED
}

private fun forgeFailure(error: Exception): String {
    if (error is ServerError) {
        val body = serverReason(error)
        val reason = body?.optString("reason")?.takeIf { it.isNotBlank() }
        if (reason == null) return if (error.status == NOT_FOUND) Notes.NO_HUB else failure(error)
        val text = if (reason == "not_connected") Notes.NOT_CONNECTED else "${words(reason)}: ${body.optString("error")}"
        return body.text("retry_at")?.let { "$text · ${Notes.RETRY} $it" } ?: text
    }
    return if (error is IOException) "${Notes.OFFLINE} ${error.message.orEmpty()}".trim() else failure(error)
}

private suspend fun <T> parsed(text: String, parse: (String) -> T): T = withContext(Dispatchers.Default) { parse(text) }

internal class ReviewApi(private val client: ServerClient, private val server: Server, node: String) {
    private val prefix = "/api/n/$node"

    suspend fun get(path: String, query: List<Pair<String, String>> = emptyList()): String =
        client.request(server, "GET", withQuery(path, query))

    suspend fun worktree(session: String): Worktree? {
        val trees = parsed(get("$prefix/projects"), ::parseWorktrees)
        trees.firstOrNull { session in it.sessions }?.let { return it }
        val cwd = try {
            JSONObject(get("$prefix/sessions/${encode(session)}")).text("cwd")
        } catch (error: ServerError) {
            if (error.status == NOT_FOUND) null else throw error
        }
        return selectWorktree(trees, session, cwd)
    }

    fun git(tree: Worktree) = GitApi(this, "$prefix/worktrees/${encode(tree.id)}/")

    suspend fun sessionCommits(tree: Worktree, session: String): List<SessionCommit> = try {
        val query = listOf("commits" to "$RECENT_COMMITS", "cards" to "1", "worktree" to tree.id)
        parsed(get("$prefix/overview", query)) { parseSessionCommits(it, session) }
    } catch (error: ServerError) {
        if (error.status == NOT_FOUND) emptyList() else throw error
    }

    suspend fun review(local: Checkout): Review {
        val status = local.status
        val (host, repo) = status.remote
            ?: return Review(note = if (local.remotes.isEmpty()) Notes.NO_REMOTE else Notes.REMOTE_UNKNOWN)
        val branch = local.branch
        if (branch == null || status.branch != branch) return Review(note = Notes.BRANCH_UNKNOWN)
        val where = listOf("host" to host, "repo" to repo)
        var request: ChangeRequest? = null
        return try {
            val (items, more) = parsed(get("$INTEGRATIONS/change-requests", where + listOf("branch" to branch, "state" to "all")), ::parseChangeRequests)
            val candidates = items.filter { it.headRef == branch }
            val matching = candidates.filter { it.headSha == local.head }.ifEmpty { candidates }
            if (more || matching.size > 1) return Review(note = Notes.AMBIGUOUS)
            val found = matching.firstOrNull() ?: return Review(note = Notes.NO_PR)
            request = found
            val (checks, tested) = parsed(get("$INTEGRATIONS/change-requests/${found.number}/checks", where), ::parseChecks)
            val after = parsed(get("$INTEGRATIONS/change-requests/${found.number}", where), ::parseChangeRequest)
            request = after
            when {
                tested == null -> Review(after, note = Notes.UNTESTED)
                after.headSha != found.headSha || after.headRef != branch -> Review(after, stale = Notes.MOVED_PR)
                tested != after.headSha -> Review(after, stale = Notes.OTHER_CHECKS)
                local.head == null -> Review(after, note = Notes.NO_REVISION)
                else -> Review(after, checks, stale = when {
                    local.head != after.headSha -> Notes.OTHER_PR
                    checks.isNotEmpty() && status.dirty -> Notes.EDITS
                    else -> null
                })
            }
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (error: Exception) {
            Review(request, note = forgeFailure(error))
        }
    }
}

internal class GitApi(private val api: ReviewApi, private val base: String) {
    private suspend fun <T> read(path: String, query: List<Pair<String, String>> = emptyList(), parse: (String) -> T): T =
        parsed(api.get(base + path, query), parse)

    suspend fun graph(source: Source?, offset: Int, limit: Int = GRAPH_PAGE) = read(
        "git/graph", listOfNotNull(source?.let { "source" to it.wire }, "offset" to "$offset", "limit" to "$limit"), ::parseGraph,
    )

    suspend fun commit(id: String) = read("git/commit", listOf("id" to id), ::parseCommit)

    suspend fun range(base: String, head: String) = read("git/range", listOf("base" to base, "head" to head), ::parseFiles)

    suspend fun diff(query: DiffQuery) = read("git/diff", query.parameters(), ::parseDiff)

    suspend fun summary(query: DiffQuery) = read("git/summary", query.parameters()) { JSONObject(it).getString("text") }

    suspend fun checkout(): Checkout = coroutineScope {
        val refs = async { read("git/refs", parse = ::parseRefs) }
        val status = async { read("git/status", parse = ::parseStatus) }
        val found = refs.await()
        val branch = found.current
        val head = if (branch == null) graph(null, 0, 1).head else found.branches[branch]
        Checkout(head, status.await(), found.upstream, branch, found.remoteNames)
    }
}
