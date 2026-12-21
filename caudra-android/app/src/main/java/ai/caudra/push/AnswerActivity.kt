package ai.caudra.push

import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.widget.Toast
import androidx.biometric.BiometricManager.Authenticators.DEVICE_CREDENTIAL
import androidx.biometric.BiometricPrompt
import androidx.core.content.ContextCompat
import androidx.fragment.app.FragmentActivity
import org.json.JSONObject
import kotlin.concurrent.thread

private const val UNAVAILABLE = "Open the session to review this request."
private const val ANSWER_PATH = "/api/devices/self/push/answer/"
private const val ANSWER_SCHEME = "caudra-answer"
private const val EXTRA_SESSION = "session"
private const val EXTRA_CHOICE = "choice"
private const val EXTRA_LABEL = "label"
private const val EXTRA_SUBTITLE = "subtitle"
private const val EXTRA_DESCRIPTION = "description"
internal const val EXTRA_REQUEST = "answer.request"
private const val PREVIEW_OPTIONS = 4
private const val ACTION_LIMIT = 3
private val SESSION_ID = Regex("[a-zA-Z0-9_-]+")

internal data class AnswerAction(val label: String, val request: String, val action: String, val index: Int? = null) {
  fun intent(context: Context, instance: String, session: String, title: String, description: String): PendingIntent {
    val data = Uri.Builder().scheme(ANSWER_SCHEME).authority("action").appendPath(instance).appendPath(session)
      .appendPath(request).appendPath(action).appendPath(index?.toString().orEmpty()).build()
    val body = JSONObject().put("request", request).put("action", action).put("index", index)
    val intent = Intent(context, AnswerActivity::class.java).setData(data).putExtra(EXTRA_INSTANCE, instance)
      .putExtra(EXTRA_SESSION, session).putExtra(EXTRA_CHOICE, body.toString()).putExtra(EXTRA_LABEL, label)
      .putExtra(EXTRA_SUBTITLE, title).putExtra(EXTRA_DESCRIPTION, description).putExtra(EXTRA_REQUEST, request)
    return PendingIntent.getActivity(context, 0, intent, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
  }
}

internal data class AlertDetail(val text: String, val actions: List<AnswerAction> = emptyList())

internal fun alertDetail(payload: JSONObject): AlertDetail {
  val body = alertTexts(payload).shown.body
  payload.optJSONObject("permission")?.let { p ->
    val request = p.getString("request")
    val actions = buildList {
      if (p.optBoolean("structured") && p.optBoolean("allow")) add(AnswerAction("Allow once", request, "allow_once"))
      add(AnswerAction("Deny", request, "deny"))
    }
    return AlertDetail("$body\n${p.getString("tool")}: ${p.getString("command")}\nScope: ${p.optString("scope")}", actions)
  }
  payload.optJSONObject("question")?.let { q ->
    val options = q.getJSONArray("options")
    val actions = mutableListOf<AnswerAction>()
    val text = buildString {
      append(q.getString("text"))
      for (i in 0 until minOf(PREVIEW_OPTIONS, options.length())) {
        val o = options.getJSONObject(i)
        val label = o.getString("label")
        append("\n").append(label)
        o.optString("description").takeIf(String::isNotEmpty)?.let { append(": ").append(it) }
        if (q.optBoolean("select") && options.length() <= ACTION_LIMIT) actions.add(AnswerAction(label, q.getString("request"), "option", i))
      }
    }
    return AlertDetail(text, actions)
  }
  val finished = payload.optJSONObject("finished") ?: return AlertDetail(body)
  return AlertDetail(buildString {
    append(body).append("\n").append(finished.optString("reply"))
    finished.optJSONObject("changes")?.let { append("\n${it.getInt("files")} files, +${it.getInt("added")} / -${it.getInt("removed")}") }
  })
}

internal fun answerResult(status: Int): String = when (status) {
  204 -> "Answer sent."
  409 -> "This request changed or ended. Open the session to answer it."
  else -> UNAVAILABLE
}

internal fun credentialAnswer(resultType: Int, send: () -> Unit) {
  if (resultType == BiometricPrompt.AUTHENTICATION_RESULT_TYPE_DEVICE_CREDENTIAL) send()
}

private fun sendAnswer(context: Context, instance: String, session: String, choice: String): Int {
  require(session.matches(SESSION_ID))
  return deviceCall(context, instance, "$ANSWER_PATH$session", body = choice)?.status ?: 0
}

class AnswerActivity : FragmentActivity() {
  override fun onCreate(savedInstanceState: Bundle?) {
    super.onCreate(savedInstanceState)
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R || savedInstanceState != null) { finish(); return }
    val instance = intent.getStringExtra(EXTRA_INSTANCE) ?: return finish()
    val session = intent.getStringExtra(EXTRA_SESSION) ?: return finish()
    val choice = intent.getStringExtra(EXTRA_CHOICE) ?: return finish()
    val request = intent.getStringExtra(EXTRA_REQUEST) ?: return finish()
    val prompt = BiometricPrompt(this, ContextCompat.getMainExecutor(this), object : BiometricPrompt.AuthenticationCallback() {
      override fun onAuthenticationError(code: Int, message: CharSequence) {
        if (code != BiometricPrompt.ERROR_USER_CANCELED && code != BiometricPrompt.ERROR_NEGATIVE_BUTTON) Toast.makeText(applicationContext, message, Toast.LENGTH_SHORT).show()
        finish()
      }
      override fun onAuthenticationSucceeded(result: BiometricPrompt.AuthenticationResult) {
        credentialAnswer(result.authenticationType) {
          thread {
            val status = runCatching { sendAnswer(applicationContext, instance, session, choice) }.getOrDefault(0)
            if (status == 204 || status == 409) PushNotifications.cancelAnswered(applicationContext, instance, session, request)
            runOnUiThread { Toast.makeText(applicationContext, answerResult(status), Toast.LENGTH_LONG).show() }
          }
        }
        finish()
      }
    })
    prompt.authenticate(BiometricPrompt.PromptInfo.Builder().setTitle(intent.getStringExtra(EXTRA_LABEL) ?: "Answer request")
      .setSubtitle(intent.getStringExtra(EXTRA_SUBTITLE)).setDescription(intent.getStringExtra(EXTRA_DESCRIPTION))
      .setAllowedAuthenticators(DEVICE_CREDENTIAL).build())
  }
}
