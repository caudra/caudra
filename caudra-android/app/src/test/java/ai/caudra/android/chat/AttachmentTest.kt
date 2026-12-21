package ai.caudra.android.chat

import java.io.ByteArrayInputStream
import java.io.InputStream
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

private val PNG_BYTES = byteArrayOf(0x89.toByte()) + "PNG\r\n\u001a\nrest".encodeToByteArray()
private val PDF_BYTES = ("%PDF" + "-1.7\n%\u00e2\u00e3\n").encodeToByteArray()

class AttachmentTest {
    private fun read(bytes: ByteArray, name: String? = null) = readAttachment(name, ByteArrayInputStream(bytes))
    private fun refusal(bytes: ByteArray) = assertThrows(AttachmentException::class.java) { read(bytes) }.message
    private fun roundTrip(attachment: Attachment) = Attachment.decode(JSONObject(attachment.encode().toString()))

    @Test fun sniffsContentAndCleansNamesWhateverThePickerClaims() {
        val image = read(PNG_BYTES, "../secret/\u202Egnp.exe\u0000 ")
        assertEquals("image/png", image.mime)
        assertEquals("gnp.exe", image.name)
        assertEquals(PNG_BYTES.size, image.size)
        assertEquals(image, roundTrip(image))
        assertEquals("image", image.block().getString("type"))

        val pdf = read(PDF_BYTES, "Report Q1.pdf")
        val resource = pdf.block().getJSONObject("resource")
        assertEquals(PDF_TYPE, resource.getString("mimeType"))
        assertEquals("attachment:${pdf.id}/Report%20Q1.pdf", resource.getString("uri"))
        assertEquals(pdf.data, resource.getString("blob"))
        assertEquals(pdf, roundTrip(pdf))

        val text = read("\uFEFFhé\n".encodeToByteArray(), "  ")
        assertEquals(TEXT_TYPE, text.mime)
        assertEquals("hé\n", text.data)
        assertEquals(4, text.size)
        assertEquals("Text.txt", text.name)
        assertEquals("hé\n", text.block().getJSONObject("resource").getString("text"))
        assertEquals(text, roundTrip(text))
    }

    @Test fun refusesEmptyBinaryMalformedAndOversizedFiles() {
        assertEquals(EMPTY_FILE, refusal(ByteArray(0)))
        assertEquals(UNSUPPORTED_FILE, refusal(byteArrayOf(0, 1, 2)))
        assertEquals(UNSUPPORTED_FILE, refusal(byteArrayOf(0xc3.toByte(), 0x28)))
        assertEquals(UNSUPPORTED_FILE, refusal(byteArrayOf(0, 0, 0, 0x18) + "ftypheic".encodeToByteArray()))
        assertEquals(TEXT_TOO_LARGE, refusal(ByteArray(MAX_TEXT_BYTES + 1) { 'a'.code.toByte() }))
        assertEquals(PDF_TOO_LARGE, refusal(PDF_BYTES + ByteArray(MAX_ATTACHMENT_BYTES)))
    }

    @Test fun stopsReadingAStreamThatNeverEnds() {
        val endless = object : InputStream() {
            var served = 0
            override fun read() = (if (served < PNG_BYTES.size) PNG_BYTES[served].toInt() and 0xff else 0).also { served++ }
        }
        assertEquals(IMAGE_TOO_LARGE, assertThrows(AttachmentException::class.java) { readAttachment(null, endless) }.message)
        assertEquals(MAX_ATTACHMENT_BYTES + 1, endless.served)
    }

    @Test fun stalledStreamsFailInsteadOfSpinning() {
        val stalled = object : InputStream() {
            override fun read() = 0
            override fun read(b: ByteArray, off: Int, len: Int) = 0
        }
        assertEquals(UNREADABLE_FILE, assertThrows(AttachmentException::class.java) { readAttachment(null, stalled) }.message)
    }

    @Test fun decodeRejectsTamperedRows() {
        val image = read(PNG_BYTES, "a.png")
        val text = read("plain".encodeToByteArray(), "a.txt")
        val tampered = listOf(
            image.encode().put("mime", "image/jpeg"),
            image.encode().put("size", image.size + 1),
            image.encode().put("size", image.size.toString()),
            image.encode().put("name", "../a.png"),
            image.encode().put("id", "a/b"),
            image.encode().put("extra", true),
            image.encode().put("mime", "image/svg+xml"),
            text.encode().put("data", "pla\u0000n"),
            text.encode().put("data", "pla\uD800n").put("size", 5),
            text.encode().put("size", 4),
        )
        tampered.forEach { row -> assertTrue(runCatching { Attachment.decode(row) }.isFailure) }
    }

    @Test fun limitsCombinedCountBytesAndWireSize() {
        val text = read("note".encodeToByteArray(), "n.txt")
        assertNull(attachmentError("hello", List(MAX_ATTACHMENTS) { text }))
        assertEquals(ATTACHMENTS_TOO_LARGE, attachmentError("", List(MAX_ATTACHMENTS + 1) { text }))
        assertEquals(TEXT_TOO_LARGE, attachmentError("a".repeat(MAX_TEXT_BYTES), listOf(text)))
        val size = MAX_ATTACHMENT_BYTES - 1
        val large = Attachment("id", "big.png", "image/png", "A".repeat((size + 2) / 3 * 4), size)
        assertNull(attachmentError("hi", listOf(large)))
        assertEquals(ATTACHMENTS_TOO_LARGE, attachmentError("", listOf(large, text)))
        assertEquals(PROMPT_TOO_LARGE, attachmentError("\"".repeat(MAX_TEXT_BYTES), listOf(large)))
    }

    @Test fun promptBlocksSkipBlankTextAndKeepOrder() {
        val image = read(PNG_BYTES)
        val text = read("x".encodeToByteArray())
        assertEquals(2, promptBlocks("  \n", listOf(image, text)).length())
        val blocks = promptBlocks("hi", listOf(image, text))
        assertEquals(listOf("text", "image", "resource"), List(blocks.length()) { blocks.getJSONObject(it).getString("type") })
    }
}
