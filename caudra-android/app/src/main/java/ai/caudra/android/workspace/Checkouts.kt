package ai.caudra.android.workspace

import ai.caudra.android.chat.SELF_NODE
import ai.caudra.android.chat.nodePrefix
import ai.caudra.android.chat.objects
import ai.caudra.android.chat.pathSegment
import ai.caudra.android.chat.text
import ai.caudra.android.network.Session
import ai.caudra.android.network.remoteMachines
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.sync.Semaphore
import kotlinx.coroutines.sync.withPermit
import kotlinx.coroutines.withTimeoutOrNull
import org.json.JSONArray
import org.json.JSONObject

private const val REMOTE_LIMIT = 3
private const val DISCOVERY_MS = 4_000L
private const val NODES = "/api/nodes"

internal data class Remote(val host: String, val path: String)

internal data class Place(
    val label: String, val root: String, val project: String, val tree: String? = null, val branch: String? = null,
    val node: String = SELF_NODE, val machine: String = "", val sessions: Set<String> = emptySet(),
    val remote: Remote? = null,
) {
    val key = JSONArray(listOf(node, project, tree, root, branch)).toString()
    val title get() = if (tree == null) label else "$label · ${branch ?: "Detached HEAD"}"
    val context get() = listOf(title, machine).filter(String::isNotBlank).joinToString(" · ")

    fun matches(query: String) = listOf(title, root, machine, node).any { it.contains(query.trim(), ignoreCase = true) }
}

internal data class Catalog(val places: List<Place>, val incomplete: Boolean = false) {
    private val byNode = places.groupBy(Place::node).mapValues { (_, rows) -> rows.sortedByDescending { it.root.length } }
    private val bySession = buildMap {
        for (place in places) for (id in place.sessions) put(place.node to id, place)
    }

    fun forSession(row: Session): Place? {
        return bySession[row.node to row.id] ?: byNode[row.node]?.firstOrNull {
            val root = it.root.trimEnd('/', '\\')
            val separator = row.cwd.getOrNull(root.length)
            row.cwd == it.root || (row.cwd.startsWith(root) && (separator == '/' || separator == '\\'))
        }
    }
}

private fun JSONObject.ids() = objects("sessions").mapNotNull { it.text("id") }.toSet()

internal fun parsePlaces(text: String, node: String, machine: String): List<Place> = buildList {
    val rows = JSONArray(text)
    for (index in 0 until rows.length()) {
        val project = rows.getJSONObject(index)
        val name = project.getString("name")
        val id = project.getString("id")
        if (project.isNull("worktrees")) {
            add(Place(name, project.getString("root"), id, node = node, machine = machine, sessions = project.ids()))
        } else {
            val trees = project.getJSONArray("worktrees")
            for (i in 0 until trees.length()) {
                val tree = trees.getJSONObject(i)
                val remote = tree.optJSONObject("remote")?.let { Remote(it.getString("host"), it.getString("path")) }
                add(Place(name, tree.getString("root"), id, tree.getString("id"), tree.text("branch"), node, machine, tree.ids(), remote))
            }
        }
    }
}

internal suspend fun catalog(machine: String, get: suspend (String) -> String): Catalog = coroutineScope {
    val local = async { parsePlaces(get("${nodePrefix(SELF_NODE)}/projects"), SELF_NODE, machine) }
    val remote = try {
        withTimeoutOrNull(DISCOVERY_MS) {
            val limit = Semaphore(REMOTE_LIMIT)
            remoteMachines(JSONArray(get(NODES)), forCreation = true).map { (node, label) ->
                async {
                    limit.withPermit {
                        try {
                            parsePlaces(get("${nodePrefix(node)}/projects"), node, label)
                        } catch (cancelled: CancellationException) {
                            throw cancelled
                        } catch (_: Exception) {
                            null
                        }
                    }
                }
            }.awaitAll()
        }
    } catch (cancelled: CancellationException) {
        throw cancelled
    } catch (_: Exception) {
        null
    }
    Catalog(local.await() + remote.orEmpty().filterNotNull().flatten(), remote == null || null in remote)
}

internal suspend fun Place.available(get: suspend (String) -> String): Boolean {
    if (node != SELF_NODE && remoteMachines(JSONArray(get(NODES)), forCreation = true).none { it.key == node }) return false
    val current = parsePlaces(get("${nodePrefix(node)}/projects"), node, machine)
    if (project.isEmpty() && current.isEmpty()) {
        val folders = JSONObject(get("${nodePrefix(node)}/folders"))
        return (folders.text("home") ?: folders.text("path")) == root
    }
    return current.any { it.key == key }
}

internal data class Fresh(val branch: String = "", val base: String = "") {
    fun request(source: Place) = JSONObject().put("source", requireNotNull(source.tree))
        .put("expected_branch", source.branch ?: JSONObject.NULL)
        .put("branch", branch.trim().ifEmpty { null }).put("base", base.trim().ifEmpty { null })

    fun created(source: Place, reply: String): Place {
        val tree = JSONObject(reply)
        val id = requireNotNull(tree.text("id"))
        val root = requireNotNull(tree.text("root"))
        val name = requireNotNull(tree.text("branch"))
        require(tree.opt("main") == false && id.isNotBlank() && id != source.tree && root.isNotBlank() && root != source.root)
        require(name.isNotBlank() && (branch.isBlank() || branch.trim() == name))
        return source.copy(tree = id, root = root, branch = name, sessions = emptySet())
    }
}

internal fun Place.freshPath() = "${nodePrefix(node)}/projects/${pathSegment(project)}/worktrees/fresh"
