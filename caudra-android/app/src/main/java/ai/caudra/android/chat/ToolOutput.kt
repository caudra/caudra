package ai.caudra.android.chat

import android.util.JsonReader
import android.util.JsonToken
import kotlinx.coroutines.withTimeoutOrNull
import okio.Buffer
import org.json.JSONObject

internal const val OUTPUT_METHOD = "_caudra/tool/output"
internal const val MAX_OUTPUT_BYTES = 32 * 1024 * 1024
private const val PAGE_BYTES = 64 * 1024
private const val PAGE_TIMEOUT = 30_000L
private const val MAX_HANDLE = 256
private const val TEXT_CHUNK = 2048
private const val MAX_SECTIONS = 128
private val pageFields = setOf("handle", "bytes", "offset", "nextOffset", "text")
private val CODE_SECTIONS = mapOf("code" to "Source", "stdout" to "Printed", "result" to "Returned")
private val INDEX_SECTIONS = mapOf("skeleton" to "Outline", "listing" to "Entries")
private const val MATCH_MARK = ": "
private const val CONTEXT_MARK = "- "
private const val GROUP_BREAK = "  …\n"
private const val LINE_INDENT = "  "
private const val BLOCK_BREAK = "\n\n"

internal data class OutputRef(val call: String, val handle: String, val bytes: Int) {
    companion object {
        fun parse(call: String, data: JSONObject): OutputRef? {
            if (data.opt("deferred") != true || call.isBlank()) return null
            val handle = data.text("handle")?.takeIf { it.length in 1..MAX_HANDLE && safeText(it) } ?: return null
            val bytes = data.opt("bytes") as? Int ?: return null
            return if (bytes > 0) OutputRef(call, handle, bytes) else null
        }
    }

    suspend fun fetch(session: String, read: suspend (JSONObject) -> JSONObject): Buffer {
        require(bytes in 1..MAX_OUTPUT_BYTES)
        val buffer = Buffer()
        while (buffer.size < bytes) {
            val offset = buffer.size.toInt()
            val params = JSONObject().put("sessionId", session).put("toolCallId", call).put("handle", handle)
                .put("offset", offset).put("limit", PAGE_BYTES)
            val page = checkNotNull(withTimeoutOrNull(PAGE_TIMEOUT) { read(params) })
            require(page.keys().asSequence().toSet() == pageFields && page.text("handle") == handle)
            require(page.opt("bytes") == bytes && page.opt("offset") == offset)
            val text = requireNotNull(page.text("text"))
            require(text.length in 1..PAGE_BYTES)
            val next = if (page.isNull("nextOffset")) bytes else (page.opt("nextOffset") as? Int)?.takeIf { it < bytes }
            require(next != null && next - offset in minOf(PAGE_BYTES - 3, bytes - offset)..PAGE_BYTES)
            val chunk = text.encodeToByteArray(throwOnInvalidSequence = true)
            require(chunk.size == next - offset)
            buffer.write(chunk)
        }
        return buffer
    }
}

internal data class OutputSection(
    val name: String, val chunks: List<String>, val patch: Boolean = false, val shell: Boolean = false, val media: ToolBody.Media? = null,
)

private fun String.splitOutput(): List<String> = buildList {
    var start = 0
    while (start < length) {
        var end = minOf(start + TEXT_CHUNK, length)
        if (end < length) {
            val line = (end - 1 downTo start + TEXT_CHUNK / 2).firstOrNull { this@splitOutput[it] == '\n' }
            if (line != null) end = line + 1
            if (this@splitOutput[end - 1].isHighSurrogate()) end--
        }
        add(substring(start, end))
        start = end
    }
}

private fun JsonReader.grepText(): String = buildString {
    beginArray()
    while (hasNext()) {
        beginObject()
        var path = ""
        val lines = StringBuilder()
        while (hasNext()) when (nextName()) {
            "path" -> path = nextString()
            "groups" -> {
                beginArray()
                while (hasNext()) {
                    beginObject()
                    while (hasNext()) if (nextName() == "lines") {
                        if (lines.isNotEmpty()) lines.append(GROUP_BREAK)
                        grepLines(lines)
                    } else skipValue()
                    endObject()
                }
                endArray()
            }
            else -> skipValue()
        }
        endObject()
        append(path).append('\n').append(lines)
    }
    endArray()
}

private fun JsonReader.grepLines(lines: StringBuilder) {
    beginArray()
    while (hasNext()) {
        beginObject()
        var number = 0L
        var text = ""
        var match = false
        while (hasNext()) when (nextName()) {
            "line_nr" -> number = nextLong()
            "text" -> text = nextString()
            "is_match" -> match = nextBoolean()
            else -> skipValue()
        }
        endObject()
        lines.append(LINE_INDENT).append(number).append(if (match) MATCH_MARK else CONTEXT_MARK).append(text).append('\n')
    }
    endArray()
}

private fun JsonReader.mcpText(): String = buildString {
    beginArray()
    while (hasNext()) {
        beginObject()
        while (hasNext()) if (nextName() == "text" && peek() == JsonToken.STRING) {
            if (isNotEmpty()) append(BLOCK_BREAK)
            append(nextString())
        } else skipValue()
        endObject()
    }
    endArray()
}

private fun JsonReader.imageFields(source: Boolean = false): JSONObject {
    val fields = JSONObject()
    beginObject()
    while (hasNext()) {
        val name = nextName()
        when (name) {
            "text", "path", "type", "media_type", "sha256", "data" -> if (peek() == JsonToken.STRING) fields.put(name, nextString()) else skipValue()
            "bytes" -> if (peek() == JsonToken.NUMBER) fields.put(name, nextInt()) else skipValue()
            "source", "media" -> if (!source) fields.put(name, imageFields(source = true)) else skipValue()
            else -> skipValue()
        }
    }
    endObject()
    return fields
}

internal fun outputSections(buffer: Buffer): List<OutputSection> {
    val sections = mutableListOf<OutputSection>()
    fun section(label: String, text: String, diff: Boolean = false, shell: Boolean = false) {
        require(sections.size < MAX_SECTIONS)
        sections.add(OutputSection(label, text.splitOutput(), diff, shell))
    }
    JsonReader(buffer.inputStream().reader()).use { reader ->
        reader.beginObject()
        val kind = reader.nextName()
        if (kind == "Image" || kind == "SavedImage") {
            val media = imageResult(kind, reader.imageFields())
            reader.endObject()
            require(reader.peek() == JsonToken.END_DOCUMENT)
            return listOf(OutputSection("Image", listOf(media.caption), media = media.takeIf { it.image != null }))
        }
        reader.beginObject()
        while (reader.hasNext()) {
            val field = reader.nextName()
            when {
                kind == "Diff" && field == "before" -> section("Before", reader.nextString())
                kind == "Diff" && field == "after" -> section("After", reader.nextString())
                kind == "Patch" && field == "files" -> {
                    reader.beginArray()
                    while (reader.hasNext()) {
                        reader.beginObject()
                        var path = "Change"
                        var patch = ""
                        var truncated = false
                        while (reader.hasNext()) when (reader.nextName()) {
                            "path" -> path = reader.nextString()
                            "patch" -> patch = reader.nextString()
                            "truncated" -> truncated = reader.nextBoolean()
                            else -> reader.skipValue()
                        }
                        reader.endObject()
                        section(if (truncated) "$path (partial)" else path, patch, diff = true)
                    }
                    reader.endArray()
                }
                field == "lines" && kind in listOf("ReadCode", "WriteCode") -> {
                    reader.beginArray()
                    val lines = buildString {
                        var first = true
                        while (reader.hasNext()) {
                            if (!first) appendLine()
                            append(reader.nextString())
                            first = false
                        }
                    }
                    reader.endArray()
                    section("Contents", lines)
                }
                kind == "Shell" && field == "stdout" -> section("Standard output", reader.nextString(), shell = true)
                kind == "Shell" && field == "stderr" -> section("Standard error", reader.nextString(), shell = true)
                kind == "GrepResult" && field == "entries" -> section("Matches", reader.grepText())
                kind == "Mcp" && field == "blocks" -> section("Output", reader.mcpText())
                kind == "Code" && field in CODE_SECTIONS && reader.peek() == JsonToken.STRING -> section(CODE_SECTIONS.getValue(field), reader.nextString())
                kind == "Index" && field in INDEX_SECTIONS && reader.peek() == JsonToken.STRING -> section(INDEX_SECTIONS.getValue(field), reader.nextString())
                field == "text" && reader.peek() == JsonToken.STRING -> section("Output", reader.nextString())
                else -> reader.skipValue()
            }
        }
        reader.endObject()
        reader.endObject()
        require(reader.peek() == JsonToken.END_DOCUMENT)
    }
    return sections.filter { it.chunks.isNotEmpty() }.ifEmpty { sections }
}
