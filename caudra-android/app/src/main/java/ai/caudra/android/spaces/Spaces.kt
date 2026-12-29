package ai.caudra.android.spaces

import ai.caudra.android.chat.objects
import ai.caudra.android.chat.strings
import ai.caudra.android.chat.text
import ai.caudra.android.network.Server
import ai.caudra.android.network.ServerClient
import ai.caudra.android.network.ServerError
import ai.caudra.android.review.Load
import ai.caudra.android.review.load
import ai.caudra.android.review.value
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.compositionLocalOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import java.io.IOException
import java.util.Locale
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import org.json.JSONObject

private const val PATH = "/api/spaces"
/** The space of everything that was put in no other. */
private const val GENERAL = "spc_00000000000000000000000002"
private const val STALE = 412
private const val UNCONFIRMED = "Could not confirm the change. Refresh the spaces before you try again."
private const val NOT_DOLLARS = "Write the dollars as a number, such as 20 or 7.50."
private const val NOT_TOKENS = "Write the tokens as a whole number, such as 5,000,000."

internal enum class Period(val now: String, val each: String) { DAY("today", "a day"), WEEK("this week", "a week"), MONTH("this month", "a month") }

internal data class Budget(val usd: Double?, val tokens: Long?)

/** What a space and those inside it spent in the period of its budget, or this month without one. */
internal data class Spent(val usd: Double, val tokens: Long, val per: Period)

/** `writes` says that agents there can also change files on the hub's machine. */
internal data class Space(
    val id: String, val parent: String?, val name: String, val path: String, val depth: Int, val limits: JSONObject, val paused: Boolean, val spent: Spent,
    val writes: Boolean,
) {
    val budget = limits.optJSONObject("budget")?.run { Budget((opt("usd") as? Number)?.toDouble(), (opt("tokens") as? Number)?.toLong()) }
}

internal data class SpaceTree(val revision: Long, val used: Boolean, val spaces: List<Space>) {
    operator fun get(id: String?): Space? = spaces.find { it.id == id }

    /** The name of the space a session is in, null for General and while nobody decided its space. */
    fun nameOf(id: String?): String? = get(id)?.takeIf { it.id != GENERAL }?.name

    /** The space whose pause holds `space`: itself, or the innermost one around it. */
    fun pausedBy(space: Space): Space? = generateSequence(space) { get(it.parent) }.firstOrNull(Space::paused)

    /** Whether there is work to pause in `space`. The outermost one only holds limits, and the hub refuses to pause it. */
    fun canPause(space: Space): Boolean = space.parent != null && pausedBy(space) == null
}

/** One thing a space blocks, and the `body` that allows it there. `reads` is true for commands that only read. */
internal data class SpaceBlock(val space: String, val item: String, val body: String, val shell: Boolean = false, val reads: Boolean = false) {
    /** What the card offers to allow, the least first. A command that only reads does not need all of the shell. */
    val offers get() =
        if (shell && reads) listOf(copy(item = "read-only commands", body = """{"read_only_commands":true}""", shell = false), this) else listOf(this)
}

/** The answer to a change or to its preview. `change` is null while nothing changed, and `removed` are the entries that go. */
internal data class Written(val revision: Long, val change: Long?, val removed: List<String>)

/** The spaces of the open hub, null while nobody uses spaces there. */
internal val LocalSpaces = compositionLocalOf<SpaceTree?> { null }

private fun JSONObject.space(): Space {
    val spent = getJSONObject("spent")
    return Space(getString("id"), text("parent"), getString("name"), getString("path"), getInt("depth"), getJSONObject("limits"), getBoolean("paused"),
        Spent(spent.getDouble("usd"), spent.getLong("tokens"), Period.valueOf(spent.getString("per").uppercase(Locale.ROOT))), optBoolean("writes"))
}

internal fun parseSpaces(text: String): SpaceTree =
    JSONObject(text).run { SpaceTree(getLong("revision"), getBoolean("used"), objects("spaces").map { it.space() }) }

/** What a refusal offers to allow. That is only what a space blocks, not a limit of a task, a pause or a spent budget. */
internal fun spaceBlock(refusal: JSONObject?): SpaceBlock? {
    val space = refusal?.optJSONObject("by")?.optJSONObject("space")?.text("id") ?: return null
    return when (refusal.text("refusal")) {
        "blocked" -> refusal.text("item")?.let { item ->
            val part = refusal.opt("part")
            SpaceBlock(space, item, JSONObject().put("part", part).put("item", item).toString(),
                shell = part == "tool" && item == "shell", reads = refusal.optBoolean("reads"))
        }
        "blocked_call" -> refusal.optJSONObject("call")?.let {
            SpaceBlock(space, "${it.text("tool")} ${it.text("scope")}", JSONObject().put("call", it).toString())
        }
        else -> null
    }
}

private fun cents(usd: Double) = String.format(Locale.US, "$%,.2f", usd)
private fun dollars(usd: Double) = cents(usd).removeSuffix(".00")
internal fun count(tokens: Long) = String.format(Locale.US, "%,d", tokens)

/** What `space` spent of its budget, or this month without one: in dollars or, if that is zero, in tokens. */
internal fun spendText(space: Space): String {
    val (usd, tokens, per) = space.spent
    val amounts = listOfNotNull(
        space.budget?.usd?.let { "${cents(usd)} of ${dollars(it)}" },
        space.budget?.tokens?.let { "${count(tokens)} of ${count(it)} tokens" },
    )
    val spent = if (usd > 0 || tokens == 0L) cents(usd) else "${count(tokens)} tokens"
    return "${amounts.ifEmpty { listOf(spent) }.joinToString()} ${per.now}"
}

internal fun pauseText(tree: SpaceTree, space: Space): String? =
    tree.pausedBy(space)?.let { if (it.id == space.id) "Paused" else "Paused by ${it.name}" }

/** `usd` as its field starts with it, exact and without the dollar sign. */
internal fun plainDollars(usd: Double): String = usd.toBigDecimal().stripTrailingZeros().toPlainString()
internal fun dollarsIn(text: String): Double? = text.trim().toDoubleOrNull()?.takeIf(Double::isFinite)
internal fun tokensIn(text: String): Long? = text.filterNot { it == ',' || it.isWhitespace() }.toLongOrNull()

/** What the amounts in the raise dialog are typed for. They are forgotten once it changes, because $100 a month is not $100 a day. */
internal fun typedFor(space: Space): Pair<Budget?, Period> = space.budget to space.spent.per

/** Whether a raise may put `new` in the place of `now`. An amount the budget does not have stays out of it. */
private fun <T : Comparable<T>> fits(now: T?, spent: T, new: T?) = if (now == null) new == null else new != null && new >= now && new > spent

/** Why `new` does not fit, for its field. An amount nobody changed shows nothing there, even when it is spent. */
private fun <T : Comparable<T>> raiseProblem(now: T, spent: T, new: T?, unread: String, shown: (T) -> String): String? = when {
    new == null -> unread
    new == now || fits(now, spent, new) -> null
    spent < now -> "This is less than the budget now."
    else -> "Write more than the ${shown(spent)} that were spent."
}

internal fun dollarsProblem(space: Space, new: Double?): String? =
    space.budget?.usd?.let { raiseProblem(it, space.spent.usd, new, NOT_DOLLARS, ::cents) }

internal fun tokensProblem(space: Space, new: Long?): String? =
    space.budget?.tokens?.let { now -> raiseProblem(now, space.spent.tokens, new, NOT_TOKENS) { "${count(it)} tokens" } }

/** The limits of `space` with `raised` as the amounts of its budget, null while that does not raise them above what was spent. */
internal fun raisedLimits(space: Space, raised: Budget): JSONObject? {
    val budget = space.budget
    if (budget == null || raised == budget) return null
    if (!fits(budget.usd, space.spent.usd, raised.usd) || !fits(budget.tokens, space.spent.tokens, raised.tokens)) return null
    return JSONObject(space.limits.toString()).apply { getJSONObject("budget").putOpt("usd", raised.usd).putOpt("tokens", raised.tokens) }
}

internal class SpacesApi(private val client: ServerClient, private val server: Server) {
    suspend fun tree(): SpaceTree = withContext(Dispatchers.Default) { parseSpaces(client.request(server, "GET", PATH)) }

    suspend fun allow(block: SpaceBlock, revision: Long, preview: Boolean = false): Written =
        write("POST", "${block.space}/allow${if (preview) "?preview=true" else ""}", JSONObject(block.body), revision)

    suspend fun pause(space: String, paused: Boolean, revision: Long): Written =
        write("PATCH", space, JSONObject().put("paused", paused), revision)

    /** Replaces all limits of `space`. */
    suspend fun limit(space: String, limits: JSONObject, revision: Long): Written =
        write("PATCH", space, JSONObject().put("limits", limits), revision)

    private suspend fun write(method: String, path: String, body: JSONObject, revision: Long): Written = withContext(Dispatchers.Default) {
        JSONObject(client.request(server, method, "$PATH/$path", body, ifMatch = revision))
            .run { Written(getLong("revision"), (opt("change") as? Number)?.toLong(), strings("removed")) }
    }
}

/** The spaces of a hub as last read. */
internal class SpacesModel(private val api: SpacesApi, private val revisions: StateFlow<Long?>) {
    private val turn = Mutex()
    var tree by mutableStateOf<SpaceTree?>(null)
        private set
    /** Why the last read failed, while it did. */
    var problem by mutableStateOf<String?>(null)
        private set
    var reading by mutableStateOf(false)
        private set

    /** Reads the spaces whenever the hub tells a revision. A hub whose last space went while the phone was away tells none,
     * so spaces that were used are also read again when a stream opens. */
    suspend fun watch() = revisions.collectLatest { revision ->
        if (revision != null && (revision > 0 || tree?.used == true)) read()
    }

    /** Reads the spaces, and keeps the last ones when that fails. */
    suspend fun read() = turn.withLock {
        reading = true
        try {
            val read = load(api::tree)
            tree = read.value ?: tree
            problem = (read as? Load.Failed)?.message
        } finally {
            reading = false
        }
    }

    /** What allowing `block` would change in the spaces as they are now. */
    suspend fun preview(block: SpaceBlock): Written {
        read()
        return api.allow(block, tree!!.revision, preview = true)
    }

    /** Makes one change and reads the spaces again, also when they changed first. A change whose answer got lost is not sent again. */
    suspend fun change(write: suspend SpacesApi.() -> Written): Written {
        val written = try {
            api.write()
        } catch (refused: ServerError) {
            if (refused.status == STALE) read()
            throw refused
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: Exception) {
            throw IOException(UNCONFIRMED)
        }
        read()
        return written
    }
}

/** Follows the spaces of `server` for `content`, and asks when a card there wants one to allow something. */
@Composable
internal fun WithSpaces(client: ServerClient, server: Server, content: @Composable (SpacesModel) -> Unit) {
    val spaces = remember(server) { SpacesModel(SpacesApi(client, server), client.spacesRevision(server)) }
    var asking by remember(server) { mutableStateOf<Pair<Space, SpaceBlock>?>(null) }
    LaunchedEffect(spaces) { spaces.watch() }
    CompositionLocalProvider(
        LocalSpaces provides spaces.tree?.takeIf(SpaceTree::used),
        LocalAllowInSpace provides { space, block -> asking = space to block },
    ) { content(spaces) }
    asking?.let { (space, block) -> AllowDialog(spaces, space, block) { asking = null } }
}
