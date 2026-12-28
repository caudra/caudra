package ai.caudra.android.chat

import org.json.JSONArray
import org.json.JSONObject

private const val MAX_NESTED_CALLS = 8
private const val HTML_RENDER = "HtmlRender"
private const val SVG_RENDER = "SvgRender"
private val SCREENSHOT = Regex("^Saved a \\d+x\\d+ screenshot of the page to ")

/** How media came into a conversation, from the weakest role to the strongest. */
internal enum class MediaRole { Viewed, Attached, Made, Result }

internal enum class MediaKind(val label: String, vararg val extensions: String) {
    Image("Image", "png", "jpg", "jpeg", "gif", "webp", "avif", "bmp"),
    Svg("SVG", "svg"),
    Page("Page", "html", "htm"),
    Pdf("PDF", "pdf"),
    Csv("CSV", "csv"),
    Tsv("TSV", "tsv"),
    Markdown("Markdown", "md", "markdown", "mdx"),
    Audio("Audio", "mp3", "wav", "ogg", "oga", "m4a", "flac", "aac", "opus"),
    Video("Video", "mp4", "webm", "mov", "ogv", "m4v"),
    Sheet("Spreadsheet", "xlsx"),
    Drawing("Drawing", "excalidraw");

    companion object {
        fun of(path: String): MediaKind? {
            val extension = path.substringAfterLast('.').lowercase()
            return entries.find { extension in it.extensions }
        }
    }
}

/** What the phone opens media in. */
internal sealed interface MediaView {
    data class Frame(val source: ArtifactSource) : MediaView
    data class Picture(val image: ToolImage) : MediaView
    data class Document(val pdf: ToolImage.Stored) : MediaView
    data class ProjectFile(val path: String) : MediaView
}

/** Media a call or message showed. [hash] is null for a project file, and [view] where the phone has no viewer. */
internal data class ShownMedia(
    val id: String, val kind: MediaKind, val title: String, val role: MediaRole, val hash: String?, val view: MediaView?,
)

/** What a session made or was given, with its versions oldest first. */
internal data class SessionArtifact(
    val id: String, val kind: MediaKind, val title: String, val role: MediaRole, val versions: List<ShownMedia>,
) {
    val group get() = when (role) {
        MediaRole.Result, MediaRole.Made -> ArtifactGroup.Made
        MediaRole.Attached -> ArtifactGroup.Attached
        MediaRole.Viewed -> ArtifactGroup.Viewed
    }
}

internal enum class ArtifactGroup { Made, Attached, Viewed }

private fun baseName(path: String) = path.trimEnd('/').substringAfterLast('/')

private fun JSONObject.hash() = text("sha256")?.takeIf(String::isNotEmpty)

private fun storedMedia(kind: MediaKind, title: String, role: MediaRole, hash: String, view: MediaView?, id: String = "media:$hash") =
    ShownMedia(id, kind, oneLine(title), role, hash, view)

private fun projectFile(path: String, role: MediaRole): ShownMedia? = MediaKind.of(path)?.let { kind ->
    val picture = if (kind == MediaKind.Image) rasterPath(path)?.let { MediaView.Picture(ToolImage.File(it)) } else null
    ShownMedia("file:$path", kind, oneLine(baseName(path)), role, null, picture ?: MediaView.ProjectFile(path))
}

private fun versionRole(action: String?) = when (action) {
    "create" -> MediaRole.Result
    "open", "read" -> MediaRole.Viewed
    else -> MediaRole.Made
}

private fun render(kind: String, fields: JSONObject): ShownMedia? {
    val hash = fields.optJSONObject("media")?.hash() ?: return null
    val title = fields.text("title").orEmpty()
    val view = artifactSource(kind, fields)?.let(MediaView::Frame)
    val display = fields.text("display")
    return if (kind == HTML_RENDER) {
        val role = if (display == "inline") MediaRole.Made else MediaRole.Result
        storedMedia(MediaKind.Page, title.ifEmpty { "HTML preview" }, role, hash, view, if (title.isEmpty()) "media:$hash" else "page:$title")
    } else {
        val role = if (display == "artifact") MediaRole.Result else MediaRole.Made
        storedMedia(MediaKind.Svg, title.ifEmpty { "SVG" }, role, hash, view, if (title.isEmpty()) "media:$hash" else "svg:$title")
    }
}

private fun image(source: JSONObject?, title: String): ShownMedia? {
    val hash = source?.takeIf { it.text("type") == "media" }?.hash() ?: return null
    val type = source.text("media_type")
    val kind = if (type == "image/svg+xml") MediaKind.Svg else MediaKind.Image
    val view = if (type in IMAGE_TYPES) storedImage(source)?.let(MediaView::Picture) else null
    return storedMedia(kind, title.ifEmpty { kind.label }, MediaRole.Viewed, hash, view)
}

private fun savedImage(fields: JSONObject): ShownMedia? {
    val path = fields.text("path").orEmpty()
    val text = fields.text("text").orEmpty()
    val media = fields.optJSONObject("media")
    if (media == null && SCREENSHOT.containsMatchIn(text)) return null
    val kind = if (MediaKind.of(path) == MediaKind.Svg) MediaKind.Svg else MediaKind.Image
    val role = if (fields.optJSONObject("generated") != null) MediaRole.Result else MediaRole.Made
    val title = imageResult("SavedImage", fields).caption
    if (media == null) return projectFile(path, role)?.copy(kind = kind, title = title)
    val view = if (kind == MediaKind.Image) storedImage(media)?.let(MediaView::Picture) else null
    return media.hash()?.let { storedMedia(kind, title, role, it, view) }
}

private fun pages(fields: JSONObject): List<ShownMedia> {
    val shown = fields.optJSONArray("shown")
    return fields.objects("previews").mapIndexedNotNull { index, source ->
        image(source, "${baseName(fields.text("path").orEmpty())}, page ${shown?.opt(index) as? Int ?: (index + 1)}")
    }
}

private fun workspaceVersion(kind: MediaKind, prefix: String, fields: JSONObject): ShownMedia? {
    val path = fields.text("path") ?: return null
    val hash = fields.optJSONObject("media")?.hash() ?: return null
    return storedMedia(kind, baseName(path), versionRole(fields.text("action")), hash, null, "$prefix:$path")
}

private fun outputMedia(output: JSONObject, depth: Int = 0): List<ShownMedia> {
    if (output.opt("deferred") == true) return output.objects("renders").flatMap { it.optJSONObject("output")?.let(::outputMedia).orEmpty() }
    if (depth > MAX_NESTED_CALLS) return emptyList()
    val kind = output.keys().asSequence().singleOrNull() ?: return emptyList()
    val fields = output.optJSONObject(kind) ?: return emptyList()
    return when (kind) {
        "Batch" -> fields.objects("entries").flatMap { it.optJSONObject("output")?.let { nested -> outputMedia(nested, depth + 1) }.orEmpty() }
        "Code" -> fields.objects("calls").flatMap { it.optJSONObject("hosted")?.optJSONObject("output")?.let { nested -> outputMedia(nested, depth + 1) }.orEmpty() }
        "Image" -> listOfNotNull(image(fields.optJSONObject("source"), imageResult(kind, fields).caption))
        "SavedImage" -> listOfNotNull(savedImage(fields))
        HTML_RENDER, SVG_RENDER -> listOfNotNull(render(kind, fields))
        "WriteCode" -> listOfNotNull(fields.text("path")?.let { projectFile(it, MediaRole.Made) })
        "ReadCode" -> listOfNotNull(fields.text("path")?.let { projectFile(it, MediaRole.Viewed) })
        "Sheet" -> listOfNotNull(workspaceVersion(MediaKind.Sheet, "sheet", fields))
        "Drawing" -> listOfNotNull(workspaceVersion(MediaKind.Drawing, "drawing", fields))
        "Pdf" -> pages(fields)
        "Typst" -> pages(fields) + fields.strings("written").mapNotNull { projectFile(it, MediaRole.Result) }.filter { it.kind == MediaKind.Pdf }
        else -> emptyList()
    }
}

/** The media a call showed. Media sent inline has no address to open it by again, so it is left out. */
internal fun toolMedia(output: JSONObject?, documents: JSONArray?): List<ShownMedia> =
    output?.let(::outputMedia).orEmpty() + (0 until (documents?.length() ?: 0)).mapNotNull { index ->
        val document = documents?.optJSONObject(index)
        val stored = document?.optJSONObject("stored") ?: return@mapNotNull null
        document(document.text("filename"), stored.hash() ?: return@mapNotNull null, storedPdf(stored), MediaRole.Viewed)
    }

private fun document(name: String?, hash: String, pdf: ToolImage.Stored?, role: MediaRole) =
    storedMedia(MediaKind.Pdf, name.orEmpty().ifEmpty { "PDF document" }, role, hash, pdf?.let(MediaView::Document))

private fun SentFile.attached(): ShownMedia? {
    val stored = media as? ToolImage.Stored ?: return null
    return when (kind) {
        FileKind.Image -> storedMedia(MediaKind.Image, name ?: "Attached image", MediaRole.Attached, stored.hash, MediaView.Picture(stored))
        FileKind.Pdf -> document(name, stored.hash, stored, MediaRole.Attached)
        FileKind.Text, FileKind.Other -> null
    }
}

internal val Entry.media: List<ShownMedia> get() = when (this) {
    is ToolCall -> media
    is Message -> sent?.files.orEmpty().mapNotNull(SentFile::attached)
    else -> emptyList()
}

/** The session's artifacts, the one changed last first. */
internal fun sessionArtifacts(entries: List<Entry>): List<SessionArtifact> {
    val changed = LinkedHashMap<String, SessionArtifact>()
    for (media in entries.flatMap { it.media }) {
        val known = changed.remove(media.id)
        changed[media.id] = when {
            known == null -> SessionArtifact(media.id, media.kind, media.title, media.role, listOf(media))
            else -> known.copy(
                // A replay repeats the images a tool showed as the user's, so only what the user showed first is attached.
                role = if (media.role == MediaRole.Attached) known.role else maxOf(known.role, media.role),
                versions = if (media.hash == null || media.hash == known.versions.last().hash) known.versions else known.versions + media,
            )
        }
    }
    return changed.values.reversed()
}

internal fun List<SessionArtifact>.filtered(groups: Set<ArtifactGroup>, query: String): List<SessionArtifact> {
    val sought = query.trim()
    return filter { it.group in groups && it.title.contains(sought, ignoreCase = true) }
}
