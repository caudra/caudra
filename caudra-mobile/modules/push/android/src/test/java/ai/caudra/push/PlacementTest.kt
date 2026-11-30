package ai.caudra.push

import org.junit.Assert.assertEquals
import org.junit.Test

private const val INSTANCE = "server"
private const val SESSION = "s1"

class PlacementTest {
  @Test fun aNewerAskReplacesTheSessionsAsk() {
    val shown = listOf(askTag(INSTANCE, SESSION))
    assertEquals(Placement(askTag(INSTANCE, SESSION), emptyList()), placement(INSTANCE, alert(5, "question"), shown))
  }

  @Test fun anOutcomeCancelsTheSessionsAsk() {
    val shown = listOf(askTag(INSTANCE, SESSION), askTag(INSTANCE, "s2"))
    assertEquals(Placement(turnTag(INSTANCE, SESSION, 6), listOf(askTag(INSTANCE, SESSION))), placement(INSTANCE, alert(6, "finished"), shown))
  }

  @Test fun outcomesStackAndKeepTheNewestThree() {
    val shown = listOf(3L, 1L, 2L).map { turnTag(INSTANCE, SESSION, it) } + turnTag(INSTANCE, "s2", 0)
    val placed = placement(INSTANCE, alert(4, "failed"), shown)
    assertEquals(Placement(turnTag(INSTANCE, SESSION, 4), listOf(turnTag(INSTANCE, SESSION, 1))), placed)
  }

  @Test fun anOutcomeOlderThanTheThreeShownPostsNothing() {
    val shown = listOf(5L, 6L, 7L).map { turnTag(INSTANCE, SESSION, it) }
    assertEquals(Placement(null, emptyList()), placement(INSTANCE, alert(4, "finished"), shown))
  }

  @Test fun theOldOneNotificationPerSessionGoesAway() {
    val shown = listOf(legacyTag(INSTANCE, SESSION))
    assertEquals(Placement(askTag(INSTANCE, SESSION), shown), placement(INSTANCE, alert(5, "permission"), shown))
    assertEquals(Placement(turnTag(INSTANCE, SESSION, 5), shown), placement(INSTANCE, alert(5, "finished"), shown))
  }

  @Test fun aDigestKeepsItsOneTag() {
    assertEquals(Placement("$INSTANCE:digest", emptyList()), placement(INSTANCE, alert(5, "digest", "digest"), listOf("$INSTANCE:digest")))
  }
}
