package ai.caudra.android.chat

import ai.caudra.android.files.safePath
import ai.caudra.android.files.workbenchId
import ai.caudra.android.network.Server
import ai.caudra.android.network.ServerClient
import ai.caudra.android.network.Session
import ai.caudra.android.workspace.Catalog
import ai.caudra.android.workspace.Place
import ai.caudra.android.workspace.parsePlaces
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.json.JSONArray

private const val MAX_FILES = 30

internal class ComposerFiles(private val session: Session?, private val get: suspend (String) -> String) {
    constructor(client: ServerClient, server: Server, session: Session?) : this(session, { client.request(server, "GET", it) })

    private var resolved: Place? = null

    private suspend fun locate(row: Session): Place? {
        val projects = get("${nodePrefix(row.node)}/projects")
        return withContext(Dispatchers.Default) { Catalog(parsePlaces(projects, row.node, row.machine)).forSession(row) }
    }

    suspend fun find(place: Place?, query: String): List<String> {
        val tree = place ?: resolved ?: session?.let { locate(it) }?.also { resolved = it } ?: return emptyList()
        val id = tree.workbenchId() ?: return emptyList()
        val root = tree.root.replace('\\', '/').trimEnd('/') + "/"
        val cwd = (session?.cwd?.takeIf { it.isNotBlank() } ?: tree.root).replace('\\', '/').trimEnd('/') + "/"
        if (tree.root.isBlank() || !cwd.startsWith(root)) return emptyList()
        val prefix = cwd.removePrefix(root)
        val route = "${nodePrefix(tree.node)}/worktrees/${pathSegment(id)}/quick-open"
        val paths = JSONArray(get("$route?q=${pathSegment(prefix + query)}&limit=$MAX_FILES"))
        return (0 until paths.length()).mapNotNull { index ->
            val path = paths.opt(index) as? String ?: return@mapNotNull null
            if (path.startsWith(prefix) && safePath(path)) path.removePrefix(prefix) else null
        }
    }
}
