package ai.caudra.android.share

import android.content.ContentResolver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.CancellationSignal
import android.os.Process
import android.provider.OpenableColumns
import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants
import androidx.core.content.IntentCompat
import java.io.Closeable
import java.io.File
import java.io.FileOutputStream
import java.io.InputStream
import java.io.OutputStream
import java.text.Normalizer
import java.util.UUID
import kotlin.coroutines.resume
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withContext

private const val MAX_ITEMS = 32
private const val MAX_BYTES = 1L shl 30
private const val MAX_TEXT_BYTES = 512 * 1024
private const val MAX_NAME_BYTES = 255
private const val BUFFER_BYTES = 64 * 1024
private const val STAGING_PREFIX = "caudra-share-"
private const val FALLBACK_NAME = "Shared file"
private const val FALLBACK_TYPE = "application/octet-stream"
private const val UNREADABLE = "Could not read the share. Try sharing it again."
private const val TOO_MANY = "Share up to $MAX_ITEMS items at a time."
private const val READ = Intent.FLAG_GRANT_READ_URI_PERMISSION
private val processPrefix = "$STAGING_PREFIX${UUID.randomUUID()}-"
private val authorityPattern = Regex("[a-zA-Z0-9._-]+")
private val mimePattern = Regex("[a-zA-Z0-9][a-zA-Z0-9!#$&^_.+-]{0,126}/[a-zA-Z0-9][a-zA-Z0-9!#$&^_.+-]{0,126}")
private val reservedName = Regex("con|prn|aux|nul|com[1-9]|lpt[1-9]|git~1", RegexOption.IGNORE_CASE)
private val hidden = setOf(CharCategory.CONTROL, CharCategory.FORMAT, CharCategory.LINE_SEPARATOR, CharCategory.PARAGRAPH_SEPARATOR)

internal class ShareError(override val message: String) : Exception(message)

internal data class SharedFile(val name: String, val mime: String, val file: File) {
    val size: Long = file.length()
}

internal class SharedBatch(val text: String, val files: List<SharedFile>) : Closeable {
    override fun close() {
        files.forEach { it.file.delete() }
    }
}

internal fun safeFileName(name: String): Boolean {
    if (name.length !in 1..MAX_NAME_BYTES || name.toByteArray().size > MAX_NAME_BYTES) return false
    if (!Charsets.UTF_8.newEncoder().canEncode(name)) return false
    val normalized = Normalizer.normalize(name, Normalizer.Form.NFKC)
    return normalized.isNotBlank() && normalized == normalized.trim() && !normalized.endsWith('.') &&
        !normalized.equals(".git", ignoreCase = true) && !normalized.startsWith(".caudra-tmp-", ignoreCase = true) &&
        !reservedName.matches(normalized.substringBefore('.').trimEnd()) &&
        normalized.none { it in "\\/:*?\"<>|" || it.category in hidden }
}

internal fun uniqueName(display: String?, files: List<SharedFile>): String {
    val name = display?.takeIf(::safeFileName) ?: FALLBACK_NAME
    val split = name.lastIndexOf('.').takeIf { it > 0 } ?: name.length
    var candidate = name
    var number = 1
    while (files.any { it.name.equals(candidate, ignoreCase = true) }) {
        number++
        val next = "${name.take(split)} ($number)${name.drop(split)}"
        candidate = next.takeIf(::safeFileName) ?: "$FALLBACK_NAME ($number)"
    }
    return candidate
}

internal class ShareReader(private val context: Context) {
    private fun cache(): File? = try {
        context.cacheDir.takeIf { OsConstants.S_ISDIR(Os.lstat(it.path).st_mode) }
    } catch (_: ErrnoException) {
        null
    }

    fun cleanup() {
        cache()?.listFiles()?.forEach {
            if (it.name.startsWith(STAGING_PREFIX) && !it.name.startsWith(processPrefix)) it.delete()
        }
    }

    suspend fun read(intent: Intent): SharedBatch {
        val files = mutableListOf<SharedFile>()
        var delivered = false
        try {
            return withContext(Dispatchers.IO) {
                val (text, streams) = incoming(intent)
                if (streams.isNotEmpty() && intent.flags and READ == 0) throw ShareError(UNREADABLE)
                streams.forEach { checkGrant(it) }
                var remaining = MAX_BYTES
                for (uri in streams) {
                    currentCoroutineContext().ensureActive()
                    remaining -= stage(uri, files, remaining)
                }
                SharedBatch(text, files)
            }.also { delivered = true }
        } catch (error: Exception) {
            currentCoroutineContext().ensureActive()
            if (error is ShareError || error is CancellationException) throw error
            throw ShareError(UNREADABLE)
        } finally {
            if (!delivered) files.forEach { it.file.delete() }
        }
    }

    @Suppress("DEPRECATION")
    private fun checkGrant(uri: Uri) {
        val authority = uri.encodedAuthority ?: throw ShareError(UNREADABLE)
        if (uri.scheme != ContentResolver.SCHEME_CONTENT || !authorityPattern.matches(authority) ||
            context.checkUriPermission(uri, Process.myPid(), Process.myUid(), READ) != PackageManager.PERMISSION_GRANTED
        ) throw ShareError(UNREADABLE)
        val provider = context.packageManager.resolveContentProvider(authority, 0) ?: throw ShareError(UNREADABLE)
        if (provider.packageName == context.packageName || provider.applicationInfo.uid == Process.myUid()) throw ShareError(UNREADABLE)
    }

    private inline fun metadata(read: () -> String?): String? = try {
        read()
    } catch (_: UnsupportedOperationException) {
        null
    } catch (_: IllegalArgumentException) {
        null
    }

    private suspend fun stage(uri: Uri, files: MutableList<SharedFile>, budget: Long): Long =
        suspendCancellableCoroutine { continuation ->
            val signal = CancellationSignal()
            continuation.invokeOnCancellation { signal.cancel() }
            val resolver = context.contentResolver
            val display = metadata {
                resolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null, signal)?.use { cursor ->
                    val index = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                    if (index >= 0 && cursor.moveToFirst()) cursor.getString(index) else null
                }
            }
            val name = uniqueName(display, files)
            val mime = metadata { resolver.getType(uri) }?.takeIf(mimePattern::matches) ?: FALLBACK_TYPE
            continuation.context.ensureActive()
            val target = File(cache() ?: throw ShareError(UNREADABLE), "$processPrefix${UUID.randomUUID()}")
            val flags = OsConstants.O_WRONLY or OsConstants.O_CREAT or OsConstants.O_EXCL or OsConstants.O_NOFOLLOW
            val fd = Os.open(target.path, flags, OsConstants.S_IRUSR or OsConstants.S_IWUSR)
            try {
                val copied = FileOutputStream(fd).use { output ->
                    val asset = resolver.openAssetFileDescriptor(uri, "r", signal) ?: throw ShareError(UNREADABLE)
                    asset.use { descriptor ->
                        descriptor.createInputStream().use { input ->
                            signal.setOnCancelListener { runCatching { input.close() } }
                            copyBounded(input, output, budget) { continuation.context.ensureActive() }
                        }
                    }
                }
                files += SharedFile(name, mime, target)
                continuation.resume(copied)
            } finally {
                if (files.lastOrNull()?.file != target) target.delete()
                if (fd.valid()) Os.close(fd)
            }
        }
}

internal fun copyBounded(input: InputStream, output: OutputStream, budget: Long, checkActive: () -> Unit): Long {
    val buffer = ByteArray(BUFFER_BYTES)
    var total = 0L
    while (true) {
        checkActive()
        val count = input.read(buffer, 0, minOf(buffer.size.toLong(), budget - total + 1).toInt())
        if (count < 0) return total
        if (count == 0) throw ShareError(UNREADABLE)
        total += count
        if (total > budget) throw ShareError("Share up to 1 GiB of files at a time.")
        output.write(buffer, 0, count)
    }
}

private fun incoming(intent: Intent): Pair<String, Set<Uri>> {
    val streams = linkedSetOf<Uri>()
    val texts = linkedSetOf<String>()
    fun addText(text: CharSequence?) {
        if (!text.isNullOrBlank()) texts += text.toString()
    }
    fun addStream(uri: Uri) {
        streams += Uri.parse(uri.toString())
        if (streams.size > MAX_ITEMS) throw ShareError(TOO_MANY)
    }
    if (intent.action != Intent.ACTION_SEND && intent.action != Intent.ACTION_SEND_MULTIPLE) throw ShareError(UNREADABLE)
    if (intent.hasExtra(Intent.EXTRA_STREAM)) {
        if (intent.action == Intent.ACTION_SEND) {
            addStream(IntentCompat.getParcelableExtra(intent, Intent.EXTRA_STREAM, Uri::class.java) ?: throw ShareError(UNREADABLE))
        } else {
            val files = IntentCompat.getParcelableArrayListExtra(intent, Intent.EXTRA_STREAM, Uri::class.java) ?: throw ShareError(UNREADABLE)
            if (files.size > MAX_ITEMS) throw ShareError(TOO_MANY)
            files.forEach(::addStream)
        }
    }
    @Suppress("DEPRECATION")
    when (val text = intent.extras?.get(Intent.EXTRA_TEXT)) {
        is CharSequence -> addText(text)
        is List<*> -> {
            if (text.size > MAX_ITEMS) throw ShareError(TOO_MANY)
            text.forEach { addText(it as CharSequence?) }
        }
        null -> Unit
        else -> throw ShareError(UNREADABLE)
    }
    intent.clipData?.let { clip ->
        if (clip.itemCount > MAX_ITEMS) throw ShareError(TOO_MANY)
        for (index in 0 until clip.itemCount) {
            val item = clip.getItemAt(index)
            item.uri?.let(::addStream)
            addText(item.text)
        }
    }
    val body = texts.joinToString("\n")
    val subject = intent.getStringExtra(Intent.EXTRA_SUBJECT)
    val text = when {
        subject.isNullOrBlank() || subject in body -> body
        body.isEmpty() -> subject
        else -> "$subject\n$body"
    }
    if (text.toByteArray().size > MAX_TEXT_BYTES) throw ShareError("Share up to 512 KiB of text at a time.")
    if (text.isEmpty() && streams.isEmpty()) throw ShareError(UNREADABLE)
    return text to streams
}
