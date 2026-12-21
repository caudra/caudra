package ai.caudra.push

import ai.caudra.android.network.vault
import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec
import org.json.JSONObject

private const val KEY = "ai.caudra.push.answers.v1"
private const val KEYSTORE = "AndroidKeyStore"
private const val CIPHER = "AES/GCM/NoPadding"
private const val IV_BYTES = 12
private const val TAG_BITS = 128

internal object AnswerKeys {
  private fun key(): SecretKey {
    val store = KeyStore.getInstance(KEYSTORE).apply { load(null) }
    (store.getKey(KEY, null) as? SecretKey)?.let { return it }
    val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, KEYSTORE)
    generator.init(KeyGenParameterSpec.Builder(KEY, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
      .setBlockModes(KeyProperties.BLOCK_MODE_GCM).setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE).build())
    return generator.generateKey()
  }

  @Synchronized fun erase(context: Context) {
    KeyStore.getInstance(KEYSTORE).apply { load(null); deleteEntry(KEY) }
    check(context.deleteSharedPreferences(KEY))
  }

  @Synchronized fun bind(context: Context, instance: String, binding: String?) {
    if (context.vault.enabled) return
    val prefs = context.getSharedPreferences(KEY, Context.MODE_PRIVATE)
    val editor = prefs.edit().remove(instance)
    if (binding != null) {
      runCatching {
        val cipher = Cipher.getInstance(CIPHER).apply { init(Cipher.ENCRYPT_MODE, key()); updateAAD(instance.toByteArray()) }
        editor.putString(instance, Base64.encodeToString(cipher.iv + cipher.doFinal(binding.toByteArray()), Base64.NO_WRAP))
      }
    }
    editor.commit()
  }

  @Synchronized fun read(context: Context, instance: String): JSONObject? {
    if (context.vault.enabled || !PushStore(context).allowed(instance)) return null
    val encoded = context.getSharedPreferences(KEY, Context.MODE_PRIVATE).getString(instance, null) ?: return null
    return runCatching {
      val bytes = Base64.decode(encoded, Base64.NO_WRAP)
      val cipher = Cipher.getInstance(CIPHER).apply { init(Cipher.DECRYPT_MODE, key(), GCMParameterSpec(TAG_BITS, bytes, 0, IV_BYTES)); updateAAD(instance.toByteArray()) }
      JSONObject(String(cipher.doFinal(bytes, IV_BYTES, bytes.size - IV_BYTES), Charsets.UTF_8))
    }.getOrNull()
  }
}
