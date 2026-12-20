package ai.caudra.android.chat

import android.content.ContentResolver
import android.net.Uri
import android.provider.OpenableColumns
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.nio.ByteBuffer
import java.nio.charset.CharacterCodingException
import kotlin.io.encoding.Base64
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.runInterruptible
import org.json.JSONArray
import org.json.JSONObject

internal const val MAX_ATTACHMENTS = 8
internal const val MAX_ATTACHMENT_BYTES = 5 * 1024 * 1024
internal const val MAX_TEXT_BYTES = 512 * 1024
internal const val MAX_PROMPT_WIRE_BYTES = 7 * 1024 * 1024
internal const val UNSUPPORTED_FILE = "Attach a PNG, JPEG, WebP or GIF image, a PDF, or a UTF-8 text file."
internal const val UNREADABLE_FILE = "Could not read this file. Try attaching it again."
internal const val EMPTY_FILE = "This file is empty."
internal const val IMAGE_TOO_LARGE = "Images must be 5 MiB or smaller."
internal const val PDF_TOO_LARGE = "PDFs must be 5 MiB or smaller."
internal const val TEXT_TOO_LARGE = "Keep each message under 512 KiB of text."
internal const val ATTACHMENTS_TOO_LARGE = "Keep attachments under 5 MiB in total, with at most 8 files."
internal const val PROMPT_TOO_LARGE = "This message is too large to send. Remove an attachment or shorten the text."
internal const val PDF_TYPE = "application/pdf"
internal const val TEXT_TYPE = "text/plain"
internal val IMAGE_TYPES = listOf("image/png", "image/jpeg", "image/webp", "image/gif")
private const val IMAGE_NAME = "Image"
private const val PDF_NAME = "Document.pdf"
private const val TEXT_NAME = "Text.txt"
private const val MAX_NAME_CHARS = 128
private const val PDF_HEADER_WINDOW = 1024
private const val BINARY_SNIFF_BYTES = 8 * 1024
private const val BYTE_ORDER_MARK = '\uFEFF'
private const val ALLOWED_CONTROLS = "\t\n\r\u000c"
private const val URI_UNRESERVED = "-_.!~*'()"
private const val HEX = "0123456789ABCDEF"
private val ID = Regex("[0-9A-Za-z_-]{1,64}")
private val FIELDS = setOf("id", "name", "mime", "data", "size")
private val HIDDEN = setOf(CharCategory.CONTROL, CharCategory.FORMAT, CharCategory.LINE_SEPARATOR, CharCategory.PARAGRAPH_SEPARATOR)
private val PNG = byteArrayOf(0x89.toByte()) + "PNG\r\n\u001a\n".encodeToByteArray()
private val JPEG = byteArrayOf(0xff.toByte(), 0xd8.toByte(), 0xff.toByte())
private val GIF87 = "GIF87a".encodeToByteArray()
private val GIF89 = "GIF89a".encodeToByteArray()
private val RIFF = "RIFF".encodeToByteArray()
private val WEBP = "WEBP".encodeToByteArray()
private val PDF_MAGIC = "%PDF-".encodeToByteArray()

internal class AttachmentException(message: String) : Exception(message)

internal data class Attachment(val id: String, val name: String, val mime: String, val data: String, val size: Int) {
    internal val wire by lazy { wireBytes(block().toString()) }

    fun encode(): JSONObject = JSONObject().put("id", id).put("name", name).put("mime", mime).put("data", data).put("size", size)

    fun block(): JSONObject {
        if (mime in IMAGE_TYPES) return JSONObject().put("type", "image").put("mimeType", mime).put("data", data)
        val resource = JSONObject().put("uri", "attachment:$id/${uriComponent(name)}").put("mimeType", mime)
            .put(if (mime == PDF_TYPE) "blob" else "text", data)
        return JSONObject().put("type", "resource").put("resource", resource)
    }

    private fun valid() = ID.matches(id) && name.isNotEmpty() && safeName(name, "") == name && size in 1..MAX_ATTACHMENT_BYTES &&
        when (mime) {
            TEXT_TYPE -> size <= MAX_TEXT_BYTES && isPlain(data) && data.encodeToByteArray().size == size
            PDF_TYPE, in IMAGE_TYPES -> data.length == (size + 2) / 3 * 4 && decoded()?.let { bytes ->
                bytes.size == size && if (mime == PDF_TYPE) hasPdfHeader(bytes) else imageType(bytes) == mime
            } == true
            else -> false
        }

    private fun decoded() = try {
        Base64.decode(data)
    } catch (_: IllegalArgumentException) {
        null
    }

    companion object {
        fun decode(row: JSONObject): Attachment {
            require(row.keys().asSequence().toSet() == FIELDS)
            val attachment = Attachment(row.field("id"), row.field("name"), row.field("mime"), row.field("data"), row.field("size"))
            require(attachment.valid())
            return attachment
        }
    }
}

internal suspend fun readAttachment(resolver: ContentResolver, uri: Uri): Attachment = runInterruptible(Dispatchers.IO) {
    if (uri.scheme != ContentResolver.SCHEME_CONTENT) fail(UNREADABLE_FILE)
    try {
        val name = resolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { cursor ->
            cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME).takeIf { it >= 0 && cursor.moveToFirst() }?.let(cursor::getString)
        }
        (resolver.openInputStream(uri) ?: fail(UNREADABLE_FILE)).use { input ->
            val bytes = input.readAtMost(MAX_ATTACHMENT_BYTES + 1)
            if (bytes.size <= MAX_ATTACHMENT_BYTES && imageType(bytes) != null) imageBounds(bytes)
            attachment(name, bytes)
        }
    } catch (_: IOException) {
        fail(UNREADABLE_FILE)
    } catch (_: SecurityException) {
        fail(UNREADABLE_FILE)
    } catch (_: IllegalArgumentException) {
        fail(UNREADABLE_FILE)
    } catch (_: IllegalStateException) {
        fail(UNREADABLE_FILE)
    }
}

internal fun readAttachment(name: String?, input: InputStream): Attachment = attachment(name, input.readAtMost(MAX_ATTACHMENT_BYTES + 1))

internal fun sharedAttachment(name: String, file: File): Attachment {
    val bytes = file.inputStream().use { it.readAtMost(MAX_ATTACHMENT_BYTES + 1) }
    if (bytes.size <= MAX_ATTACHMENT_BYTES && imageType(bytes) != null) imageBounds(bytes)
    return attachment(name, bytes)
}

private fun attachment(name: String?, bytes: ByteArray): Attachment {
    val image = imageType(bytes)
    val pdf = image == null && bytes.startsWith(PDF_MAGIC)
    val text = if (image == null && !pdf && bytes.size <= MAX_TEXT_BYTES) plainText(bytes) else null
    if (bytes.isEmpty() || text?.isEmpty() == true) fail(EMPTY_FILE)
    val mime = image ?: when {
        pdf -> PDF_TYPE
        text != null -> TEXT_TYPE
        hasPdfHeader(bytes) -> PDF_TYPE
        bytes.size > MAX_TEXT_BYTES && bytes.take(BINARY_SNIFF_BYTES).none { it == 0.toByte() } -> fail(TEXT_TOO_LARGE)
        else -> fail(UNSUPPORTED_FILE)
    }
    if (bytes.size > MAX_ATTACHMENT_BYTES) fail(if (mime == PDF_TYPE) PDF_TOO_LARGE else IMAGE_TOO_LARGE)
    val fallback = when (mime) {
        PDF_TYPE -> PDF_NAME
        TEXT_TYPE -> TEXT_NAME
        else -> IMAGE_NAME
    }
    return Attachment(MessageIds.next(), safeName(name, fallback), mime, text ?: Base64.encode(bytes), text?.encodeToByteArray()?.size ?: bytes.size)
}

internal fun promptBlocks(text: String, files: List<Attachment>): JSONArray = JSONArray().apply {
    textBlock(text)?.let(::put)
    files.forEach { put(it.block()) }
}

internal fun attachmentError(text: String, files: List<Attachment>): String? {
    val textBytes = text.encodeToByteArray().size + files.filter { it.mime == TEXT_TYPE }.sumOf { it.size.toLong() }
    if (textBytes > MAX_TEXT_BYTES) return TEXT_TOO_LARGE
    if (files.size > MAX_ATTACHMENTS || files.sumOf { it.size.toLong() } > MAX_ATTACHMENT_BYTES) return ATTACHMENTS_TOO_LARGE
    val blocks = listOfNotNull(textBlock(text)?.let { wireBytes(it.toString()) }) + files.map { it.wire }
    return PROMPT_TOO_LARGE.takeIf { blocks.sum() + blocks.size.coerceAtLeast(1) + 1 > MAX_PROMPT_WIRE_BYTES }
}

private fun textBlock(text: String) = text.takeIf { it.isNotBlank() }?.let { JSONObject().put("type", "text").put("text", it) }

private fun wireBytes(json: String): Long {
    val plain = json.replace("\\/", "/")
    return plain.encodeToByteArray().size.toLong() + plain.count { it == '/' }
}

private fun fail(copy: String): Nothing = throw AttachmentException(copy)

private inline fun <reified T> JSONObject.field(key: String): T = requireNotNull(opt(key) as? T)

private fun InputStream.readAtMost(limit: Int): ByteArray {
    val out = ByteArrayOutputStream()
    val buffer = ByteArray(DEFAULT_BUFFER_SIZE)
    while (out.size() < limit) {
        val count = read(buffer, 0, minOf(buffer.size, limit - out.size()))
        if (count < 0) break
        if (count == 0) fail(UNREADABLE_FILE)
        out.write(buffer, 0, count)
    }
    return out.toByteArray()
}

private fun ByteArray.startsWith(prefix: ByteArray, at: Int = 0) = size >= at + prefix.size && prefix.indices.all { this[at + it] == prefix[it] }

private fun imageType(bytes: ByteArray) = when {
    bytes.startsWith(PNG) -> "image/png"
    bytes.startsWith(JPEG) -> "image/jpeg"
    bytes.startsWith(GIF87) || bytes.startsWith(GIF89) -> "image/gif"
    bytes.startsWith(RIFF) && bytes.startsWith(WEBP, 8) -> "image/webp"
    else -> null
}

private fun hasPdfHeader(bytes: ByteArray) = (0..minOf(bytes.size, PDF_HEADER_WINDOW) - PDF_MAGIC.size).any { bytes.startsWith(PDF_MAGIC, it) }

private fun plainText(bytes: ByteArray) = try {
    Charsets.UTF_8.newDecoder().decode(ByteBuffer.wrap(bytes)).toString().removePrefix(BYTE_ORDER_MARK.toString()).takeIf(::isPlain)
} catch (_: CharacterCodingException) {
    null
}

private fun isPlain(text: String) = text.indices.all { index ->
    val char = text[index]
    when {
        char.isHighSurrogate() -> text.getOrNull(index + 1)?.isLowSurrogate() == true
        char.isLowSurrogate() -> text.getOrNull(index - 1)?.isHighSurrogate() == true
        else -> !char.isISOControl() || char in ALLOWED_CONTROLS
    }
}

private fun safeName(raw: String?, fallback: String) = (raw ?: "").encodeToByteArray().decodeToString()
    .substringAfterLast('/').substringAfterLast('\\').filterNot { it.category in HIDDEN }
    .take(MAX_NAME_CHARS).trimEnd { it.isHighSurrogate() }.trim()
    .takeUnless { it.isEmpty() || it == "." || it == ".." } ?: fallback

private fun uriComponent(text: String) = buildString {
    for (byte in text.encodeToByteArray()) {
        val code = byte.toInt() and 0xff
        val char = code.toChar()
        if (char in 'a'..'z' || char in 'A'..'Z' || char in '0'..'9' || char in URI_UNRESERVED) append(char)
        else append('%').append(HEX[code shr 4]).append(HEX[code and 0xf])
    }
}
