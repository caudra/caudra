package ai.caudra.push

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

private const val NOW = 1_795_000_000L
private const val GENERATION = 1_795_000_000_100L
private const val REV = 1_795_000_000_200L
private const val INSTANCE = "server:1"
private const val NODE = "self"
private const val SESSION = "0190abcd"
private const val TITLE = "Fix the login page"

private fun payload(
  state: String = "working",
  generation: Long = GENERATION,
  rev: Long = REV,
  expires: Long = NOW + 900,
  version: Int = LIVE_VERSION,
  todos: String? = """{"items":[{"text":"Read","status":"completed"},{"text":"Edit","status":"in_progress"},{"text":"Test","status":"pending"}],"first":0,"done":1,"total":3,"cancelled":0,"focus":1}""",
  reason: String? = null,
): JSONObject = JSONObject(
  """{"v":$version,"kind":"live","node":"$NODE","session":"$SESSION","gen":$generation,"rev":$rev,"state":"$state",""" +
    """"reason":${reason?.let { "\"$it\"" } ?: "null"},"title":"$TITLE","subagents":2,"shells":1,"todos":${todos ?: "null"},""" +
    """"url":"caudra://n/$NODE/s/$SESSION","expires":$expires}""",
)

private fun snapshot(json: JSONObject = payload()): LiveSnapshot = parseLive(json)!!

class LiveCardTest {
  @Test fun promptNameAppearsOnlyOnPrivateCard() {
    val text = cardText(snapshot(payload().put("name", "Private prompt")), countsOnly = false)
    assertEquals("Private prompt", text.title)
    assertEquals("Working", text.publicTitle)
  }

  @Test
  fun parses_a_v1_payload() {
    val parsed = snapshot()
    assertEquals(LiveState.WORKING, parsed.state)
    assertEquals(GENERATION, parsed.generation)
    assertEquals(3, parsed.todos!!.total)
    assertEquals(LiveTodo("Edit", TodoStatus.IN_PROGRESS), parsed.todos!!.focused)
    assertNull(parsed.reason)
  }

  @Test
  fun refuses_an_unknown_version() {
    assertNull(parseLive(payload(version = LIVE_VERSION + 1)))
  }

  @Test
  fun reads_a_list_with_nothing_left_and_no_list() {
    val finished = snapshot(payload(todos = """{"items":[{"text":"Read","status":"completed"}],"first":0,"done":1,"total":1,"cancelled":0}"""))
    assertNull(finished.todos!!.focus)
    assertNull(snapshot(payload(todos = null)).todos)
  }

  @Test
  fun refuses_a_session_this_phone_does_not_follow() {
    assertEquals(Admission.Refuse(Refusal.NOT_FOLLOWED), admit(null, snapshot(), NOW))
  }

  @Test
  fun shows_a_followed_snapshot_and_remembers_its_revision() {
    assertEquals(Admission.Show(FollowRecord(GENERATION, REV)), admit(FollowRecord(GENERATION), snapshot(), NOW))
  }

  @Test
  fun refuses_a_replayed_or_older_revision() {
    val record = FollowRecord(GENERATION, REV)
    assertEquals(Admission.Refuse(Refusal.STALE), admit(record, snapshot(), NOW))
    assertEquals(Admission.Refuse(Refusal.STALE), admit(record, snapshot(payload(rev = REV - 1)), NOW))
  }

  @Test
  fun refuses_an_expired_snapshot() {
    assertEquals(Admission.Refuse(Refusal.EXPIRED), admit(FollowRecord(GENERATION), snapshot(payload(expires = NOW)), NOW))
  }

  @Test
  fun refuses_an_older_follow_and_takes_a_newer_one() {
    val record = FollowRecord(GENERATION, REV)
    assertEquals(Admission.Refuse(Refusal.STALE), admit(record, snapshot(payload(generation = GENERATION - 1, rev = REV + 1)), NOW))
    assertEquals(Admission.Show(FollowRecord(GENERATION + 1, REV - 1)), admit(record, snapshot(payload(generation = GENERATION + 1, rev = REV - 1)), NOW))
  }

  @Test
  fun a_dismissed_follow_stays_dismissed_until_a_new_follow() {
    val record = dismissed(FollowRecord(GENERATION, REV), GENERATION)
    assertFalse(record.following)
    assertEquals(Admission.Refuse(Refusal.DISMISSED), admit(record, snapshot(payload(rev = REV + 1)), NOW))
    assertEquals(Admission.Refuse(Refusal.DISMISSED), admit(record, snapshot(payload(state = "ended", rev = REV + 1)), NOW))
    val rearmed = armed(record, GENERATION)
    assertFalse(rearmed.following)
    assertTrue(armed(record, GENERATION + 1).following)
  }

  @Test
  fun arming_never_goes_back_to_an_older_follow() {
    assertEquals(FollowRecord(GENERATION), armed(null, GENERATION))
    assertEquals(GENERATION + 1, armed(FollowRecord(GENERATION + 1), GENERATION).generation)
  }

  @Test
  fun ends_even_after_expiry_but_not_for_an_older_follow() {
    val record = FollowRecord(GENERATION, REV)
    assertEquals(Admission.End, admit(record, snapshot(payload(state = "ended", rev = REV + 1, expires = NOW - 1)), NOW))
    assertEquals(Admission.Refuse(Refusal.STALE), admit(record, snapshot(payload(state = "ended", generation = GENERATION - 1)), NOW))
  }

  @Test
  fun record_survives_its_own_encoding() {
    val record = FollowRecord(GENERATION, REV, GENERATION - 5)
    assertEquals(record, FollowRecord.parse(record.toJson()))
    assertNull(FollowRecord.parse("not json"))
  }

  @Test
  fun tag_shares_the_instance_prefix_and_differs_from_alerts() {
    val tag = liveTag(INSTANCE, NODE, SESSION)
    assertEquals("$INSTANCE:live:$NODE:$SESSION", tag)
    assertTrue(tag.startsWith("$INSTANCE:"))
  }

  @Test
  fun record_key_round_trips_values_holding_the_separator() {
    assertEquals(Triple(INSTANCE, NODE, SESSION), parseRecordKey(recordKey(INSTANCE, NODE, SESSION)))
    assertNull(parseRecordKey("live.unfollows"))
  }

  @Test
  fun texts_name_the_step_in_hand_unless_counts_only() {
    val text = cardText(snapshot(), countsOnly = false)
    assertEquals(TITLE, text.title)
    assertEquals("Step 2 of 3: Edit", text.text)
    assertEquals("Working · 2 subagents · 1 shell", text.subText)
    assertEquals("1/3", text.chip)
    assertEquals("Working", text.publicTitle)
    assertEquals("Step 2 of 3", text.publicText)
    assertEquals("Step 2 of 3", cardText(snapshot(), countsOnly = true).text)
  }

  @Test
  fun texts_name_a_pending_step_the_same_way() {
    val next = payload(todos = """{"items":[{"text":"Read","status":"completed"},{"text":"Test","status":"pending"}],"first":0,"done":1,"total":2,"cancelled":0,"focus":1}""")
    assertEquals("Step 2 of 2: Test", cardText(snapshot(next), countsOnly = false).text)
  }

  @Test
  fun a_finished_list_says_how_many_are_done() {
    val finished = payload(todos = """{"items":[{"text":"Read","status":"completed"}],"first":0,"done":1,"total":1,"cancelled":0}""")
    assertEquals("1 of 1 done", cardText(snapshot(finished), countsOnly = false).text)
  }

  @Test
  fun without_a_list_the_card_says_working_without_steps() {
    val text = cardText(snapshot(payload(todos = null)), countsOnly = false)
    assertEquals("Working", text.text)
    assertEquals("2 subagents · 1 shell", text.subText)
    assertNull(text.publicText)
    assertNull(snapshot(payload(todos = """{"items":[],"first":0,"done":0,"total":0,"cancelled":0}""")).todos)
  }

  @Test
  fun a_request_that_takes_long_replaces_working() {
    fun card(request: String, state: String = "working", todos: String? = null) =
      cardText(snapshot(payload(state = state, reason = "question", todos = todos).put("request", JSONObject(request))), countsOnly = false)
    val slow = """{"kind":"slow","provider":"Anthropic"}"""
    assertEquals("Anthropic is slow to respond", card(slow).text)
    assertEquals("Trying the request again", card("""{"kind":"retrying"}""").text)
    assertEquals("Working", card("""{"kind":"later"}""").text)
    assertEquals("Has a question for you", card(slow, state = "blocked").text)
    val listed = """{"items":[{"text":"Read","status":"in_progress"}],"first":0,"done":0,"total":1,"cancelled":0,"focus":0}"""
    assertEquals("Anthropic is slow to respond · 2 subagents · 1 shell", card(slow, todos = listed).subText)
  }

  @Test
  fun blocked_card_asks_for_review() {
    val text = cardText(snapshot(payload(state = "blocked", reason = "permission", todos = null)), countsOnly = false)
    assertEquals("Review", text.chip)
    assertEquals("Needs your approval", text.text)
    assertEquals("2 subagents · 1 shell", text.subText)
  }

  @Test
  fun a_card_waiting_on_a_secret_says_so() {
    val text = cardText(snapshot(payload(state = "blocked", reason = "secret", todos = null)), countsOnly = false)
    assertEquals("Needs a secret from you", text.text)
  }

  @Test
  fun a_card_whose_provider_gives_no_answers_says_so() {
    val text = cardText(snapshot(payload(state = "blocked", reason = "provider", todos = null)), countsOnly = false)
    assertEquals("Model provider not answering", text.text)
  }

  @Test
  fun a_whole_short_list_gets_one_step_per_item_in_list_order() {
    val todos = LiveTodos(
      listOf(LiveTodo("a", TodoStatus.COMPLETED), LiveTodo("b", TodoStatus.CANCELLED), LiveTodo("c", TodoStatus.IN_PROGRESS), LiveTodo("d", TodoStatus.PENDING)),
      first = 0, done = 1, total = 4, cancelled = 1, focus = 2,
    )
    assertEquals(
      ProgressSpec(
        segments = listOf(TodoStatus.COMPLETED, TodoStatus.CANCELLED, TodoStatus.IN_PROGRESS, TodoStatus.PENDING).map { SegmentSpec(it, 2) },
        points = listOf(2, 4, 6),
        progress = 5,
      ),
      progressSpec(todos),
    )
  }

  @Test
  fun a_list_past_the_point_cap_keeps_its_steps_without_points() {
    val items = List(10) { LiveTodo("step", if (it < 9) TodoStatus.COMPLETED else TodoStatus.IN_PROGRESS) }
    val spec = progressSpec(LiveTodos(items, first = 0, done = 9, total = 10, cancelled = 0, focus = 9))
    assertEquals(10, spec.segments.size)
    assertEquals(emptyList<Int>(), spec.points)
    assertEquals(19, spec.progress)
  }

  @Test
  fun a_finished_list_puts_the_tracker_at_the_end() {
    val items = List(2) { LiveTodo("step", TodoStatus.COMPLETED) }
    assertEquals(4, progressSpec(LiveTodos(items, first = 0, done = 2, total = 2, cancelled = 0, focus = null)).progress)
  }

  @Test
  fun a_list_past_the_segment_cap_gets_segments_by_status_summing_to_the_total() {
    val items = List(11) { LiveTodo("step", TodoStatus.PENDING) }
    val whole = progressSpec(LiveTodos(items, first = 0, done = 0, total = 11, cancelled = 0, focus = 0))
    assertEquals(listOf(SegmentSpec(TodoStatus.PENDING, 11)), whole.segments)
    val todos = LiveTodos(listOf(LiveTodo("x", TodoStatus.IN_PROGRESS)), first = 7, done = 5, total = 20, cancelled = 2, focus = 7)
    val spec = progressSpec(todos)
    assertEquals(listOf(SegmentSpec(TodoStatus.COMPLETED, 5), SegmentSpec(TodoStatus.CANCELLED, 2), SegmentSpec(TodoStatus.PENDING, 13)), spec.segments)
    assertEquals(todos.total, spec.segments.sumOf { it.length })
    assertEquals(7, spec.progress)
  }

  @Test
  fun android_15_falls_back_to_a_plain_progress_bar() {
    assertFalse(usesProgressStyle(35))
    assertTrue(usesProgressStyle(36))
  }

  @Test
  fun timeout_runs_to_the_snapshot_expiry() {
    assertEquals(900_000L, timeoutMillis(snapshot(), NOW * 1000))
  }

  @Test
  fun a_delete_at_the_expiry_is_a_timeout_and_one_before_it_a_swipe() {
    val expires = snapshot().expires
    assertTrue(timedOut(expires, expires * 1000))
    assertTrue(timedOut(expires, expires * 1000 + 5_000))
    assertFalse(timedOut(expires, NOW * 1000))
  }

  @Test
  fun a_disarmed_follow_refuses_its_retried_pushes_while_a_new_follow_is_armed_without_a_generation() {
    val rearmed = armed(disarmed(FollowRecord(GENERATION, REV)), 0)
    assertFalse(rearmed.following)
    assertEquals(Admission.Refuse(Refusal.DISMISSED), admit(rearmed, snapshot(payload(rev = REV + 1)), NOW))
    assertEquals(Admission.Show(FollowRecord(GENERATION + 1, REV + 1, GENERATION)), admit(rearmed, snapshot(payload(generation = GENERATION + 1, rev = REV + 1)), NOW))
    assertTrue(armed(rearmed, GENERATION + 1).following)
  }

  @Test
  fun disarming_a_follow_that_never_got_a_generation_leaves_nothing() {
    assertNull(disarmed(null))
    assertNull(disarmed(FollowRecord(0)))
  }

  @Test
  fun a_dismissal_applies_to_its_own_follow_but_not_to_a_newer_one() {
    assertTrue(dismissalApplies(FollowRecord(GENERATION, REV), GENERATION))
    assertTrue(dismissalApplies(null, GENERATION))
    assertFalse(dismissalApplies(FollowRecord(GENERATION + 1), GENERATION))
  }

  @Test
  fun queued_unfollows_stay_until_each_is_acknowledged() {
    val first = Unfollow(INSTANCE, NODE, SESSION, GENERATION)
    val newer = first.copy(generation = GENERATION + 1)
    val pending = queued(queued(queued(emptyList(), first), newer), first)
    assertEquals(listOf(first, newer), pending)
    val stored = parseUnfollows(encodeUnfollows(pending))
    assertEquals(pending, stored)
    assertEquals(listOf(newer), parseUnfollows(encodeUnfollows(stored - first)))
    assertEquals(emptyList<Unfollow>(), parseUnfollows("not json"))
  }

  @Test
  fun alerts_stay_out_of_the_shade_in_the_foreground_but_live_cards_do_not() {
    val alert = JSONObject("""{"id":"finished","title":"Finished its turn"}""")
    assertEquals(Delivery.ALERT, delivery(alert, foreground = false))
    assertEquals(Delivery.SHOWN_IN_APP, delivery(alert, foreground = true))
    assertEquals(Delivery.LIVE_CARD, delivery(payload(), foreground = true))
  }
}
