package ai.caudra.android.computers

import ai.caudra.android.chat.text
import ai.caudra.android.network.ServerError
import ai.caudra.android.review.failure
import kotlinx.coroutines.CancellationException
import org.json.JSONException
import org.json.JSONObject

private const val NOT_FOUND = 404
private const val WRONG_METHOD = 405
private const val CHANGED = "changed"
private const val LATEST_SHOWN = "This page now shows the latest state."
private const val SENTENCE_ENDS = ".!?"
internal const val UNAVAILABLE = "unavailable"

/** Why a computer call failed. `reason` is null when the server gave none, and `answered` tells whether it refused the
 * call in words of its own, so nothing happened. */
internal data class Refusal(val message: String, val reason: String? = null, val status: Int? = null, val answered: Boolean = false) {
    /** The server has no route for the call, as on one that is older or runs no computers. */
    val missingRoute get() = !answered && (status == NOT_FOUND || status == WRONG_METHOD)
    val notFound get() = status == NOT_FOUND
    val text: String get() {
        val sentence = message.replaceFirstChar(Char::uppercase)
        if (reason != CHANGED) return sentence
        return "$sentence${if (sentence.lastOrNull() in SENTENCE_ENDS.toSet()) "" else "."} $LATEST_SHOWN"
    }
}

private fun details(error: ServerError): JSONObject? = try {
    JSONObject(error.body).takeIf { it.text("error") != null && it.text("reason") != null }
} catch (_: JSONException) {
    null
}

internal fun refusalOf(error: Exception): Refusal {
    val said = (error as? ServerError)?.let(::details)
    return Refusal(failure(error), said?.text("reason"), (error as? ServerError)?.status, said != null)
}

/** What `call` was refused with, null when it worked. */
internal inline fun refused(call: () -> Unit): Refusal? = try {
    call()
    null
} catch (cancelled: CancellationException) {
    throw cancelled
} catch (error: Exception) {
    refusalOf(error)
}
