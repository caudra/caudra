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

internal data class OutputSection(val name: String, val chunks: List<String>)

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

internal fun outputSections(buffer: Buffer): List<OutputSection> {
    val sections = mutableListOf<OutputSection>()
    fun section(label: String, text: String) {
        require(sections.size < MAX_SECTIONS)
        sections.add(OutputSection(label, text.splitOutput()))
    }
    JsonReader(buffer.inputStream().reader()).use { reader ->
        reader.beginObject()
        val kind = reader.nextName()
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
                        section(if (truncated) "$path (partial)" else path, patch)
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
                kind == "Shell" && field == "stdout" -> section("Standard output", reader.nextString())
                kind == "Shell" && field == "stderr" -> section("Standard error", reader.nextString())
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
