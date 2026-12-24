package ai.caudra.android.chat

import java.util.TreeMap
import org.json.JSONObject

private const val LIVE_PAGE = "live"
private const val SAVED_PAGE = "saved"
private const val THOUGHT_INFIX = ":thought:"
private const val MAX_PAGES = 8
private const val MAX_SHOWN = 400
private const val MAX_DISCARDED = 1024
private val ID_PREFIXES = setOf("user", "agent", "thought", "tool")

internal enum class ChildShown { Rows, Loading, Empty, Failed }

private class HeldPage(val previous: Int?, val end: Int, val updates: List<JSONObject>, val notices: List<ChildNotice>)

private fun storedId(id: String): String = id.substringBefore(THOUGHT_INFIX)

internal fun entryId(key: String): String? {
    val prefix = key.substringBefore(':', "")
    return if (prefix in ID_PREFIXES) storedId(key.substring(prefix.length + 1)) else null
}

private fun updateId(update: JSONObject): String? = when (update.text("sessionUpdate")) {
    "user_message_chunk", "agent_message_chunk", "agent_thought_chunk" -> update.text("messageId")?.takeIf { it.isNotEmpty() }?.let(::storedId)
    "tool_call", "tool_call_update" -> update.text("toolCallId")
    else -> null
}

private fun positional(updates: List<JSONObject>, start: Int): List<JSONObject> {
    val ids = HashMap<String, String>()
    return updates.map { update ->
        val id = update.text("messageId") ?: return@map update
        JSONObject(update.toString()).put("messageId", ids.getOrPut(id) { "$start:${ids.size}" })
    }
}

private fun Transcript.show(page: HeldPage) {
    val notices = ArrayDeque(page.notices)
    fun tell(before: Int) {
        while (notices.isNotEmpty() && notices.first().messageIndex <= before) notices.removeFirst().let { notice(it.key, it.text, observation = true) }
    }
    for (update in page.updates) {
        (update.optJSONObject("_meta")?.optJSONObject("caudra")?.opt("messageIndex") as? Int)?.let(::tell)
        apply(update)
    }
    tell(Int.MAX_VALUE)
}

private fun ended(entry: Entry?): Boolean = entry is ToolCall && (entry.status == ToolStatus.Done || entry.status == ToolStatus.Failed)

internal class ChildConversation(paged: Boolean) {
    var paged = paged
        private set
    var generation = 0
        private set
    var reading: PageRead? = null
        private set
    var changed = true
        private set
    private var live = Transcript(LIVE_PAGE)
    private var liveEntries = emptyList<Entry>()
    private val arrivals = LinkedHashSet<String>()
    private val owners = HashMap<String, String>()
    private val discarded = LinkedHashSet<String>()
    private val verdicts = HashMap<String, Boolean>()
    private val pages = TreeMap<Int, HeldPage>()
    private var savedEntries = emptyList<Entry>()
    private var savedKeys = emptySet<String>()
    private var savedIds = emptySet<String>()
    private var snapshotKnown = false
    private var snapshotId: String? = null
    private var invocationId: String? = null
    private var stableIds = true
    private var total = 0
    private var told = 0
    private var finished = false
    private var dropped = false
    private var next: Int? = null
    private var earlier = false
    private var stale = false
    private var failed = false

    val prefill get() = live.prefill
    val wait get() = live.wait

    val hasEarlier get() = paged && pages.size < MAX_PAGES && pages.firstEntry()?.value?.previous != null

    fun shown(entries: List<Entry>): ChildShown = when {
        failed -> ChildShown.Failed
        entries.isNotEmpty() -> ChildShown.Rows
        !paged -> ChildShown.Empty
        reading != null -> ChildShown.Loading
        !snapshotKnown -> ChildShown.Loading
        else -> ChildShown.Empty
    }

    private val heldEnd get() = pages.lastEntry()?.value?.end ?: 0

    private val whole get() = finished && !dropped && snapshotKnown && total >= told

    private val newerOnArrival get() = paged && stableIds && snapshotKnown && reading == null && heldEnd >= told

    fun live(update: JSONObject) {
        val id = updateId(update)
        if (id != null) {
            if (id in discarded) return
            if (arrivals.add(id) && newerOnArrival) verdicts[id] = false
            if (update.text("sessionUpdate") == "tool_call") {
                update.optJSONObject("_meta")?.optJSONObject("caudra")?.text("messageId")?.let { owners[id] = storedId(it) }
            }
        }
        live.apply(update)
        changed = changed || live.changed
    }

    fun liveEvent(params: JSONObject) {
        val event = params.optJSONObject("event") ?: return
        if (event.text("type") == "stream_reset") {
            val id = event.text("messageId")?.let(::storedId) ?: return
            discard(listOf(id) + owners.filterValues { it == id }.keys)
        }
        ChildNotice.parse(params)?.let { live.notice(it.key, it.text, observation = true) } ?: live.event(params)
        changed = changed || live.changed
    }

    private fun discard(ids: Collection<String>) {
        discarded.addAll(ids)
        arrivals.removeAll(ids.toSet())
        while (discarded.size > MAX_DISCARDED) discarded.remove(discarded.first())
    }

    fun save(notice: ChildSave) {
        val held = snapshotId
        if (notice.rewritten || held != null && notice.snapshotId != null && notice.snapshotId != held) {
            rewrite(notice.invocationId, notice.messages)
            return
        }
        val continued = invocationId != null && notice.invocationId != invocationId
        told = if (continued) notice.messages else maxOf(told, notice.messages)
        invocationId = notice.invocationId
        stale = stale || !stableIds
        failed = false
    }

    fun end() {
        if (finished) return
        stale = true
        failed = false
    }

    fun askEarlier() {
        earlier = true
        failed = false
    }

    fun retry() {
        failed = false
        if (snapshotKnown) stale = true
    }

    fun restart(told: Int = 0) = rewrite(null, told)

    private fun rewrite(invocation: String?, told: Int) {
        discard(arrivals.toList())
        arrivals.clear()
        owners.clear()
        verdicts.clear()
        live = Transcript(LIVE_PAGE)
        liveEntries = emptyList()
        pages.clear()
        savedEntries = emptyList()
        savedKeys = emptySet()
        savedIds = emptySet()
        paged = true
        generation++
        reading = null
        snapshotKnown = false
        snapshotId = null
        invocationId = invocation
        stableIds = true
        total = 0
        this.told = told
        finished = false
        dropped = false
        next = null
        earlier = false
        stale = false
        failed = false
        changed = true
    }

    fun unplaced(): List<String> {
        val asked = LinkedHashSet<String>()
        for (id in arrivals) {
            for (candidate in listOfNotNull(id, owners[id])) {
                if (candidate in discarded || verdicts.containsKey(candidate) || candidate in savedIds) continue
                if (candidate.toByteArray().size <= MAX_HAVE_ID_BYTES) asked.add(candidate)
            }
        }
        return asked.take(MAX_HAVE_IDS)
    }

    fun nextRead(fallback: String?): PageRead? {
        if (reading != null || failed || !paged) return null
        val have = if (stableIds) unplaced() else emptyList()
        val invocation = invocationId ?: fallback
        if (!snapshotKnown) return PageRead(null, null, have, invocationId = invocation)
        next?.let { return PageRead(it, snapshotId, have, invocationId = invocation) }
        val previous = pages.firstEntry()?.value?.previous
        if (earlier && previous != null && hasEarlier) {
            return PageRead(previous, snapshotId, have, earlier = true, invocationId = invocation)
        }
        if (told > heldEnd || have.isNotEmpty() || stale) return PageRead(pages.lastEntry()?.key, snapshotId, have, invocationId = invocation)
        return null
    }

    fun start(read: PageRead) {
        reading = read
        changed = true
    }

    fun readFailed() {
        reading = null
        next = null
        earlier = false
        stale = false
        failed = true
        changed = true
    }

    fun page(read: PageRead, page: ChildPage): Boolean {
        if (read.invocationId != null && page.invocationId != read.invocationId) {
            readFailed()
            return false
        }
        val held = snapshotId
        if (page.snapshotChanged || held != null && page.snapshotId != null && page.snapshotId != held) {
            rewrite(page.invocationId, page.total ?: told)
            return false
        }
        val start = page.start ?: read.position ?: page.prevCursor?.plus(PAGE_MESSAGES) ?: 0
        val end = page.end ?: page.nextCursor ?: page.total ?: start
        val updates = if (page.stableIds) page.updates else positional(page.updates, start)
        pages.entries.removeIf { (heldStart, heldPage) -> heldStart == start || heldStart < end && start < heldPage.end }
        pages[start] = HeldPage(page.prevCursor?.takeIf { it in 0 until start }, end, updates, page.notices)
        while (pages.size > MAX_PAGES) pages.pollFirstEntry()
        for (id in read.have) verdicts[id] = id in page.saved
        reading = null
        invocationId = page.invocationId
        snapshotKnown = true
        snapshotId = page.snapshotId
        stableIds = page.stableIds
        total = page.total ?: end
        told = if (page.nextCursor == null && !read.earlier) total else maxOf(told, total)
        finished = page.finished
        dropped = page.dropped
        next = page.nextCursor?.takeIf { !read.earlier && read.position != null && it > start }
        earlier = !read.earlier && earlier
        stale = false
        failed = false
        val saved = Transcript(SAVED_PAGE)
        for (heldPage in pages.values) saved.show(heldPage)
        savedEntries = saved.rows()
        savedKeys = savedEntries.mapTo(HashSet()) { it.key }
        savedIds = savedKeys.mapNotNullTo(HashSet(), ::entryId)
        changed = true
        return true
    }

    fun entries(liveOnly: Boolean): List<Entry> {
        if (live.changed) liveEntries = live.rows()
        if (!paged || liveOnly) return liveEntries.stacked().takeLast(MAX_SHOWN)
        val livePositions = liveEntries.associateBy { it.key }
        val merged = savedEntries.mapTo(ArrayList()) { saved ->
            val mine = livePositions[saved.key]
            when {
                mine is ToolCall && saved is ToolCall && !ended(saved) -> mine
                !whole && mine is Message && saved is Message && mine.text.length > saved.text.length -> mine
                else -> saved
            }
        }
        if (stableIds && !whole) {
            for (entry in liveEntries) {
                if (entry.key in savedKeys) continue
                val id = entryId(entry.key)
                if (id == null || id !in discarded && verdicts[id] == false && owners[id]?.let { verdicts[it] == true || it in savedIds } != true) merged += entry
            }
        }
        return merged.stacked().takeLast(MAX_SHOWN)
    }

    fun published() {
        changed = false
    }
}
