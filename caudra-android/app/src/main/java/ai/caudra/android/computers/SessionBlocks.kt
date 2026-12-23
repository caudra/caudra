package ai.caudra.android.computers

internal enum class ToolState { Running, Done, Failed }

internal sealed interface LiveBlock {
    data class Text(val text: String) : LiveBlock
    data class Tool(val id: String, val name: String, val state: ToolState) : LiveBlock
    data class Note(val text: String) : LiveBlock
}

internal enum class Speaker { User, Assistant, Summary, Reasoning }

internal sealed interface KeptBlock {
    val id: String
    val partial: Boolean

    data class Message(override val id: String, val speaker: Speaker, val text: String, override val partial: Boolean) : KeptBlock
    data class Tool(
        override val id: String, val name: String, val output: String?, val failed: Boolean, override val partial: Boolean,
    ) : KeptBlock
}

/** What a session shows while the hub's copy may hold part of the turn that also streams. `prompt` is null once the
 * copy holds it. */
internal data class JoinedTurn(val blocks: List<KeptBlock>, val prompt: String? = null, val live: List<LiveBlock> = emptyList())

/** The events as blocks to show: text joined, each tool once with how it stands. */
internal fun liveBlocks(events: List<TurnEvent>): List<LiveBlock> {
    val blocks = mutableListOf<LiveBlock>()
    val text = StringBuilder()
    fun flush() {
        if (text.isNotEmpty()) blocks += LiveBlock.Text(text.toString())
        text.clear()
    }
    for (event in events) {
        if (event is TurnEvent.Said) {
            text.append(event.text)
            continue
        }
        flush()
        when (event) {
            is TurnEvent.ToolStarted -> blocks += LiveBlock.Tool(event.id, event.name, ToolState.Running)
            is TurnEvent.ToolFinished -> {
                val block = LiveBlock.Tool(event.id, event.name, if (event.failed) ToolState.Failed else ToolState.Done)
                val at = blocks.indexOfFirst { it is LiveBlock.Tool && it.id == event.id }
                if (at == -1) blocks += block else blocks[at] = block
            }
            TurnEvent.Compacting -> blocks += LiveBlock.Note(COMPACTING)
            TurnEvent.Truncated -> blocks += LiveBlock.Note(EVENTS_CUT)
            is TurnEvent.Said -> Unit
        }
    }
    flush()
    return blocks
}

/** The items a reader sees: each one that nothing replaced, a tool's result with its call. */
internal fun keptBlocks(items: List<SessionItem>): List<KeptBlock> {
    val replaced = items.mapNotNull { it.supersedes }.toSet()
    val calls = mutableMapOf<String, Int>()
    val blocks = mutableListOf<KeptBlock>()
    for ((id, _, partial, content) in items) {
        if (id in replaced) continue
        when (content) {
            is Content.User -> blocks += KeptBlock.Message(id, Speaker.User, content.text, partial)
            is Content.Assistant ->
                blocks += KeptBlock.Message(id, if (content.summary) Speaker.Summary else Speaker.Assistant, content.text, partial)
            is Content.Reasoning -> blocks += KeptBlock.Message(id, Speaker.Reasoning, content.text, partial)
            is Content.ToolCall -> {
                calls[content.call] = blocks.size
                blocks += KeptBlock.Tool(id, content.name, null, false, partial)
            }
            is Content.ToolResult -> {
                val at = calls[content.call]
                val call = at?.let(blocks::get) as? KeptBlock.Tool
                if (call == null) blocks += KeptBlock.Tool(id, TOOL_CALL, content.text, content.failed, partial)
                else blocks[at] = call.copy(output = content.text, failed = content.failed, partial = call.partial || partial)
            }
            Content.Unknown -> Unit
        }
    }
    return blocks
}

/** `blocks` of the hub's copy with `turn` after them, without what both hold. Once `copied`, the copy holds the whole
 * turn and shows alone. */
internal fun joinTurn(blocks: List<KeptBlock>, turn: LiveTurn?, copied: Boolean): JoinedTurn {
    if (turn == null || copied) return JoinedTurn(blocks)
    val live = liveBlocks(turn.events)
    val streamed = live.filterIsInstance<LiveBlock.Text>().joinToString("") { it.text }
    val asked = blocks.indexOfLast { it is KeptBlock.Message && it.speaker == Speaker.User }
    val last = blocks.getOrNull(asked) as? KeptBlock.Message
    val held = last != null && (turn.prompt == null || last.text == turn.prompt) &&
        blocks.drop(asked + 1).all { it !is KeptBlock.Message || it.speaker != Speaker.Assistant || it.text in streamed }
    return if (held) JoinedTurn(blocks.take(asked + 1), null, live) else JoinedTurn(blocks, turn.prompt, live)
}
