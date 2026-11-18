package ai.caudra.intents

import android.content.ContentResolver
import android.content.Context
import android.content.pm.PackageManager
import android.content.pm.ProviderInfo
import android.net.Uri
import android.os.Build
import android.provider.OpenableColumns
import expo.modules.kotlin.records.Field
import expo.modules.kotlin.records.Record
import java.io.File
import java.io.FileNotFoundException
import java.util.UUID

internal const val REFUSED_COUNT = "count"
internal const val REFUSED_SIZE = "size"
internal const val REFUSED_UNREADABLE = "unreadable"
private const val SHARED_DIRECTORY = "shared"
private const val FALLBACK_NAME = "Shared file"
private const val FALLBACK_TYPE = "application/octet-stream"
private const val MAX_NAME_LENGTH = 120
private const val BUFFER_BYTES = 64 * 1024
private const val OVER_BUDGET = -1L
private val UNSAFE_NAME = Regex("[/\\\\\\u0000-\\u001f]")
private val SHARE_ID = Regex("[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")

/** How many files, and how many bytes in all, a share may bring into the app. */
class ShareLimits : Record {
  @Field val maxFiles: Int = 0
  @Field val maxBytes: Double = 0.0
}

/** Where shares are copied, one directory each. */
internal fun sharesRoot(context: Context): File = File(context.cacheDir, SHARED_DIRECTORY)

/** A new, empty directory for one share under [root], named by the share's id. */
internal fun newShareDirectory(root: File): File = File(root, UUID.randomUUID().toString()).apply { mkdirs() }

/** Deletes the directory of share [id] under [root]; refuses any other name, so JavaScript cannot reach other files. */
internal fun releaseShare(root: File, id: String): Boolean = SHARE_ID.matches(id) && File(root, id).deleteRecursively()

/**
 * Copies `share`'s streams into a directory of their own in the app's cache,
 * until `limits` stop it. `refusal` names the first limit or failure that left
 * a file out, and `id` names the directory for `releaseShare`.
 */
internal fun copyShared(context: Context, share: PendingShare, limits: ShareLimits): Map<String, Any?> {
  val directory = newShareDirectory(sharesRoot(context))
  val files = mutableListOf<Map<String, Any>>()
  var budget = limits.maxBytes.toLong()
  var refusal: String? = null
  for ((index, uri) in share.streams.withIndex()) {
    if (files.size >= limits.maxFiles) {
      refusal = refusal ?: REFUSED_COUNT
      break
    }
    if (!foreign(context, uri)) {
      refusal = refusal ?: REFUSED_UNREADABLE
      continue
    }
    val name = displayName(context, uri)
    val target = File(directory, "$index-$name")
    val size = runCatching { copyAtMost(context, uri, target, budget) }.getOrNull()
    if (size == null || size == OVER_BUDGET) {
      target.delete()
      refusal = refusal ?: if (size == null) REFUSED_UNREADABLE else REFUSED_SIZE
      continue
    }
    budget -= size
    val type = context.contentResolver.getType(uri) ?: FALLBACK_TYPE
    files += mapOf("uri" to Uri.fromFile(target).toString(), "name" to name, "mime" to type, "size" to size.toDouble())
  }
  return mapOf("id" to directory.name, "text" to share.text, "subject" to share.subject, "files" to files, "refusal" to refusal)
}

/** Only another app's content: a `file:` link or one of this app's own providers could name its private files. */
private fun foreign(context: Context, uri: Uri): Boolean {
  if (uri.scheme != ContentResolver.SCHEME_CONTENT) return false
  val authority = uri.authority ?: return false
  return provider(context.packageManager, authority)?.packageName != context.packageName
}

private fun provider(manager: PackageManager, authority: String): ProviderInfo? =
  if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
    manager.resolveContentProvider(authority, PackageManager.ComponentInfoFlags.of(0))
  } else {
    @Suppress("DEPRECATION")
    manager.resolveContentProvider(authority, 0)
  }

private fun displayName(context: Context, uri: Uri): String {
  val queried = runCatching {
    context.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { cursor ->
      if (cursor.moveToFirst()) cursor.getString(0) else null
    }
  }.getOrNull()
  val name = (queried ?: uri.lastPathSegment).orEmpty().substringAfterLast('/').replace(UNSAFE_NAME, "").trim().take(MAX_NAME_LENGTH)
  return name.ifEmpty { FALLBACK_NAME }
}

/** Copies `uri` to `target` and answers its size, or `OVER_BUDGET` once it passes `budget` bytes. */
private fun copyAtMost(context: Context, uri: Uri, target: File, budget: Long): Long {
  val input = context.contentResolver.openInputStream(uri) ?: throw FileNotFoundException(uri.toString())
  input.use { source ->
    target.outputStream().use { sink ->
      val buffer = ByteArray(BUFFER_BYTES)
      var total = 0L
      while (true) {
        val read = source.read(buffer)
        if (read < 0) return total
        total += read
        if (total > budget) return OVER_BUDGET
        sink.write(buffer, 0, read)
      }
    }
  }
}
