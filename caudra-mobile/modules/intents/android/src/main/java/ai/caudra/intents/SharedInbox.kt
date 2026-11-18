package ai.caudra.intents

import android.content.Intent
import android.net.Uri
import androidx.core.content.IntentCompat

/** What another app shared: its text and subject, and the content it streams. */
internal class PendingShare(val text: String?, val subject: String?, val streams: List<Uri>)

/** Holds the latest share until JavaScript takes it, so a cold start keeps it. */
internal object SharedInbox {
  private var pending: PendingShare? = null
  @Volatile var listener: (() -> Unit)? = null

  fun receive(intent: Intent?) {
    val share = intent?.let(::shareOf) ?: return
    synchronized(this) { pending = share }
    listener?.invoke()
  }

  fun take(): PendingShare? = synchronized(this) { pending.also { pending = null } }
}

/** The share an `ACTION_SEND` or `ACTION_SEND_MULTIPLE` intent carries, or null for any other intent or an empty share. */
internal fun shareOf(intent: Intent): PendingShare? {
  val streams = when (intent.action) {
    Intent.ACTION_SEND -> listOfNotNull(IntentCompat.getParcelableExtra(intent, Intent.EXTRA_STREAM, Uri::class.java))
    Intent.ACTION_SEND_MULTIPLE -> IntentCompat.getParcelableArrayListExtra(intent, Intent.EXTRA_STREAM, Uri::class.java).orEmpty()
    else -> return null
  }.ifEmpty { clipUris(intent) }
  val text = intent.getCharSequenceExtra(Intent.EXTRA_TEXT)?.toString()?.takeIf { it.isNotBlank() }
  val subject = intent.getStringExtra(Intent.EXTRA_SUBJECT)?.takeIf { it.isNotBlank() }
  return if (text == null && streams.isEmpty()) null else PendingShare(text, subject, streams)
}

private fun clipUris(intent: Intent): List<Uri> {
  val clip = intent.clipData ?: return emptyList()
  return (0 until clip.itemCount).mapNotNull { clip.getItemAt(it).uri }
}
