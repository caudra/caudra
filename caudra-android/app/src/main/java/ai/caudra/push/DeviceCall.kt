package ai.caudra.push

import android.content.Context
import android.util.Base64
import okhttp3.HttpUrl.Companion.toHttpUrl
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import org.json.JSONObject
import java.security.MessageDigest
import java.security.SecureRandom
import java.util.concurrent.TimeUnit
import javax.crypto.Mac
import javax.crypto.spec.SecretKeySpec

private const val NONCE_BYTES = 32
private const val PROOF_LIMIT = 512L
private const val REPLY_LIMIT = 1L shl 20
private const val TIMEOUT_SECONDS = 8L
private const val URL64 = Base64.URL_SAFE or Base64.NO_WRAP or Base64.NO_PADDING
private const val CHALLENGE = "/auth/challenge"
private val JSON = "application/json".toMediaType()
private val transport = OkHttpClient.Builder().followRedirects(false).followSslRedirects(false)
  .retryOnConnectionFailure(false).callTimeout(TIMEOUT_SECONDS, TimeUnit.SECONDS).build()

internal class DeviceReply(val status: Int, val body: String)

internal fun provesOrigin(key: ByteArray, server: String, origin: String, nonce: ByteArray, proof: ByteArray): Boolean {
  val mac = Mac.getInstance("HmacSHA256")
  mac.init(SecretKeySpec(key, mac.algorithm))
  for (field in listOf("caudra pairing proof v1".toByteArray(), server.toByteArray(), origin.toByteArray(), nonce)) {
    mac.update(field)
    mac.update(0.toByte())
  }
  return MessageDigest.isEqual(proof, mac.doFinal())
}

/**
 * Sends one request with the device token to server `instance`, at the HTTPS origin its answer binding names, once
 * that origin proved it holds the pairing key. A `body` makes it a POST. Null when this phone holds no binding for
 * the server, the origin did not prove itself, or the binding changed meanwhile.
 */
internal fun deviceCall(context: Context, instance: String, path: String, query: String? = null, body: String? = null): DeviceReply? {
  val binding = AnswerKeys.read(context, instance) ?: return null
  val origin = binding.getString("origin")
  val url = origin.toHttpUrl()
  require(url.isHttps && url.toString() == "$origin/" && url.username.isEmpty() && url.password.isEmpty())
  fun request(path: String, query: String?) = Request.Builder().url(url.newBuilder().encodedPath(path).encodedQuery(query).build()).header("Origin", origin)

  val nonce = ByteArray(NONCE_BYTES).also(SecureRandom()::nextBytes)
  val challenge = JSONObject().put("device", binding.getString("device")).put("nonce", Base64.encodeToString(nonce, URL64))
  val proof = transport.newCall(request(CHALLENGE, null).post(challenge.toString().toRequestBody(JSON)).build()).execute().use { response ->
    if (response.code != 200) return null
    Base64.decode(JSONObject(response.peekBody(PROOF_LIMIT).string()).getString("proof"), URL64)
  }
  if (!provesOrigin(Base64.decode(binding.getString("key"), URL64), binding.getString("server"), origin, nonce, proof)) return null
  if (binding.toString() != AnswerKeys.read(context, instance)?.toString()) return null
  val call = request(path, query).header("Authorization", "Bearer ${binding.getString("token")}")
  if (body != null) call.post(body.toRequestBody(JSON))
  return transport.newCall(call.build()).execute().use { DeviceReply(it.code, it.peekBody(REPLY_LIMIT).string()) }
}
