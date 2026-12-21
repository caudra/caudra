package ai.caudra.push

import android.content.SharedPreferences
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

private const val SESSION = "s1"
private const val OTHER = "s2"
private const val SERVER = "server"

/** Preferences held in memory, for the store's own logic without Android. */
private class MemoryPreferences : SharedPreferences {
  private val values = mutableMapOf<String, Any?>()

  override fun getAll(): Map<String, *> = values.toMap()
  override fun getString(key: String, default: String?): String? = values[key] as String? ?: default
  override fun getStringSet(key: String, default: Set<String>?): Set<String>? = default
  override fun getInt(key: String, default: Int): Int = values[key] as Int? ?: default
  override fun getLong(key: String, default: Long): Long = values[key] as Long? ?: default
  override fun getFloat(key: String, default: Float): Float = values[key] as Float? ?: default
  override fun getBoolean(key: String, default: Boolean): Boolean = values[key] as Boolean? ?: default
  override fun contains(key: String): Boolean = key in values
  override fun registerOnSharedPreferenceChangeListener(listener: SharedPreferences.OnSharedPreferenceChangeListener) = Unit
  override fun unregisterOnSharedPreferenceChangeListener(listener: SharedPreferences.OnSharedPreferenceChangeListener) = Unit

  override fun edit(): SharedPreferences.Editor = object : SharedPreferences.Editor {
    private val changes = mutableMapOf<String, Any?>()

    override fun putString(key: String, value: String?) = apply { changes[key] = value }
    override fun putStringSet(key: String, value: Set<String>?) = apply { changes[key] = value }
    override fun putInt(key: String, value: Int) = apply { changes[key] = value }
    override fun putLong(key: String, value: Long) = apply { changes[key] = value }
    override fun putFloat(key: String, value: Float) = apply { changes[key] = value }
    override fun putBoolean(key: String, value: Boolean) = apply { changes[key] = value }
    override fun remove(key: String) = apply { changes[key] = null }
    override fun clear() = apply { values.keys.forEach { changes[it] = null } }
    override fun commit(): Boolean {
      apply()
      return true
    }
    override fun apply() {
      for ((key, value) in changes) if (value == null) values.remove(key) else values[key] = value
    }
  }
}

internal fun alert(seq: Long, kind: String, subject: String = SESSION): Alert =
  numberedAlert(JSONObject().put("seq", seq).put("at", seq).put("alert", kind).put("id", subject).put("title", "t"))!!

class AlertStoreTest {
  @Test fun onlyNumberedAlertsOfAKnownKindAreNumbered() {
    assertEquals(AlertKind.ASK, alert(1, "permission").kind)
    assertEquals(AlertKind.ASK, alert(1, "review", "r1").kind)
    assertEquals(AlertKind.OUTCOME, alert(1, "failed").kind)
    assertEquals(AlertKind.DIGEST, alert(1, "digest", "digest").kind)
    assertNull(numberedAlert(JSONObject().put("id", SESSION).put("alert", "finished")))
    assertNull(numberedAlert(JSONObject().put("id", "push-test").put("probe", "p")))
    assertNull(numberedAlert(JSONObject().put("seq", 3).put("id", SESSION).put("alert", "unknown")))
  }

  @Test fun aSeqIsHandledOnce() {
    val ledger = Ledger().handled(alert(5, "question"))
    assertEquals(Verdict.DUPLICATE, ledger.verdict(alert(5, "question")))
    assertEquals(Verdict.NEW, ledger.verdict(alert(6, "finished")))
  }

  @Test fun anOlderAlertNeverReplacesWhatItsSessionShowed() {
    val ledger = Ledger().handled(alert(9, "finished"))
    assertEquals(Verdict.STALE, ledger.verdict(alert(7, "permission")))
    assertEquals(Verdict.NEW, ledger.verdict(alert(7, "permission", OTHER)))
  }

  @Test fun theCursorCoversEverythingUpToIt() {
    val ledger = Ledger().caughtUp(10)
    assertEquals(Verdict.DUPLICATE, ledger.verdict(alert(10, "finished")))
    assertEquals(Verdict.NEW, ledger.verdict(alert(11, "finished")))
    assertEquals(10L, ledger.caughtUp(4).floor)
  }

  @Test fun recentSeqsAndSubjectsStayBounded() {
    val ledger = (1L..MAX_RECENT + 10L).fold(Ledger()) { ledger, seq -> ledger.handled(alert(seq, "finished", "s$seq")) }
    assertEquals(MAX_RECENT, ledger.recent.size)
    assertEquals(MAX_SUBJECTS, ledger.latest.size)
    assertEquals(MAX_RECENT + 10L, ledger.latest["s${MAX_RECENT + 10}"])
  }

  @Test fun aLedgerSurvivesBeingSaved() {
    val ledger = Ledger().handled(alert(3, "question")).handled(alert(4, "finished", OTHER)).caughtUp(2)
    assertEquals(ledger, Ledger.decode(ledger.encode()))
    assertEquals(Ledger(), Ledger.decode(null))
    assertEquals(Ledger(), Ledger.decode("not json"))
  }

  @Test fun catchUpReadsTheServersLog() {
    val text = """{"cursor":42,"alerts":[
      {"seq":41,"at":100,"resolved":false,"payload":{"id":"s1","alert":"finished","seq":41,"at":100,"title":"t"}},
      {"seq":40,"at":99,"resolved":true,"payload":{"id":"s1","alert":"question","seq":40,"at":99,"title":"t"}},
      {"seq":39,"at":98,"resolved":false,"payload":{"kind":"live","id":"s1"}}
    ]}"""
    val missed = parseMissed(text)
    assertEquals(42L, missed.cursor)
    assertEquals(listOf(40L to true, 41L to false), missed.alerts.map { it.alert.seq to it.resolved })
  }

  @Test fun catchUpPostsOnlyWhatStillMatters() {
    val missed = listOf(
      MissedAlert(alert(1, "permission"), resolved = true),
      MissedAlert(alert(2, "question"), resolved = false),
      MissedAlert(alert(3, "finished"), resolved = false),
      MissedAlert(alert(4, "plan", OTHER), resolved = false),
      MissedAlert(alert(5, "finished", OTHER), resolved = false),
      MissedAlert(alert(6, "finished", OTHER), resolved = false),
      MissedAlert(alert(7, "finished", OTHER), resolved = false),
      MissedAlert(alert(8, "finished", OTHER), resolved = false),
      MissedAlert(alert(9, "secret", OTHER), resolved = false),
      MissedAlert(alert(10, "digest", "digest"), resolved = false),
      MissedAlert(alert(11, "digest", "digest"), resolved = false),
    )
    assertEquals(listOf(3L, 6L, 7L, 8L, 9L, 11L), collapse(missed, Ledger()).map { it.seq })
  }

  @Test fun aBackfilledOutcomeStillShowsAfterANewerPush() {
    val ledger = Ledger().handled(alert(12, "finished"))
    assertEquals(Verdict.NEW, ledger.verdict(alert(10, "finished")))
    assertEquals(Verdict.STALE, ledger.verdict(alert(11, "question")))
    val missed = listOf(10L, 11L).map { MissedAlert(alert(it, "finished"), resolved = false) }
    assertEquals(listOf(10L, 11L), collapse(missed, ledger).map { it.seq })
  }

  @Test fun theFloorStopsShortOfAnAlertThatCouldNotPost() {
    assertEquals(6L, settledCursor(10, listOf(9L, 7L)))
    assertEquals(10L, settledCursor(10, emptyList()))
  }

  @Test fun workFromBeforeAServerWasForgottenSavesNothing() {
    val store = AlertStore(MemoryPreferences())
    val before = store.generation(SERVER)
    assertTrue(store.commit(SERVER, before) { it.caughtUp(5) })
    store.forget(SERVER)
    assertFalse(store.commit(SERVER, before) { it.caughtUp(9) })
    assertEquals(Ledger(), store.ledger(SERVER))
    assertTrue(store.commit(SERVER, store.generation(SERVER)) { it.caughtUp(9) })
    assertEquals(9L, store.ledger(SERVER).floor)
  }

  @Test fun catchUpSkipsWhatAPushAlreadyShowed() {
    val ledger = Ledger().handled(alert(3, "finished"))
    val missed = listOf(MissedAlert(alert(2, "question"), resolved = false), MissedAlert(alert(3, "finished"), resolved = false), MissedAlert(alert(4, "plan", OTHER), resolved = false))
    assertEquals(listOf(4L), collapse(missed, ledger).map { it.seq })
  }
}
