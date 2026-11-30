package ai.caudra.push

import android.content.Context
import org.json.JSONArray
import org.json.JSONObject

internal const val MAX_OUTCOMES_PER_SESSION = 3
internal const val MAX_RECENT = 128
internal const val MAX_SUBJECTS = 64
private const val ALERTS = "ai.caudra.push.alerts"
private const val FLOOR = "floor"
private const val RECENT = "recent"
private const val LATEST = "latest"
private const val ASK_SUFFIX = ":ask"
private const val TURN_SEGMENT = ":turn:"
private val ASKS = setOf("permission", "question", "plan", "secret", "browser", "review")
private val OUTCOMES = setOf("finished", "failed")
private const val DIGEST = "digest"

internal enum class AlertKind { ASK, OUTCOME, DIGEST }

/** An alert the server numbered. `subject` is the session, the review, or `digest`. */
internal data class Alert(val seq: Long, val at: Long, val kind: AlertKind, val subject: String, val payload: JSONObject)

/** The numbered alert a payload carries; null for live cards, test pushes, and pushes from a server too old to number them. */
internal fun numberedAlert(payload: JSONObject): Alert? {
  val seq = payload.optLong("seq", -1).takeIf { it >= 0 } ?: return null
  val alert = payload.optString("alert")
  val kind = when (alert) {
    in ASKS -> AlertKind.ASK
    in OUTCOMES -> AlertKind.OUTCOME
    DIGEST -> AlertKind.DIGEST
    else -> return null
  }
  val subject = payload.optString("id").takeIf(String::isNotEmpty) ?: return null
  return Alert(seq, payload.optLong("at"), kind, subject, payload)
}

internal enum class Verdict { NEW, DUPLICATE, STALE }

/**
 * What one server's alerts this phone has handled: `floor` is the server's cursor from the last catch-up, which
 * covers every alert up to it, `recent` the seqs handled since, and `latest` the newest seq each subject showed.
 */
internal data class Ledger(val floor: Long? = null, val recent: List<Long> = emptyList(), val latest: Map<String, Long> = emptyMap()) {
  fun verdict(alert: Alert): Verdict = when {
    floor != null && alert.seq <= floor -> Verdict.DUPLICATE
    alert.seq in recent -> Verdict.DUPLICATE
    (latest[alert.subject] ?: Long.MIN_VALUE) > alert.seq -> Verdict.STALE
    else -> Verdict.NEW
  }

  fun handled(alert: Alert): Ledger {
    val newest = maxOf(latest[alert.subject] ?: alert.seq, alert.seq)
    val subjects = (latest + (alert.subject to newest)).entries.sortedBy { it.value }.takeLast(MAX_SUBJECTS)
    return copy(recent = (recent + alert.seq).distinct().takeLast(MAX_RECENT), latest = subjects.associate { it.key to it.value })
  }

  fun caughtUp(cursor: Long): Ledger = copy(floor = maxOf(floor ?: cursor, cursor))

  fun encode(): String = JSONObject()
    .put(FLOOR, floor ?: JSONObject.NULL)
    .put(RECENT, JSONArray(recent))
    .put(LATEST, JSONObject(latest))
    .toString()

  companion object {
    fun decode(text: String?): Ledger {
      if (text == null) return Ledger()
      return runCatching {
        val json = JSONObject(text)
        val recent = json.optJSONArray(RECENT) ?: JSONArray()
        val latest = json.optJSONObject(LATEST) ?: JSONObject()
        Ledger(
          floor = if (json.isNull(FLOOR)) null else json.getLong(FLOOR),
          recent = List(recent.length()) { recent.getLong(it) },
          latest = latest.keys().asSequence().associateWith { latest.getLong(it) },
        )
      }.getOrDefault(Ledger())
    }
  }
}

/** Where an alert goes in the shade: the tag it posts under, or null to post nothing, and the tags it replaces. */
internal data class Placement(val post: String?, val cancel: List<String>)

internal fun askTag(instance: String, subject: String): String = "$instance:$subject$ASK_SUFFIX"

internal fun turnTag(instance: String, subject: String, seq: Long): String = "$instance:$subject$TURN_SEGMENT$seq"

/** The tag a server too old to number its alerts posts under, one per session. */
internal fun legacyTag(instance: String, subject: String): String = "$instance:$subject"

/**
 * Asks keep one notification per subject, which a newer ask replaces and a later outcome cancels. Outcomes stack,
 * the newest [MAX_OUTCOMES_PER_SESSION] of a subject kept. A digest keeps its one tag. `shown` are the tags in the shade.
 */
internal fun placement(instance: String, alert: Alert, shown: Collection<String>): Placement {
  val legacy = listOf(legacyTag(instance, alert.subject)).filter(shown::contains)
  return when (alert.kind) {
    AlertKind.DIGEST -> Placement(legacyTag(instance, alert.subject), emptyList())
    AlertKind.ASK -> Placement(askTag(instance, alert.subject), legacy)
    AlertKind.OUTCOME -> {
      val prefix = "$instance:${alert.subject}$TURN_SEGMENT"
      val turns = shown.mapNotNull { tag -> tag.takeIf { it.startsWith(prefix) }?.removePrefix(prefix)?.toLongOrNull() }
      val kept = (turns + alert.seq).distinct().sortedDescending().take(MAX_OUTCOMES_PER_SESSION)
      val ask = listOf(askTag(instance, alert.subject)).filter(shown::contains)
      Placement(
        turnTag(instance, alert.subject, alert.seq).takeIf { alert.seq in kept },
        ask + legacy + turns.filterNot(kept::contains).map { turnTag(instance, alert.subject, it) },
      )
    }
  }
}

/** A missed alert as the server's log lists it. */
internal data class MissedAlert(val alert: Alert, val resolved: Boolean)

internal data class Missed(val cursor: Long, val alerts: List<MissedAlert>)

/** Reads `GET /api/devices/self/push/missed`, keeping the alerts this phone knows how to show. */
internal fun parseMissed(text: String): Missed {
  val json = JSONObject(text)
  val alerts = json.optJSONArray("alerts") ?: JSONArray()
  val missed = (0 until alerts.length()).mapNotNull { index ->
    val entry = alerts.getJSONObject(index)
    val payload = entry.getJSONObject("payload")
    val alert = numberedAlert(payload.put("seq", entry.getLong("seq")).put("at", entry.optLong("at", payload.optLong("at"))))
    alert?.let { MissedAlert(it, entry.optBoolean("resolved")) }
  }
  return Missed(json.getLong("cursor"), missed.sortedBy { it.alert.seq })
}

/**
 * The missed alerts worth posting, oldest first: those this phone has not handled, without asks that were resolved
 * or that a later alert of their subject followed, only the newest outcomes of each subject, and the newest digest.
 */
internal fun collapse(missed: List<MissedAlert>, ledger: Ledger): List<Alert> {
  val fresh = missed.filter { ledger.verdict(it.alert) == Verdict.NEW }
  val last = fresh.groupBy { it.alert.subject }.mapValues { (_, alerts) -> alerts.maxOf { it.alert.seq } }
  val outcomes = fresh.filter { it.alert.kind == AlertKind.OUTCOME }.groupBy { it.alert.subject }
    .flatMap { (_, alerts) -> alerts.map { it.alert.seq }.sortedDescending().take(MAX_OUTCOMES_PER_SESSION) }.toSet()
  val digest = fresh.filter { it.alert.kind == AlertKind.DIGEST }.maxOfOrNull { it.alert.seq }
  return fresh.filter { (alert, resolved) ->
    when (alert.kind) {
      AlertKind.ASK -> !resolved && last[alert.subject] == alert.seq
      AlertKind.OUTCOME -> alert.seq in outcomes
      AlertKind.DIGEST -> alert.seq == digest
    }
  }.map { it.alert }
}

/** Each server's [Ledger], kept on the device so a push and a catch-up never show the same alert twice. */
internal class AlertStore(context: Context) {
  private val preferences = context.getSharedPreferences(ALERTS, Context.MODE_PRIVATE)

  fun ledger(instance: String): Ledger = Ledger.decode(preferences.getString(instance, null))

  fun save(instance: String, ledger: Ledger) {
    preferences.edit().putString(instance, ledger.encode()).commit()
  }

  fun forget(instance: String) {
    preferences.edit().remove(instance).commit()
  }
}
