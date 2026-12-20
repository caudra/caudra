package ai.caudra.android.apps

import okhttp3.HttpUrl.Companion.toHttpUrlOrNull
import org.json.JSONObject

internal const val MAX_MESSAGE = 300_000
private const val MAX_PENDING = 16
private const val MAX_SAFE_ID = 9_007_199_254_740_991L
private val frameId = Regex("[a-zA-Z0-9_-]+")
private val filePath = Regex("(?:app|runtime)/(?:[a-zA-Z0-9_.-]+/)*[a-zA-Z0-9_.-]+\\.(?:js|mjs|css)")

internal fun parseTicket(origin: String, result: JSONObject): FrameTicket {
    val url = requireNotNull(origin.toHttpUrlOrNull())
    require(url.username.isEmpty() && url.password.isEmpty() && url.encodedPath == "/")
    require(url.query == null && url.fragment == null && url.toString() == "$origin/")
    val frame = result.get("frame") as String
    require(frameId.matches(frame) && result.get("url") == "/apps/frame/$frame")
    return FrameTicket(origin, frame)
}

internal fun filesPrefix(origin: String, policies: List<String>): String? {
    val entries = policies.flatMap { it.split(',') }.map { it.trim() }
    val root = "$origin/apps/files/"
    val policy = entries.firstOrNull { it.startsWith("sandbox ") } ?: return null
    val cap = policy.substringAfter(root, "").substringBefore('/')
    if (!frameId.matches(cap)) return null
    val files = "$root$cap/"
    val prefix = Regex.escape(files)
    val sandbox = Regex(
        "sandbox allow-scripts allow-forms; default-src 'none'; script-src 'nonce-[A-Za-z0-9_-]+' $prefix; " +
            "style-src $prefix; connect-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'self'",
    )
    val scripts = Regex("script-src 'sha256-[A-Za-z0-9+/]+=*' $prefix")
    return files.takeIf { sandbox.matches(policy) && entries.any(scripts::matches) }
}

internal fun allowedFile(files: String, address: String): Boolean {
    if (!address.startsWith(files)) return false
    val path = address.removePrefix(files)
    return path.length <= 2048 && path.split('/').none { it == "." || it == ".." || it.isEmpty() } && filePath.matches(path)
}

internal fun envelope(kind: String): JSONObject = JSONObject()
    .put("type", "caudra-app").put("v", 1).put("kind", kind)

internal fun reply(id: Long, outcome: Outcome): JSONObject {
    val message = envelope("reply").put("id", id)
    return when (outcome) {
        is Outcome.Success -> message.put("ok", true).put("value", outcome.value)
        is Outcome.Failure -> message.put("ok", false).put(
            "error", JSONObject().put("kind", outcome.kind).put("message", outcome.message.take(4000)),
        )
    }
}

internal sealed interface FrameEvent {
    data object Mounted : FrameEvent
    class Error(val message: String) : FrameEvent
    class Call(val id: Long, val request: ToolCall) : FrameEvent
    class Refused(val id: Long, val failure: Outcome.Failure) : FrameEvent
}

internal fun frameEvent(message: JSONObject, app: AppSummary, pending: Set<Long>): FrameEvent? {
    val version = message.get("v")
    require(message.get("type") == "caudra-app" && (version == 1 || version == 1L))
    when (message.get("kind")) {
        "mounted" -> return FrameEvent.Mounted
        "error" -> return FrameEvent.Error((message.get("message") as String).take(4000))
        "call" -> Unit
        else -> throw IllegalArgumentException()
    }
    val number = message.get("id")
    require(number is Int || number is Long)
    val id = (number as Number).toLong()
    require(id in 1..MAX_SAFE_ID)
    if (id in pending) return null
    val name = message.get("tool") as String
    require(toolName.matches(name))
    if (pending.size >= MAX_PENDING) return FrameEvent.Refused(id, Outcome.Failure("busy", "Too many calls in progress."))
    val tool = app.tools.firstOrNull { it.name == name }
        ?: return FrameEvent.Refused(id, Outcome.Failure("unknown_tool", "This app has no tool named $name."))
    val input = if (message.isNull("input")) JSONObject() else message.get("input")
    if (jsonText(input).toByteArray().size > MAX_INPUT_BYTES) {
        return FrameEvent.Refused(id, Outcome.Failure("invalid_input", "The input exceeds 256 KB."))
    }
    return FrameEvent.Call(id, ToolCall(tool, input))
}
