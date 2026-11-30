package ai.caudra.push

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

private const val SESSION = "s1"
private const val OTHER = "s2"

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

  @Test fun catchUpSkipsWhatAPushAlreadyShowed() {
    val ledger = Ledger().handled(alert(3, "finished"))
    val missed = listOf(MissedAlert(alert(2, "question"), resolved = false), MissedAlert(alert(3, "finished"), resolved = false), MissedAlert(alert(4, "plan", OTHER), resolved = false))
    assertEquals(listOf(4L), collapse(missed, ledger).map { it.seq })
  }
}
