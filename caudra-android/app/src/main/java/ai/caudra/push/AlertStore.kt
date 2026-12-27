package ai.caudra.push

import android.content.Context
import android.content.SharedPreferences
import org.json.JSONArray
import org.json.JSONObject

internal const val MAX_OUTCOMES_PER_SESSION = 3
internal const val MAX_RECENT = 128
internal const val MAX_SUBJECTS = 64
private const val ALERTS = "ai.caudra.push.alerts"
private const val FLOOR = "floor"
private const val RECENT = "recent"
private const val LATEST = "latest"
private const val GENERATION = "generation."
private const val ASK_SUFFIX = ":ask"
private const val TURN_SEGMENT = ":turn:"
private val ASKS = setOf("permission", "question", "plan", "secret", "browser", "provider", "review")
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
  /** Asks and digests replace one another, so an older one is stale; outcomes stack, so an older one still shows. */
  fun verdict(alert: Alert): Verdict = when {
    floor != null && alert.seq <= floor -> Verdict.DUPLICATE
    alert.seq in recent -> Verdict.DUPLICATE
    alert.kind != AlertKind.OUTCOME && (latest[alert.subject] ?: Long.MIN_VALUE) > alert.seq -> Verdict.STALE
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
 * the newest [MAX_OUTCOMES_PER_SESSION] of a subject kept. A digest keeps its one tag. `shown` maps each tag in the
 * shade to the seq of the alert it shows, null for a notification from before alerts were numbered.
 */
internal fun placement(instance: String, alert: Alert, shown: Map<String, Long?>): Placement {
  val legacy = listOf(legacyTag(instance, alert.subject)).filter(shown::containsKey)
  val ask = askTag(instance, alert.subject)
  val askSeq = shown[ask]
  return when (alert.kind) {
    AlertKind.DIGEST -> Placement(legacyTag(instance, alert.subject), emptyList())
    AlertKind.ASK -> if (askSeq != null && askSeq > alert.seq) Placement(null, emptyList()) else Placement(ask, legacy)
    AlertKind.OUTCOME -> {
      val prefix = "$instance:${alert.subject}$TURN_SEGMENT"
      val turns = shown.keys.mapNotNull { tag -> tag.takeIf { it.startsWith(prefix) }?.removePrefix(prefix)?.toLongOrNull() }
      val kept = (turns + alert.seq).distinct().sortedDescending().take(MAX_OUTCOMES_PER_SESSION)
      val answered = listOf(ask).filter { shown.containsKey(it) && (askSeq ?: Long.MIN_VALUE) < alert.seq }
      Placement(
        turnTag(instance, alert.subject, alert.seq).takeIf { alert.seq in kept },
        answered + legacy + turns.filterNot(kept::contains).map { turnTag(instance, alert.subject, it) },
      )
    }
  }
}

/** Shown asks whose alert the server's log marks resolved, matched by seq so a newer ask that replaced one stays. */
internal fun resolvedAsks(instance: String, missed: List<MissedAlert>, shown: Map<String, Long?>): List<String> =
  missed.filter { it.resolved && it.alert.kind == AlertKind.ASK }
    .map { askTag(instance, it.alert.subject) to it.alert.seq }
    .filter { (tag, seq) -> shown[tag] == seq }
    .map { it.first }

/**
 * Where a catch-up starts: the ledger's floor, or earlier when an ask in the shade is older, so the server's log says
 * whether that ask was resolved since. Null asks for the server's cursor alone.
 */
internal fun catchUpAfter(floor: Long?, shown: Map<String, Long?>): Long? {
  val oldestAsk = shown.filterKeys { it.endsWith(ASK_SUFFIX) }.values.filterNotNull().minOrNull() ?: return floor
  return floor?.let { minOf(it, oldestAsk - 1) }
}

/** The cursor a catch-up may move the floor to: never past an alert it failed to post, so the next one tries again. */
internal fun settledCursor(cursor: Long, unposted: Collection<Long>): Long = unposted.minOrNull()?.let { minOf(cursor, it - 1) } ?: cursor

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

/**
 * Each server's [Ledger], kept on the device so a push and a catch-up never show the same alert twice. Forgetting a
 * server raises its generation, so work that read an older one cannot write the ledger of a later registration.
 */
internal class AlertStore(private val preferences: SharedPreferences) {
  constructor(context: Context) : this(context.getSharedPreferences(ALERTS, Context.MODE_PRIVATE))

  fun ledger(instance: String): Ledger = Ledger.decode(preferences.getString(instance, null))

  fun generation(instance: String): Long = preferences.getLong(GENERATION + instance, 0)

  /** Saves `update` of the ledger unless the server was forgotten since `generation`; says whether it saved. */
  fun commit(instance: String, generation: Long, update: (Ledger) -> Ledger): Boolean {
    if (generation(instance) != generation) return false
    preferences.edit().putString(instance, update(ledger(instance)).encode()).commit()
    return true
  }

  fun forget(instance: String) {
    preferences.edit().remove(instance).putLong(GENERATION + instance, generation(instance) + 1).commit()
  }
}
