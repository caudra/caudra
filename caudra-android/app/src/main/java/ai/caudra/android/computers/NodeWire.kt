package ai.caudra.android.computers

import ai.caudra.android.chat.objects
import ai.caudra.android.chat.strings
import ai.caudra.android.chat.text
import org.json.JSONArray
import org.json.JSONObject

private const val HEX = 16
private const val HEX_DIGITS = 2

internal enum class NodePhase(val wire: String) {
    Disabled("disabled"), Unconfirmed("unconfirmed"), Registered("registered"), Disconnected("disconnected"),
    Expired("expired"), Connected("connected"), Unknown("")
}

/** The SHA-256 of a build's archive, as the hub writes it: 32 numbers. */
internal data class Digest(val bytes: List<Int>) {
    val text get() = bytes.joinToString("") { it.toString(HEX).padStart(HEX_DIGITS, '0') }
    val json get() = JSONArray(bytes)
}

/** How Caudra stands in a computer. `boot` is known only while it is connected. `repair` tells that its last restart was
 * never confirmed. */
internal data class NodeStatus(
    val phase: NodePhase, val hub: String, val enrollment: Long? = null, val boot: Long? = null,
    val archive: Digest? = null, val repair: Boolean = false,
)

internal data class Progress(val done: Long, val total: Long?, val rate: Double?, val secondsLeft: Double?)

internal sealed interface Download {
    data object Idle : Download
    data class Running(val progress: Progress) : Download
    data class Failed(val error: String) : Download
}

/** The builds of Caudra for Linux on a machine, newest first. */
internal data class NodeBuilds(
    val version: String, val revision: String, val archives: List<Digest>, val url: String, val download: Download,
)

internal data class Amounts(val tokens: Long, val costMicros: Long)

/** A model the hub can allow. `maximum` is the most one request may use at `outputCap`. */
internal data class ModelChoice(val key: ModelKey, val outputCap: Long, val maximum: Amounts)
internal data class ModelKey(val model: String, val account: String)
internal data class ModelSelection(val key: ModelKey, val outputCap: Long)
internal data class Quota(val maximum: Amounts, val attempts: Long, val concurrent: Long)

/** Who may start a turn. */
internal enum class Initiation(val wire: String) { Guest("guest"), Hub("hub") }

/** Where a transcript is kept. */
internal enum class Retention(val wire: String) { Hub("hub"), GuestOnly("guest_only") }

internal data class ModelAccess(
    val initiation: Initiation, val retention: Retention, val models: List<ModelSelection>, val daily: Quota, val parent: Quota,
) {
    val json: JSONObject get() = JSONObject().put("initiation", initiation.wire).put("retention", retention.wire)
        .put("models", JSONArray(models.map { JSONObject().put("model", it.key.model).put("account", it.key.account).put("output_cap", it.outputCap) }))
        .put("daily", daily.json).put("parent", parent.json)
}

private val Quota.json get() = JSONObject()
    .put("maximum", JSONObject().put("tokens", maximum.tokens).put("cost_micros", maximum.costMicros))
    .put("attempts", attempts).put("concurrent", concurrent)

/** `review` goes back to the hub unread, so it can tell whether anything changed since. */
internal data class Funding(
    val review: JSONObject, val access: ModelAccess?, val defaultInitiation: Initiation, val defaultRetention: Retention,
)

internal fun JSONObject.long(name: String): Long? = (opt(name) as? Number)?.toLong()
private fun JSONObject.double(name: String): Double? = (opt(name) as? Number)?.toDouble()

private fun digest(numbers: JSONArray) = Digest(List(numbers.length(), numbers::getInt))

/** The kept value of a choice this app does not know is the stricter one, which the person sees before saving. */
private fun initiation(value: String?) = Initiation.entries.firstOrNull { it.wire == value } ?: Initiation.Hub
private fun retention(value: String?) = Retention.entries.firstOrNull { it.wire == value } ?: Retention.GuestOnly

private fun amounts(row: JSONObject) = Amounts(row.getLong("tokens"), row.getLong("cost_micros"))
private fun quota(row: JSONObject) = Quota(amounts(row.getJSONObject("maximum")), row.getLong("attempts"), row.getLong("concurrent"))
private fun modelKey(row: JSONObject) = ModelKey(row.getString("model"), row.getString("account"))

internal fun parseStatus(text: String): NodeStatus {
    val row = JSONObject(text)
    val phase = NodePhase.entries.firstOrNull { it.wire == row.text("state") } ?: NodePhase.Unknown
    val enrolled = phase != NodePhase.Disabled && phase != NodePhase.Unknown
    return NodeStatus(
        phase, row.getString("hub"),
        enrollment = if (enrolled) row.getLong("enrollment") else row.long("enrollment"),
        boot = if (phase == NodePhase.Connected) row.getLong("boot") else null,
        archive = row.optJSONArray("archive_sha256")?.let(::digest),
        repair = row.optBoolean("repair"),
    )
}

internal fun parseBuilds(text: String): NodeBuilds {
    val view = JSONObject(text).getJSONObject("view")
    val archives = view.getJSONArray("archives")
    val download = view.optJSONObject("download")
    return NodeBuilds(
        view.getString("version"), view.getString("revision"), List(archives.length()) { digest(archives.getJSONArray(it)) },
        view.getString("url"),
        when (download?.text("state")) {
            "downloading" -> Download.Running(progress(download.optJSONObject("progress") ?: JSONObject()))
            "failed" -> Download.Failed(download.text("error").orEmpty())
            else -> Download.Idle
        },
    )
}

private fun progress(row: JSONObject) =
    Progress(row.long("done_bytes") ?: 0, row.long("total_bytes"), row.double("bytes_per_second"), row.double("seconds_left"))

internal fun parseChoices(text: String): List<ModelChoice> = JSONObject(text).also { it.getJSONArray("choices") }.objects("choices")
    .map { ModelChoice(modelKey(it), it.getLong("output_cap"), amounts(it.getJSONObject("maximum"))) }

internal fun parseServers(text: String): List<String> = JSONObject(text).strings("names")

internal fun parseFunding(text: String): Funding {
    val view = JSONObject(text).getJSONObject("view")
    val access = view.optJSONObject("access")?.let { row ->
        ModelAccess(
            initiation(row.text("initiation")), retention(row.text("retention")),
            row.objects("models").map { ModelSelection(modelKey(it), it.getLong("output_cap")) },
            quota(row.getJSONObject("daily")), quota(row.getJSONObject("parent")),
        )
    }
    return Funding(view.getJSONObject("review"), access, initiation(view.text("default_initiation")), retention(view.text("default_retention")))
}
