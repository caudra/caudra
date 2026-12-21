package ai.caudra.android.chat

import ai.caudra.android.network.Session

private const val SHELL_TOOL = "shell"
private const val SHELL_KIND = "execute"
private const val NESTED_SEPARATOR = ':'
private const val DRAFTING_STAGE = "drafting"
private const val APPROVAL_STAGE = "awaitingApproval"
private const val CANCELLED = "cancelled"

internal data class RunningShell(val callId: String, val command: String, val agent: ChildRef?, val background: Boolean, val call: ToolCall?)

internal data class RunningWork(val agents: List<Child>, val shells: List<RunningShell>, val unnamed: Int = 0) {
    val count get() = agents.size + shells.size + unnamed
}

internal fun runningWork(state: ChatState, session: Session?, children: List<Child>): RunningWork {
    val root = state.sessionId
    if (state.phase != Phase.Ready || root == null || state.source != null) return RunningWork(emptyList(), emptyList())
    val owned = children.filter { it.sessionId == childSession(root, it.id) }
    val agents = owned.filter { it.state == ChildState.Working }
    val told = session?.takeIf { it.id == root }?.shells
    if (told == null) return RunningWork(agents, live(state, agents))
    if (told.count == 0) return RunningWork(agents, emptyList())
    val named = told.rows.mapNotNull { said ->
        val child = said.subagent?.let { id -> owned.singleOrNull { it.id == id } ?: return@mapNotNull null }
        val call = find(child?.entries ?: state.entries, said.callId)
        val background = said.task != null
        val ended = call?.status == ToolStatus.Done || call?.status == ToolStatus.Failed || child != null && child.state != ChildState.Working
        if (!background && ended) return@mapNotNull null
        RunningShell(said.callId, command(call), child?.ref, background, call)
    }.distinctBy { it.agent to it.callId }
    val unnamed = told.count - told.rows.size
    if (unnamed <= 0) return RunningWork(agents, named)
    val seen = named.mapTo(HashSet()) { it.agent to it.callId }
    val extra = live(state, agents).filter { (it.agent to it.callId) !in seen }.take(unnamed)
    return RunningWork(agents, named + extra, unnamed - extra.size)
}

private fun live(state: ChatState, agents: List<Child>): List<RunningShell> {
    val main = if (state.running) running(state.entries, null) else emptyList()
    return (main + agents.flatMap { running(it.entries, it.ref) }).distinctBy { it.agent to it.callId }
}

private fun running(entries: List<Entry>, agent: ChildRef?): List<RunningShell> = entries.asSequence().filterIsInstance<ToolCall>()
    .filter { it.status == ToolStatus.Running && it.stage != DRAFTING_STAGE && it.stage != APPROVAL_STAGE }
    .flatMap { call ->
        val id = call.key.removePrefix(TOOL_KEY_PREFIX)
        if (call.shell) listOf(RunningShell(id, command(call), agent, false, call))
        else nestedShells(id, call.body).map { (callId, nested) ->
            val shown = nested.asCall(callId)
            RunningShell(callId, command(shown), agent, false, shown)
        }
    }.toList()

private fun ToolBody?.nestedCalls(): List<NestedCall>? = when (this) {
    is ToolBody.Calls -> calls
    is ToolBody.Snippet -> calls
    else -> null
}

private fun nestedShells(id: String, body: ToolBody?, depth: Int = 0): List<Pair<String, NestedCall>> {
    if (depth >= MAX_DEPTH) return emptyList()
    return body.nestedCalls().orEmpty().filter { it.tone == ToolTone.Running }.flatMap { nested ->
        val callId = "$id$NESTED_SEPARATOR${nested.index}"
        if (nested.isShell) listOf(callId to nested) else nestedShells(callId, nested.body, depth + 1)
    }
}

private val NestedCall.isShell get() = name == SHELL_TOOL || body is ToolBody.Shell

private fun find(entries: List<Entry>, callId: String): ToolCall? {
    val path = ArrayDeque<Int>()
    var id = callId
    while (true) {
        val key = TOOL_KEY_PREFIX + id
        val call = entries.asReversed().firstOrNull { it.key == key }
        if (call != null) return (call as? ToolCall)?.let { descend(it, path, callId) }
        if (path.size >= MAX_DEPTH || NESTED_SEPARATOR !in id) return null
        path.addFirst(id.substringAfterLast(NESTED_SEPARATOR).toIntOrNull() ?: return null)
        id = id.substringBeforeLast(NESTED_SEPARATOR)
    }
}

private fun descend(call: ToolCall, path: List<Int>, callId: String): ToolCall? {
    if (path.isEmpty()) return call.takeIf { it.shell }
    var body = call.body
    var nested: NestedCall? = null
    for (index in path) {
        nested = body.nestedCalls()?.firstOrNull { it.index == index } ?: return null
        body = nested.body
    }
    return nested?.takeIf { it.isShell }?.asCall(callId)
}

private fun NestedCall.asCall(callId: String) = ToolCall(
    key = TOOL_KEY_PREFIX + callId,
    title = summary.ifBlank { toolName(name) },
    kind = SHELL_KIND,
    status = when (tone) {
        ToolTone.Running -> ToolStatus.Running
        ToolTone.Done, ToolTone.Warning -> ToolStatus.Done
        ToolTone.Failed, ToolTone.Cancelled -> ToolStatus.Failed
        ToolTone.Queued, ToolTone.Drafting, ToolTone.Approval -> ToolStatus.Pending
    },
    tool = name.ifBlank { null },
    stage = when (tone) {
        ToolTone.Drafting -> DRAFTING_STAGE
        ToolTone.Approval -> APPROVAL_STAGE
        else -> null
    },
    outcome = CANCELLED.takeIf { tone == ToolTone.Cancelled },
    annotation = annotation,
    durationMs = durationMs,
    script = script,
    scriptPreview = scriptPreview,
    body = body,
)

private fun command(call: ToolCall?): String = call?.summary()?.target?.takeIf(String::isNotBlank) ?: toolName(SHELL_TOOL)
