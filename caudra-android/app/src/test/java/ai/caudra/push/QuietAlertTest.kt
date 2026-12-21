package ai.caudra.push

import android.app.NotificationManager
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class QuietAlertTest {
  private val finished = """{"id":"s","title":"Fix the flaky test","body":"Finished its turn","url":"caudra://n/self/s/s","finished":{"reply":"Patched the parser"}"""

  @Test fun quietFinishGoesToTheLowImportanceChannel() {
    val quiet = alertChannel(JSONObject("$finished,\"quiet\":true}"))
    val loud = alertChannel(JSONObject("$finished}"))
    assertEquals(NotificationManager.IMPORTANCE_LOW, quiet.importance)
    assertEquals(NotificationManager.IMPORTANCE_HIGH, loud.importance)
    assertNotEquals(loud.id, quiet.id)
  }

  @Test fun lockScreenShowsTheSameRedactedTextQuietOrNot() {
    val quiet = alertTexts(JSONObject("$finished,\"quiet\":true}")).locked
    val loud = alertTexts(JSONObject("$finished}")).locked
    assertEquals(loud, quiet)
    assertEquals(AlertText("Fix the flaky test", "Finished its turn"), quiet)
    assertFalse(quiet.toString().contains("Patched the parser"))
  }

  @Test fun lockScreenShowsOnlyTheCountOfADigest() {
    val texts = alertTexts(JSONObject("""{"id":"digest","title":"2 sessions finished","body":"Rename the zebra parser, Fix the flaky test","url":"/"}"""))
    assertTrue(texts.shown.body.contains("zebra parser"))
    assertFalse(texts.locked.toString().contains("zebra parser"))
    assertEquals(AlertText("2 sessions finished", ""), texts.locked)
  }

  @Test fun promptNamesArePrivate() {
    val payload = JSONObject("$finished}").put("title", "Caudra session").put("name", "Private prompt")
    val texts = alertTexts(payload)
    assertEquals("Private prompt", texts.shown.title)
    assertEquals("Caudra session", texts.locked.title)
    val digest = alertTexts(JSONObject().put("id", "digest").put("title", "1 session finished").put("names", "Private prompt"))
    assertEquals("Private prompt", digest.shown.body)
    assertEquals(AlertText("1 session finished", ""), digest.locked)
  }

  @Test fun restrictedAlertsNeverUseTheBodyOrDigestNamesEvenOnOlderServers() {
    val payload = JSONObject("$finished}").put("name", "Private project")
    val hidden = alertTexts(payload, Previews.Hidden)
    assertEquals(AlertText("Caudra", "Open Caudra to review"), hidden.shown)
    assertEquals(hidden.shown, hidden.locked)
    val titles = alertTexts(payload, Previews.Titles)
    assertEquals(AlertText("Private project", hidden.shown.body), titles.shown)
    assertEquals(hidden.locked, titles.locked)
    payload.put("id", "digest").put("names", "Another project")
    assertEquals(hidden, alertTexts(payload, Previews.Titles))
  }

  @Test fun onlyATestPushCarriesAProbe() {
    assertEquals("check-1", testProbe(JSONObject().put("id", "push-test").put("probe", "check-1")))
    assertNull(testProbe(JSONObject().put("id", "push-test")))
    assertNull(testProbe(JSONObject(finished + "}").put("probe", "check-1")))
  }

  @Test fun testPushAppearsEvenInSettings() {
    assertEquals(Delivery.ALERT, delivery(JSONObject().put("id", "push-test"), foreground = true))
  }
}
