package ai.caudra.push

import org.junit.Assert.assertEquals
import org.junit.Test

private const val INSTANCE = "server"
private const val SESSION = "s1"

class PlacementTest {
  @Test fun aNewerAskReplacesTheSessionsAsk() {
    val shown = mapOf(askTag(INSTANCE, SESSION) to 4L)
    assertEquals(Placement(askTag(INSTANCE, SESSION), emptyList()), placement(INSTANCE, alert(5, "question"), shown))
  }

  @Test fun anOlderAskNeverReplacesANewerOne() {
    val shown = mapOf(askTag(INSTANCE, SESSION) to 7L)
    assertEquals(Placement(null, emptyList()), placement(INSTANCE, alert(5, "question"), shown))
  }

  @Test fun anOutcomeCancelsTheSessionsAsk() {
    val shown = mapOf(askTag(INSTANCE, SESSION) to 5L, askTag(INSTANCE, "s2") to 3L)
    assertEquals(Placement(turnTag(INSTANCE, SESSION, 6), listOf(askTag(INSTANCE, SESSION))), placement(INSTANCE, alert(6, "finished"), shown))
  }

  @Test fun aBackfilledOutcomeKeepsANewerAsk() {
    val shown = mapOf(askTag(INSTANCE, SESSION) to 12L)
    assertEquals(Placement(turnTag(INSTANCE, SESSION, 10), emptyList()), placement(INSTANCE, alert(10, "finished"), shown))
  }

  @Test fun outcomesStackAndKeepTheNewestThree() {
    val shown = listOf(3L, 1L, 2L).associate { turnTag(INSTANCE, SESSION, it) to it } + (turnTag(INSTANCE, "s2", 0) to 0L)
    val placed = placement(INSTANCE, alert(4, "failed"), shown)
    assertEquals(Placement(turnTag(INSTANCE, SESSION, 4), listOf(turnTag(INSTANCE, SESSION, 1))), placed)
  }

  @Test fun anOutcomeOlderThanTheThreeShownPostsNothing() {
    val shown = listOf(5L, 6L, 7L).associate { turnTag(INSTANCE, SESSION, it) to it }
    assertEquals(Placement(null, emptyList()), placement(INSTANCE, alert(4, "finished"), shown))
  }

  @Test fun theOldOneNotificationPerSessionGoesAway() {
    val shown = mapOf<String, Long?>(legacyTag(INSTANCE, SESSION) to null)
    assertEquals(Placement(askTag(INSTANCE, SESSION), shown.keys.toList()), placement(INSTANCE, alert(5, "permission"), shown))
    assertEquals(Placement(turnTag(INSTANCE, SESSION, 5), shown.keys.toList()), placement(INSTANCE, alert(5, "finished"), shown))
  }

  @Test fun aDigestKeepsItsOneTag() {
    assertEquals(Placement("$INSTANCE:digest", emptyList()), placement(INSTANCE, alert(5, "digest", "digest"), mapOf("$INSTANCE:digest" to 4L)))
  }

  @Test fun aResolvedAskInTheShadeIsClearedButNotANewerOne() {
    val missed = listOf(MissedAlert(alert(4, "permission"), resolved = true), MissedAlert(alert(6, "question", "s2"), resolved = true))
    val shown = mapOf(askTag(INSTANCE, SESSION) to 4L, askTag(INSTANCE, "s2") to 9L)
    assertEquals(listOf(askTag(INSTANCE, SESSION)), resolvedAsks(INSTANCE, missed, shown))
  }

  @Test fun catchUpLooksBackToTheOldestAskInTheShade() {
    val shown = mapOf(askTag(INSTANCE, SESSION) to 4L, turnTag(INSTANCE, SESSION, 2) to 2L)
    assertEquals(3L, catchUpAfter(10, shown))
    assertEquals(10L, catchUpAfter(10, mapOf(turnTag(INSTANCE, SESSION, 2) to 2L)))
    assertEquals(null, catchUpAfter(null, shown))
  }
}
