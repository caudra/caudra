package ai.caudra.android.computers

import ai.caudra.android.chat.SELF_NODE
import ai.caudra.android.chat.nodePrefix
import ai.caudra.android.chat.pathSegment
import ai.caudra.android.chat.text
import org.json.JSONArray
import org.json.JSONObject

private const val REMOTE = "remote"

internal enum class RunState(val wire: String, val label: String) {
    Creating("creating", "Creating"),
    Starting("starting", "Starting"),
    Running("running", "Running"),
    Paused("paused", "Paused"),
    Stopped("stopped", "Stopped"),
    Crashed("crashed", "Crashed"),
    Missing("missing", "Missing"),
    Unknown("", "Unknown"),
}

internal enum class ComputerKind(val wire: String) {
    Draft("draft"), Independent("independent"), Disposable("disposable"), Linked("linked"), Unknown("")
}

/** `boot` counts the computer's boots, which fences an action to the boot the person saw. */
internal data class Lifecycle(val kind: ComputerKind, val boot: Long, val revision: Long)

/** `lifecycle` is null on a machine whose Caudra does not tell it. */
internal data class Computer(val id: String, val name: String, val state: RunState, val lifecycle: Lifecycle?) {
    val kind get() = lifecycle?.kind ?: ComputerKind.Independent
    val up get() = state in setOf(RunState.Starting, RunState.Running, RunState.Paused)

    /** Whether it can run Caudra: one that keeps its disk through a restart. */
    val canRunCaudra get() = lifecycle != null && kind in setOf(ComputerKind.Independent, ComputerKind.Linked)

    /** Whether it has sessions to show at all. */
    val hasSessions get() = lifecycle != null && kind != ComputerKind.Draft && state != RunState.Creating
}

/** A machine that may hold computers. `id` is `SELF_NODE` for the hub. */
internal data class Machine(val id: String, val name: String, val online: Boolean = true)

private fun parseComputer(row: JSONObject): Computer = Computer(
    id = row.getString("id"),
    name = row.getString("name"),
    state = RunState.entries.firstOrNull { it.wire == row.text("state") } ?: RunState.Unknown,
    lifecycle = row.optJSONObject("lifecycle")?.let { told ->
        val kind = ComputerKind.entries.firstOrNull { it.wire == told.text("kind") } ?: ComputerKind.Unknown
        Lifecycle(kind, told.getLong("boot"), told.getLong("revision"))
    },
)

internal fun parseComputer(text: String): Computer = parseComputer(JSONObject(text))

internal fun parseComputers(text: String): List<Computer> {
    val rows = JSONArray(text)
    return List(rows.length()) { parseComputer(rows.getJSONObject(it)) }
}

/** The linked machines the hub knows, offline ones included, as their computers' kept sessions stay readable. */
internal fun parseMachines(text: String): List<Machine> {
    val rows = JSONArray(text)
    return List(rows.length()) { rows.optJSONObject(it) }.mapNotNull { row ->
        val id = row?.text("id")?.takeIf(String::isNotBlank) ?: return@mapNotNull null
        if (row.text("kind") != REMOTE || !row.isNull("revoked_at")) return@mapNotNull null
        Machine(id, row.text("label")?.takeIf(String::isNotBlank) ?: id, row.optBoolean("online"))
    }
}

internal fun computersPath(node: String = SELF_NODE): String = "${nodePrefix(node)}/computers"

/** The path of `action` on `computer`, fenced to the boot the person saw where the machine tells it. */
internal fun actionPath(node: String, computer: Computer, action: String): String {
    val fence = computer.lifecycle?.let { "?id=${pathSegment(computer.id)}&boot=${it.boot}" }.orEmpty()
    return "${computersPath(node)}/${pathSegment(computer.name)}/$action$fence"
}
