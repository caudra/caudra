package ai.caudra.android.files

import ai.caudra.android.chat.nodePrefix
import ai.caudra.android.chat.pathSegment
import ai.caudra.android.chat.safeText
import ai.caudra.android.network.Server
import ai.caudra.android.network.ServerClient
import ai.caudra.android.network.ServerError
import ai.caudra.android.review.GitStatus
import ai.caudra.android.review.parseStatus
import ai.caudra.android.workspace.Place
import java.io.IOException
import java.nio.charset.CharacterCodingException
import java.security.MessageDigest
import okhttp3.Response
import org.json.JSONObject

internal const val MAX_EDIT_BYTES = 512L * 1024
internal const val ROOT = ""
private const val GET = "GET"
private const val POST = "POST"
private const val STALE = 412
private const val SEPARATOR = '/'
private const val CURRENT = "."
private const val PARENT = ".."
private const val GIT_DIR = ".git"
private const val TEMPORARY_PREFIX = ".caudra-tmp-"
private const val NUL = '\u0000'
private const val INVALID_FILE = "Couldn’t verify this file. Reload it before editing."
private const val DIGEST = "SHA-256"
private const val BAD_HASH = "The server did not confirm the saved version."
private val forbidden = charArrayOf('\\', ':', NUL)
private val contentHash = Regex("^[a-f0-9]{64}$")

internal fun safePath(path: String): Boolean = path.isNotEmpty() && safeText(path) && path.none { it in forbidden } &&
    path.split(SEPARATOR).all { part ->
        part.isNotEmpty() && part != CURRENT && part != PARENT && !part.equals(GIT_DIR, ignoreCase = true) &&
            !part.startsWith(TEMPORARY_PREFIX)
    }

internal fun parentOf(path: String) = path.substringBeforeLast(SEPARATOR, ROOT)

internal fun nameOf(path: String) = path.substringAfterLast(SEPARATOR)

internal fun Place.workbenchId(): String? = tree ?: project.ifEmpty { null }

internal fun sha256(bytes: ByteArray): String =
    MessageDigest.getInstance(DIGEST).digest(bytes).joinToString("") { "%02x".format(it) }

internal enum class Kind { Directory, File, Unknown }

internal data class Entry(val path: String, val kind: Kind, val symlink: Boolean, val bytes: Long, val ignored: Boolean) {
    val name get() = nameOf(path)
    val editable get() = kind == Kind.File && bytes <= MAX_EDIT_BYTES
}

internal data class Listing(val entries: List<Entry>, val truncated: Boolean)

internal fun GitStatus.marks(): Map<String, String> = buildMap {
    for ((group, entries) in groups) for (entry in entries) {
        val path = entry.path.trimEnd('/')
        if (!safePath(path)) continue
        val code = when (group) {
            "conflicts" -> "U"
            "untracked" -> "?"
            else -> entry.status
        }
        if (this[path] != "U") put(path, code)
        var parent = parentOf(path)
        while (parent.isNotEmpty()) {
            if (code == "U") put(parent, code) else putIfAbsent(parent, "M")
            parent = parentOf(parent)
        }
    }
}

internal sealed interface Opened {
    data class Text(val contents: String, val hash: String) : Opened
    data object Binary : Opened
    data object TooLarge : Opened
}

internal sealed interface Saved {
    data class Written(val hash: String) : Saved
    data object Stale : Saved
}

private fun kind(value: String) = when (value) {
    "directory" -> Kind.Directory
    "file" -> Kind.File
    else -> Kind.Unknown
}

internal fun parseListing(text: String, directory: String): Listing {
    val reply = JSONObject(text)
    val rows = reply.getJSONArray("entries")
    val entries = (0 until rows.length()).map { rows.getJSONObject(it) }.mapNotNull { row ->
        val path = row.getString("path")
        if (!safePath(path) || parentOf(path) != directory) return@mapNotNull null
        Entry(path, kind(row.getString("kind")), row.optBoolean("symlink"), row.optLong("bytes"), row.optBoolean("ignored"))
    }.distinctBy(Entry::path)
    return Listing(entries, reply.optBoolean("truncated"))
}

internal fun opened(response: Response): Opened {
    val source = response.body?.source() ?: throw IOException(INVALID_FILE)
    if (response.code != 200) throw IOException(INVALID_FILE)
    when (response.header("x-caudra-binary")) {
        "true" -> return Opened.Binary
        "false" -> Unit
        else -> throw IOException(INVALID_FILE)
    }
    if (source.request(MAX_EDIT_BYTES + 1)) return Opened.TooLarge
    val bytes = source.readByteArray()
    val hash = sha256(bytes)
    if (hash != response.header("x-caudra-content-hash")) throw IOException(INVALID_FILE)
    val text = try {
        bytes.decodeToString(throwOnInvalidSequence = true)
    } catch (_: CharacterCodingException) {
        return Opened.Binary
    }
    return if (NUL in text) Opened.Binary else Opened.Text(text, hash)
}

internal class FilesApi(private val send: suspend (String, String, JSONObject?) -> String, place: Place, private val read: suspend (String) -> Opened) {
    constructor(client: ServerClient, server: Server, place: Place) : this(
        { method, path, body -> client.request(server, method, path, body) }, place,
        { path -> client.readResource(server, path, ::opened) },
    )
    private val base = place.workbenchId()?.let { "${nodePrefix(place.node)}/worktrees/${pathSegment(it)}/" }

    val available get() = base != null
    val worktree = place.tree != null

    private fun route(name: String) = checkNotNull(base) + name

    private fun located(name: String, path: String) = "${route(name)}?path=${pathSegment(path)}"

    suspend fun status() = parseStatus(send(GET, route("git/status"), null))

    suspend fun list(directory: String): Listing {
        require(directory == ROOT || safePath(directory))
        return parseListing(send(GET, located("tree", directory), null), directory)
    }

    suspend fun open(entry: Entry): Opened {
        require(safePath(entry.path) && entry.kind == Kind.File)
        if (!entry.editable) return Opened.TooLarge
        return read(located("read", entry.path))
    }

    suspend fun save(path: String, contents: String, expected: String): Saved {
        require(safePath(path) && contentHash.matches(expected))
        val bytes = contents.encodeToByteArray(throwOnInvalidSequence = true)
        if (NUL in contents || bytes.size > MAX_EDIT_BYTES) throw IOException("Save text files up to 512 KiB without null characters.")
        val body = JSONObject().put("path", path).put("contents", contents).put("expected_hash", expected)
        val reply = try {
            send(POST, route("write"), body)
        } catch (error: ServerError) {
            if (error.status == STALE) return Saved.Stale
            throw error
        }
        val hash = JSONObject(reply).optString("hash")
        if (hash != sha256(bytes)) throw IOException(BAD_HASH)
        return Saved.Written(hash)
    }
}
