package ai.caudra.android.apps

import ai.caudra.android.network.Server
import ai.caudra.android.network.ServerClient
import ai.caudra.android.network.ServerError
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import org.json.JSONArray
import org.json.JSONObject

internal const val MAX_INPUT_BYTES = 256 * 1024
internal const val APP_CHANGED = "This app changed. Go back to Apps and open the new version."
internal const val NO_RESULT = "No result received. Check the app’s runs before trying again."
internal val toolName = Regex("[a-zA-Z_$][a-zA-Z0-9_$]{0,63}")
private val appName = Regex("[a-z][a-z0-9_]{0,31}")
private val revisionId = Regex("[a-zA-Z0-9_-]+")

internal enum class Health(val label: String) {
    Failing("Failing"), Unknown("Outcome unknown"), NeedsSetup("Needs setup"),
    Limited("Limited"), Paused("Paused"), Ok("Ready");

    val attention get() = this != Ok && this != Paused
}

internal data class AppSummary(
    val name: String,
    val description: String,
    val revision: String,
    val ui: Boolean,
    val health: Health,
    val running: String?,
    val tools: List<AppTool>,
    val changesAt: Long? = null,
) {
    val path get() = "/api/apps/$name"
    val versionPath get() = "$path/versions/$revision"

    fun matches(query: String) = listOf(name, description).any { it.contains(query, true) } ||
        tools.any { it.name.contains(query, true) || it.description.contains(query, true) }
}

internal data class AppTool(
    val name: String,
    val description: String,
    val readOnly: Boolean,
    val destructive: Boolean,
)

internal class ToolCall(val tool: AppTool, val input: Any) {
    fun body(revision: String, approval: String?) = JSONObject()
        .put("revision", revision).put("tool", tool.name).put("input", input)
        .apply { if (approval != null) put("confirm", "once").put("approval", approval) }
}

internal class Confirmation(
    val approval: String,
    val description: String,
    val destructive: Boolean,
    val connections: List<String>,
)

internal sealed interface Outcome {
    class Success(val value: Any) : Outcome
    class Failure(val kind: String, val message: String) : Outcome
}

internal class RevisionChanged : Exception()
internal class FrameTicket(val origin: String, val frame: String) {
    val url get() = "$origin/apps/frame/$frame"
}

private fun JSONObject.string(key: String) = get(key) as String
private fun JSONObject.flag(key: String) = get(key) as Boolean
private fun <T> JSONArray.objects(read: (JSONObject) -> T) = List(length()) { read(getJSONObject(it)) }

internal fun parseApps(json: String): List<AppSummary> = JSONObject(json).getJSONArray("apps").objects { app ->
    val tools = app.getJSONArray("tools").objects { tool ->
        AppTool(
            tool.string("name").also { require(toolName.matches(it)) },
            tool.string("description"), tool.flag("read_only"), tool.flag("destructive"),
        )
    }
    require(tools.distinctBy { it.name }.size == tools.size)
    AppSummary(
        app.string("name").also { require(appName.matches(it)) },
        app.string("description"),
        app.string("revision").also { require(revisionId.matches(it)) },
        app.flag("ui"),
        health(app.string("health")),
        app.optJSONObject("running")?.string("tool"),
        tools,
        (app.opt("changes_at") as? Number)?.toLong(),
    )
}.also { apps -> require(apps.distinctBy { it.name }.size == apps.size) }.sortedBy { it.health }

internal fun jsonText(value: Any): String = when (value) {
    is String -> JSONObject.quote(value)
    else -> value.toString()
}

private fun sameInput(a: Any, b: Any): Boolean = when {
    a is JSONObject && b is JSONObject -> a.length() == b.length() && a.keys().asSequence().all {
        b.has(it) && sameInput(a.get(it), b.get(it))
    }
    a is JSONArray && b is JSONArray -> a.length() == b.length() && (0 until a.length()).all {
        sameInput(a.get(it), b.get(it))
    }
    a is Number && b is Number -> a.toString().toBigDecimal().compareTo(b.toString().toBigDecimal()) == 0
    else -> a == b
}

internal fun connectionEvidence(connection: JSONObject): String = with(connection) {
    val service = string("service")
    val methods = getJSONArray("methods")
    val grants = (0 until methods.length()).joinToString { index ->
        val name = methods.get(index) as String
        if (service == "mcp" && name.endsWith('*')) "${name.dropLast(1)} (writes)" else name
    }
    buildString {
        appendLine("${string("label")} · $service")
        string("identity").takeIf { it.isNotBlank() }?.let { appendLine("Account: $it") }
        appendLine("Connection: ${string("connection")}")
        appendLine("Role: ${string("role")}")
        append("Access: $grants")
    }
}

internal fun ToolCall.confirmation(conflict: JSONObject, previous: String?): Confirmation {
    require(conflict.string("reason") == "confirm" && conflict.string("tool") == tool.name)
    require(sameInput(input, conflict.get("input")))
    val approval = conflict.string("approval")
    require(approval.isNotBlank() && approval != previous)
    return Confirmation(
        approval, conflict.string("description"), conflict.flag("destructive"),
        conflict.getJSONArray("connections").objects(::connectionEvidence),
    )
}

internal class AppsApi(val client: ServerClient, val server: Server) {
    suspend fun list() = parseApps(client.request(server, "GET", "/api/apps"))

    suspend fun open(app: AppSummary): FrameTicket {
        val origin = client.origin(server)
        val path = "${app.versionPath}/frame-ticket"
        val result = try {
            JSONObject(client.request(server, "POST", path, expectedOrigin = origin))
        } catch (error: ServerError) {
            error.conflict()
            throw error
        }
        return parseTicket(origin, result)
    }

    suspend fun release(app: AppSummary, ticket: FrameTicket) {
        client.request(server, "DELETE", "${app.path}/frames/${ticket.frame}", expectedOrigin = ticket.origin)
    }

    suspend fun run(
        app: AppSummary,
        call: ToolCall,
        origin: String? = null,
        confirm: suspend (Confirmation) -> Boolean,
    ): Outcome {
        require(call.tool in app.tools && jsonText(call.input).toByteArray().size <= MAX_INPUT_BYTES)
        var approval: String? = null
        while (true) {
            currentCoroutineContext().ensureActive()
            val result = try {
                JSONObject(client.request(server, "POST", "${app.path}/call", call.body(app.revision, approval), expectedOrigin = origin))
            } catch (error: ServerError) {
                val request = call.confirmation(error.conflict(), approval)
                if (!confirm(request)) return Outcome.Failure("denied", "The user declined the call.")
                approval = request.approval
                continue
            }
            if (result.flag("ok")) return Outcome.Success(result.get("value"))
            val error = result.getJSONObject("error")
            return Outcome.Failure(error.string("kind"), error.string("message"))
        }
    }
}

private fun ServerError.conflict(): JSONObject {
    if (status != 409) throw this
    val conflict = JSONObject(body)
    if (conflict.string("reason") == "revision_changed") throw RevisionChanged()
    return conflict
}
