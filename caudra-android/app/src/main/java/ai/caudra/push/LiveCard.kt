package ai.caudra.push

import java.net.URLDecoder
import java.net.URLEncoder
import org.json.JSONArray
import org.json.JSONObject

/** The live payload schema this app renders; the server sends it only to devices that say so. */
internal const val LIVE_VERSION = 1
internal const val LIVE_KIND = "live"
internal const val RECORD_PREFIX = "live.record:"
/** Android 16 draws at most this many segments and merges any more into one. */
private const val MAX_STEP_SEGMENTS = 10
/** Android 16 draws at most this many points. */
private const val MAX_STEP_POINTS = 4
/** Each step's segment length, even so the tracker can sit mid-step. */
private const val STEP_LENGTH = 2
private const val PROGRESS_STYLE_API = 36
private const val MILLIS_PER_SECOND = 1000L
/** Leeway for the wall clock against the elapsed-time alarm that times the card out. */
private const val TIMEOUT_SLACK_MS = 1000L
private const val KEY_SEPARATOR = ":"
private const val ENCODING = "UTF-8"
private const val COUNT_SEPARATOR = " · "
private const val STEP_SEPARATOR = ": "
private const val REVIEW_CHIP = "Review"
private const val ACTIVE_CHIP = "Active"
private const val UNTITLED = "Session"
private const val WORKING = "Working"
private const val SLOW = "slow"
private const val RETRYING = "retrying"
private const val RETRYING_TEXT = "Trying the request again"
private const val WAITING = "Waiting for you"
private val BLOCKED: Map<String, String> = mapOf(
  "permission" to "Needs your approval",
  "question" to "Has a question for you",
  "secret" to "Needs a secret from you",
  "auth" to "Needs you to sign in",
  "plan" to "Plan ready for review",
  "provider" to "Model provider not answering",
)

internal enum class LiveState(val wire: String) { WORKING("working"), BLOCKED("blocked"), ENDED("ended") }

internal enum class TodoStatus(val wire: String) { COMPLETED("completed"), CANCELLED("cancelled"), IN_PROGRESS("in_progress"), PENDING("pending") }

internal data class LiveTodo(val text: String, val status: TodoStatus)

/** A window of the todo list starting at index [first]; the counts cover the whole list. */
internal data class LiveTodos(val items: List<LiveTodo>, val first: Int, val done: Int, val total: Int, val cancelled: Int, val focus: Int?) {
  val focused: LiveTodo? get() = focus?.let { items.getOrNull(it - first) }
}

internal data class LiveSnapshot(
  val node: String,
  val session: String,
  val generation: Long,
  val rev: Long,
  val state: LiveState,
  val reason: String?,
  val title: String,
  val subagents: Int,
  val shells: Int,
  val todos: LiveTodos?,
  val url: String,
  /** Unix seconds. */
  val expires: Long,
  /** What keeps the model's answer, null while nothing unusual does. */
  val delayed: String? = null,
)

/**
 * What the phone remembers of one followed session: the follow's generation, the newest revision shown, and the
 * newest generation dismissed, unfollowed or ended, so that no push of it or an older follow shows a card again.
 */
internal data class FollowRecord(val generation: Long, val rev: Long = 0, val dismissed: Long = 0) {
  val following: Boolean get() = generation > dismissed

  fun toJson(): String = JSONObject().put("gen", generation).put("rev", rev).put("dismissed", dismissed).toString()

  companion object {
    fun parse(text: String?): FollowRecord? = text?.let {
      runCatching {
        val json = JSONObject(it)
        FollowRecord(json.getLong("gen"), json.optLong("rev"), json.optLong("dismissed"))
      }.getOrNull()
    }
  }
}

internal enum class Refusal { NOT_FOLLOWED, STALE, DISMISSED, EXPIRED }

internal sealed interface Admission {
  data class Show(val record: FollowRecord) : Admission
  data object End : Admission
  data class Refuse(val refusal: Refusal) : Admission
}

/** Whether [snapshot] may replace the card that [record] describes, at [nowSeconds]. */
internal fun admit(record: FollowRecord?, snapshot: LiveSnapshot, nowSeconds: Long): Admission = when {
  record == null -> Admission.Refuse(Refusal.NOT_FOLLOWED)
  snapshot.generation < record.generation -> Admission.Refuse(Refusal.STALE)
  snapshot.generation <= record.dismissed -> Admission.Refuse(Refusal.DISMISSED)
  snapshot.state == LiveState.ENDED -> Admission.End
  snapshot.expires <= nowSeconds -> Admission.Refuse(Refusal.EXPIRED)
  snapshot.generation == record.generation && snapshot.rev <= record.rev -> Admission.Refuse(Refusal.STALE)
  else -> Admission.Show(record.copy(generation = snapshot.generation, rev = snapshot.rev))
}

/** The record once a follow of [generation] succeeded: never older than one already seen. */
internal fun armed(record: FollowRecord?, generation: Long): FollowRecord =
  record?.takeIf { it.generation >= generation } ?: FollowRecord(generation, dismissed = record?.dismissed ?: 0)

/** The record once the card of [generation] was unpinned or swiped away. */
internal fun dismissed(record: FollowRecord?, generation: Long): FollowRecord =
  (record ?: FollowRecord(generation)).let { it.copy(generation = maxOf(it.generation, generation), dismissed = maxOf(it.dismissed, generation)) }

/**
 * The record once the follow ended or the app dropped it: kept as a floor, so a retried push of that follow
 * cannot show a card while a new follow waits for its generation. A follow that never got one leaves nothing.
 */
internal fun disarmed(record: FollowRecord?): FollowRecord? = record?.takeIf { it.generation > 0 }?.let { dismissed(it, it.generation) }

/** Whether dismissing the card of [generation] applies, rather than reaching a newer follow that replaced it. */
internal fun dismissalApplies(record: FollowRecord?, generation: Long): Boolean = record == null || record.following && record.generation == generation

/**
 * Whether Android removed the card because its timeout ran out rather than because the user swiped it: both send the
 * delete intent, and the timeout ends at the snapshot's expiry.
 */
internal fun timedOut(expiresSeconds: Long, nowMillis: Long): Boolean = nowMillis >= expiresSeconds * MILLIS_PER_SECOND - TIMEOUT_SLACK_MS

/** A card dismissed while the app may not run, still to be unfollowed on its server. */
internal data class Unfollow(val instance: String, val node: String, val session: String, val generation: Long) {
  fun toJson(): JSONObject = JSONObject().put("instance", instance).put("node", node).put("session", session).put("gen", generation)
}

internal fun parseUnfollows(text: String?): List<Unfollow> = runCatching {
  val items = JSONArray(text ?: "[]")
  (0 until items.length()).map { index ->
    val item = items.getJSONObject(index)
    Unfollow(item.getString("instance"), item.getString("node"), item.getString("session"), item.getLong("gen"))
  }
}.getOrDefault(emptyList())

internal fun encodeUnfollows(items: List<Unfollow>): String = JSONArray(items.map(Unfollow::toJson)).toString()

/** The queue with [item] added once. */
internal fun queued(pending: List<Unfollow>, item: Unfollow): List<Unfollow> = if (item in pending) pending else pending + item

/** Parses a live payload, or null when its version is unknown or a field is missing. */
internal fun parseLive(payload: JSONObject): LiveSnapshot? = runCatching {
  if (payload.getInt("v") != LIVE_VERSION || payload.getString("kind") != LIVE_KIND) return null
  LiveSnapshot(
    node = payload.getString("node"),
    session = payload.getString("session"),
    generation = payload.getLong("gen"),
    rev = payload.getLong("rev"),
    state = LiveState.entries.first { it.wire == payload.getString("state") },
    reason = if (payload.isNull("reason")) null else payload.getString("reason"),
    title = payload.optString("name", payload.optString("title")),
    subagents = payload.optInt("subagents"),
    shells = payload.optInt("shells"),
    todos = if (payload.isNull("todos")) null else parseTodos(payload.getJSONObject("todos")),
    url = payload.getString("url"),
    expires = payload.getLong("expires"),
    delayed = payload.optJSONObject("request")?.let(::delayText),
  )
}.getOrNull()

private fun delayText(request: JSONObject): String? = when (request.optString("kind")) {
  SLOW -> "${request.getString("provider")} is slow to respond"
  RETRYING -> RETRYING_TEXT
  else -> null
}

/** Null for an empty list, which the card shows as no list. */
private fun parseTodos(json: JSONObject): LiveTodos? {
  if (json.getInt("total") <= 0) return null
  val items: JSONArray = json.getJSONArray("items")
  return LiveTodos(
    items = (0 until items.length()).map { index ->
      val item = items.getJSONObject(index)
      LiveTodo(item.getString("text"), TodoStatus.entries.first { it.wire == item.getString("status") })
    },
    first = json.getInt("first"),
    done = json.getInt("done"),
    total = json.getInt("total"),
    cancelled = json.getInt("cancelled"),
    focus = if (json.has("focus") && !json.isNull("focus")) json.getInt("focus") else null,
  )
}

/** Distinct from an alert's `$instance:$id`, and under the same `$instance:` prefix so sign-out cancels it too. */
internal fun liveTag(instance: String, node: String, session: String): String = "$instance:live:$node:$session"

internal fun recordKey(instance: String, node: String, session: String): String =
  RECORD_PREFIX + listOf(instance, node, session).joinToString(KEY_SEPARATOR) { URLEncoder.encode(it, ENCODING) }

/** The (instance, node, session) a [recordKey] names, or null for another key. */
internal fun parseRecordKey(key: String): Triple<String, String, String>? {
  if (!key.startsWith(RECORD_PREFIX)) return null
  val parts = key.removePrefix(RECORD_PREFIX).split(KEY_SEPARATOR).map { URLDecoder.decode(it, ENCODING) }
  return if (parts.size == 3) Triple(parts[0], parts[1], parts[2]) else null
}

/** What the card says. The public version shows on a locked screen and never names the session or a todo. */
internal data class CardText(
  val title: String,
  val text: String,
  val subText: String?,
  val chip: String,
  val publicTitle: String,
  val publicText: String?,
)

internal fun cardText(snapshot: LiveSnapshot, countsOnly: Boolean): CardText {
  val state = when (snapshot.state) {
    LiveState.BLOCKED -> BLOCKED[snapshot.reason] ?: WAITING
    else -> snapshot.delayed ?: WORKING
  }
  val counts = listOfNotNull(
    plural(snapshot.subagents, "subagent").takeIf { snapshot.subagents > 0 },
    plural(snapshot.shells, "shell").takeIf { snapshot.shells > 0 },
  )
  val todos = snapshot.todos
  val step = todos?.let(::stepLabel)
  val focused = todos?.focused?.takeUnless { countsOnly }
  val text = step?.let { label -> focused?.let { label + STEP_SEPARATOR + it.text } ?: label } ?: state
  val chip = when {
    snapshot.state == LiveState.BLOCKED -> REVIEW_CHIP
    todos != null -> "${todos.done}/${todos.total}"
    else -> ACTIVE_CHIP
  }
  return CardText(
    title = snapshot.title.ifBlank { UNTITLED },
    text = text,
    subText = (listOfNotNull(state.takeIf { todos != null }) + counts).joinToString(COUNT_SEPARATOR).ifEmpty { null },
    chip = chip,
    publicTitle = state,
    publicText = step,
  )
}

/** "Step N of M" for the step in hand, or how many are done once none is left. */
private fun stepLabel(todos: LiveTodos): String =
  todos.focus?.let { "Step ${it + 1} of ${todos.total}" } ?: "${todos.done} of ${todos.total} done"

private fun plural(count: Int, noun: String): String = if (count == 1) "1 $noun" else "$count ${noun}s"

internal data class SegmentSpec(val status: TodoStatus, val length: Int)

/** The progress bar: its segments in order, the points between them, and where the tracker stands. */
internal data class ProgressSpec(val segments: List<SegmentSpec>, val points: List<Int>, val progress: Int)

/**
 * The progress bar as steps, the way navigation shows a route: one segment per todo in list order while the whole
 * list fits, a point at each step boundary while those fit too, and the tracker halfway along the step in hand. A
 * longer list gets one segment per status, finished work first, with the tracker where it ends.
 */
internal fun progressSpec(todos: LiveTodos): ProgressSpec {
  if (todos.total <= MAX_STEP_SEGMENTS && todos.first == 0 && todos.items.size == todos.total) {
    val boundaries = todos.total - 1
    return ProgressSpec(
      segments = todos.items.map { SegmentSpec(it.status, STEP_LENGTH) },
      points = if (boundaries <= MAX_STEP_POINTS) (1..boundaries).map { it * STEP_LENGTH } else emptyList(),
      progress = todos.focus?.let { it * STEP_LENGTH + STEP_LENGTH / 2 } ?: (todos.total * STEP_LENGTH),
    )
  }
  val finished = todos.done + todos.cancelled
  return ProgressSpec(
    segments = listOf(
      SegmentSpec(TodoStatus.COMPLETED, todos.done),
      SegmentSpec(TodoStatus.CANCELLED, todos.cancelled),
      SegmentSpec(TodoStatus.PENDING, todos.total - finished),
    ).filter { it.length > 0 },
    points = emptyList(),
    progress = finished,
  )
}

/** Android 16 draws segmented progress and the status chip; older versions get a plain bar. */
internal fun usesProgressStyle(sdk: Int): Boolean = sdk >= PROGRESS_STYLE_API

/** How long the card may show [snapshot] before it is stale, in milliseconds from [nowMillis]. */
internal fun timeoutMillis(snapshot: LiveSnapshot, nowMillis: Long): Long = snapshot.expires * MILLIS_PER_SECOND - nowMillis
