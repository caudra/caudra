package ai.caudra.android.network

import java.io.IOException
import java.security.MessageDigest
import java.security.SecureRandom
import javax.crypto.Mac
import javax.crypto.spec.SecretKeySpec
import okhttp3.HttpUrl.Companion.toHttpUrlOrNull
import okio.ByteString.Companion.decodeBase64
import okio.ByteString.Companion.toByteString
import org.json.JSONArray
import org.json.JSONObject

data class Server(val id: String, val name: String)

internal class PairingLink(val origin: String, val code: String)

private const val INVALID_LINK = "Paste the whole sign-in link, including the code."
private const val INVALID_PAIRING = "The pairing is unreadable. Pair again with a new link."
private val random = SecureRandom()

private fun originOf(value: String): String? {
    val url = value.toHttpUrlOrNull() ?: return null
    if (url.username.isNotEmpty() || url.password.isNotEmpty() || url.encodedPath != "/" ||
        url.query != null || url.fragment != null || '\\' in value || '@' in value
    ) return null
    return url.toString().removeSuffix("/")
}

internal fun pairingLink(text: String): PairingLink {
    val value = text.trim()
    val origin = originOf(value.substringBefore('#')) ?: throw IOException(INVALID_LINK)
    val fragment = value.substringAfter('#', "")
    val params = "$origin/?$fragment".toHttpUrlOrNull() ?: throw IOException(INVALID_LINK)
    val code = params.queryParameterValues("code").singleOrNull()
    if (code.isNullOrBlank() || params.fragment != null) throw IOException(INVALID_LINK)
    return PairingLink(origin, code)
}

internal fun relativeUrl(origin: String, path: String): String {
    require(path.startsWith('/') && !path.startsWith("//") && '\\' !in path && '#' !in path &&
        path.none { it.isISOControl() }) { "Expected a server path." }
    return origin + path
}

internal fun routes(addresses: JSONArray, fallback: String): List<String> {
    val kinds = listOf("direct", "tailscale", "connect")
    return buildList {
        for (kind in kinds) for (index in 0 until addresses.length()) {
            val row = addresses.optJSONObject(index) ?: continue
            if (row.opt("kind") != kind) continue
            val url = originOf(row.optString("url")) ?: continue
            if (kind != "connect" || url.startsWith("https:")) add(url)
        }
        add(fallback)
    }.distinct()
}

private fun ByteArray.base64Url() = toByteString().base64Url().trimEnd('=')

private fun String.decoded(size: Int): ByteArray? = decodeBase64()?.toByteArray()
    ?.takeIf { it.size == size && it.base64Url() == this }

internal class Credentials(
    val server: Server,
    val token: String,
    val device: String,
    private val key: String,
    val last: String,
    val addresses: List<String>,
) {
    init {
        if (server.id.decoded(16) == null || device.decoded(16) == null ||
            token.decoded(32) == null || key.decoded(32) == null ||
            originOf(last) != last || addresses.any { originOf(it) != it }
        ) throw IOException(INVALID_PAIRING)
    }

    fun at(origin: String, name: String = server.name, routes: List<String> = addresses) =
        Credentials(server.copy(name = name), token, device, key, origin, routes)

    fun challenge(nonce: ByteArray) = JSONObject().put("device", device).put("nonce", nonce.base64Url())

    fun proves(origin: String, nonce: ByteArray, proof: String): Boolean {
        val given = proof.decoded(32) ?: return false
        val mac = Mac.getInstance("HmacSHA256")
        mac.init(SecretKeySpec(key.decoded(32), mac.algorithm))
        for (field in listOf("caudra pairing proof v1".toByteArray(), server.id.toByteArray(), origin.toByteArray(), nonce)) {
            mac.update(field)
            mac.update(0.toByte())
        }
        return MessageDigest.isEqual(mac.doFinal(), given)
    }

    fun encode(): JSONObject = JSONObject()
        .put("name", server.name).put("token", token).put("last", last).put("addresses", JSONArray(addresses))
        .put("pairing", JSONObject().put("device", device).put("server", server.id).put("key", key))

    companion object {
        fun nonce() = ByteArray(32).also(random::nextBytes)

        fun decode(json: JSONObject, origin: String? = null): Credentials {
            val pairing = json.optJSONObject("pairing") ?: throw IOException(INVALID_PAIRING)
            val last = origin ?: json.getString("last")
            val addresses = if (origin != null) listOf(origin) else json.getJSONArray("addresses").let { array ->
                List(array.length()) { array.getString(it) }
            }
            val name = origin?.substringAfter("://") ?: json.getString("name")
            return Credentials(
                Server(pairing.optString("server"), name), json.optString("token"),
                pairing.optString("device"), pairing.optString("key"), last, addresses,
            )
        }
    }
}
