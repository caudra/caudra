package ai.caudra.android.chat

import ai.caudra.android.files.sha256
import ai.caudra.android.network.Server
import ai.caudra.android.network.ServerClient
import ai.caudra.android.network.json
import ai.caudra.android.network.nodeId
import java.io.IOException
import okhttp3.Response
import org.json.JSONObject

internal const val MAX_ARTIFACT_BYTES = 2 * 1024 * 1024
private const val MAX_TICKET_CHARS = 1024
internal const val HTML_CSP = "sandbox allow-scripts; default-src 'none'; script-src https: 'unsafe-inline'; " +
    "style-src https: 'unsafe-inline'; img-src https: data:; connect-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'self'"
internal const val SVG_CSP = "sandbox; default-src 'none'; style-src 'unsafe-inline'; img-src data:; font-src data:"
private val mediaHash = Regex("[a-f0-9]{64}")
private val ticketQuery = Regex("[A-Za-z0-9_-]{43}(&instance=(?:[A-Za-z0-9_+.-]|%[A-Fa-f0-9]{2}){1,128})?")
private val renderFields = setOf("media", "title", "bytes", "display")
private val mediaFields = setOf("sha256", "bytes", "width", "height")

internal data class ArtifactSource(
    val hash: String,
    val bytes: Int,
    val title: String,
    val svg: Boolean,
    val aspectRatio: Float?,
) : ToolBody {
    suspend fun load(client: ServerClient, server: Server, node: String, session: String): ByteArray {
        require(node == SELF_NODE || nodeId.matches(node))
        require(session.isNotBlank() && mediaHash.matches(hash) && bytes in 1..MAX_ARTIFACT_BYTES)
        val route = if (svg) "svg-frame" else "frame"
        val path = "/media/$hash/$route"
        val hint = pathSegment(session)
        val selection = if (node == SELF_NODE) "" else "&session=$hint"
        val mint = "${nodePrefix(node)}$path-ticket?in_session=$hint$selection"
        try {
            val origin = client.origin(server)
            val text = client.request(server, "POST", mint, expectedOrigin = origin)
            require(text.length <= MAX_TICKET_CHARS)
            val reply = json(text)
            val url = requireNotNull(reply.text("url"))
            val prefix = "/f/$node$path?ticket="
            require(reply.length() == 1 && url.startsWith(prefix))
            val query = requireNotNull(ticketQuery.matchEntire(url.removePrefix(prefix)))
            val pinned = query.groups[1] != null
            require(!pinned || node != SELF_NODE)
            val frame = "$url&in_session=$hint" + if (pinned) "" else selection
            return client.frameResource(server, origin, frame, ::read)
        } catch (_: IOException) {
            throw IOException()
        }
    }

    private fun read(response: Response): ByteArray {
        require(response.code == 200)
        val mime = if (svg) "image/svg+xml" else "text/html; charset=utf-8"
        require(response.headers("Content-Type").singleOrNull().equals(mime, ignoreCase = true))
        val policy = if (svg) SVG_CSP else HTML_CSP
        require(response.headers("Content-Security-Policy").any { header -> header.split(',').any { it.trim() == policy } })
        val body = requireNotNull(response.body)
        require(body.contentLength() == -1L || body.contentLength() == bytes.toLong())
        val source = body.source()
        require(!source.request(bytes + 1L))
        val data = source.readByteArray()
        require(data.size == bytes && sha256(data) == hash)
        return data
    }
}

internal fun artifactSource(kind: String, fields: JSONObject): ArtifactSource? {
    val svg = when (kind) {
        "HtmlRender" -> false
        "SvgRender" -> true
        else -> return null
    }
    if (fields.keys().asSequence().any { it !in renderFields && !(svg && it == "view_box") }) return null
    if (fields.has("display") && fields.text("display") !in listOf("inline", "artifact")) return null
    val media = fields.optJSONObject("media") ?: return null
    if (media.keys().asSequence().any { it !in mediaFields }) return null
    for (key in listOf("width", "height")) {
        if (media.has(key) && (media.opt(key) as? Int ?: -1) < 0) return null
    }
    val hash = media.text("sha256")?.takeIf(mediaHash::matches) ?: return null
    val bytes = media.opt("bytes") as? Int ?: return null
    if (bytes !in 1..MAX_ARTIFACT_BYTES || fields.opt("bytes") != bytes) return null
    val title = if (fields.opt("title") === JSONObject.NULL) "" else fields.text("title") ?: return null
    val label = oneLine(title).ifEmpty { if (svg) "SVG" else "HTML preview" }
    val ratio = if (svg) fields.svgRatio() ?: return null else null
    return ArtifactSource(hash, bytes, label, svg, ratio)
}

private fun JSONObject.svgRatio(): Float? {
    val box = optJSONArray("view_box")?.takeIf { it.length() == 4 } ?: return null
    val bounds = DoubleArray(4)
    for (i in bounds.indices) bounds[i] = (box.opt(i) as? Number)?.toDouble()?.takeIf(Double::isFinite) ?: return null
    if (bounds[2] <= 0 || bounds[3] <= 0) return null
    return (bounds[2] / bounds[3]).toFloat().takeIf { it.isFinite() && it > 0 }
}
