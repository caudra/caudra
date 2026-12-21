package ai.caudra.android.chat

import java.net.URI
import java.net.URISyntaxException
import org.commonmark.ext.autolink.AutolinkExtension
import org.commonmark.ext.autolink.AutolinkType
import org.commonmark.ext.footnotes.FootnoteDefinition
import org.commonmark.ext.footnotes.FootnoteReference
import org.commonmark.ext.footnotes.FootnotesExtension
import org.commonmark.ext.gfm.strikethrough.Strikethrough
import org.commonmark.ext.gfm.strikethrough.StrikethroughExtension
import org.commonmark.ext.gfm.tables.TableBlock
import org.commonmark.ext.gfm.tables.TableCell
import org.commonmark.ext.gfm.tables.TableHead
import org.commonmark.ext.gfm.tables.TableRow
import org.commonmark.ext.gfm.tables.TablesExtension
import org.commonmark.ext.task.list.items.TaskListItemMarker
import org.commonmark.ext.task.list.items.TaskListItemsExtension
import org.commonmark.node.BlockQuote
import org.commonmark.node.Code
import org.commonmark.node.Emphasis
import org.commonmark.node.FencedCodeBlock
import org.commonmark.node.HardLineBreak
import org.commonmark.node.Heading
import org.commonmark.node.HtmlBlock
import org.commonmark.node.HtmlInline
import org.commonmark.node.Image
import org.commonmark.node.IndentedCodeBlock
import org.commonmark.node.Link
import org.commonmark.node.ListBlock
import org.commonmark.node.ListItem
import org.commonmark.node.Node
import org.commonmark.node.OrderedList
import org.commonmark.node.Paragraph
import org.commonmark.node.SoftLineBreak
import org.commonmark.node.StrongEmphasis
import org.commonmark.node.Text
import org.commonmark.node.ThematicBreak
import org.commonmark.parser.Parser

private const val MAX_SPANS = 512
private const val MAX_URL = 2048
private const val MAX_OPEN_BLOCKS = 24
private const val MAX_TABLE_CELLS = 2048
private const val IMAGE = "Image"
private const val LINE_BREAK = "\n"
private val TASK_STATE = Regex("""^\[([o/-])][ \t]+""")
private val PARSER: Parser = Parser.builder()
    .extensions(
        listOf(
            TablesExtension.builder().maxCells(MAX_TABLE_CELLS).build(),
            StrikethroughExtension.create(),
            AutolinkExtension.builder().linkTypes(AutolinkType.URL, AutolinkType.WWW).build(),
            TaskListItemsExtension.create(),
            FootnotesExtension.create(),
        ),
    )
    .maxOpenBlockParsers(MAX_OPEN_BLOCKS)
    .build()

internal sealed interface Block {
    data class Paragraph(val spans: List<Span>) : Block
    data class Heading(val spans: List<Span>, val level: Int = 1) : Block
    data class Code(val language: String, val text: String, val openDiagram: Boolean = false) : Block
    data class Quote(val blocks: List<Block>) : Block
    data class Items(val ordered: Boolean, val start: Int, val items: List<MarkdownItem>) : Block
    data class Table(val alignments: List<Align>, val header: List<List<Span>>, val rows: List<List<List<Span>>>) : Block
    data object Rule : Block
    data class Note(val number: Int, val blocks: List<Block>) : Block
}

internal data class MarkdownItem(val task: Task?, val blocks: List<Block>)

internal enum class Task { Open, Done, Doing, Cancelled }

internal enum class Align { Start, Center, End }

@JvmInline
internal value class Marks(private val bits: Int) {
    operator fun plus(other: Marks) = Marks(bits or other.bits)
    operator fun contains(other: Marks) = bits and other.bits == other.bits

    companion object {
        val None = Marks(0)
        val Bold = Marks(1)
        val Italic = Marks(2)
        val Strike = Marks(4)
        val Code = Marks(8)
        val Note = Marks(16)
    }
}

internal sealed interface Target {
    data class Web(val url: String) : Target
    data class Picture(val source: String) : Target
    data class Note(val number: Int) : Target
}

internal data class Span(val text: String, val marks: Marks = Marks.None, val target: Target? = null)

internal fun closeOpenBlocks(text: String): String {
    var fence = ""
    for (line in text.lineSequence()) {
        val trimmed = line.trim()
        if (fence.isNotEmpty()) {
            if (trimmed.startsWith(fence) && trimmed.all { it == fence[0] }) fence = ""
        } else if (trimmed.startsWith("```") || trimmed.startsWith("~~~") || trimmed == "$$") {
            fence = trimmed.takeWhile { it == trimmed[0] }
        }
    }
    return if (fence.isEmpty()) text else text + (if (text.endsWith('\n')) "" else "\n") + fence
}

internal fun markdownPage(text: String, pages: Int): String {
    val page = cut(text, pages * SHOWN_CHARS)
    var lines = pages * SHOWN_LINES
    for (i in page.indices) {
        if (page[i] == '\r' || page[i] == '\n' && page.getOrNull(i - 1) != '\r') {
            if (--lines == 0) return page.substring(0, i)
        }
    }
    return page
}

internal fun parseMarkdown(text: String): List<Block> {
    val root = try {
        PARSER.parse(text)
    } catch (_: IllegalArgumentException) {
        return listOf(Block.Paragraph(listOf(Span(text))))
    }
    return Converter(text.endsWith(LINE_BREAK)).document(root)
}

private fun externalUrl(value: String): Boolean {
    if (value.length > MAX_URL || value.any { it !in '!'..'~' }) return false
    val url = try {
        URI(value)
    } catch (_: URISyntaxException) {
        return false
    }
    return (url.scheme.equals("https", true) || url.scheme.equals("http", true)) &&
        url.host != null && url.rawUserInfo == null && url.rawQuery == null && url.rawFragment == null &&
        (url.port == -1 || url.port in 1..65535) && safeText(url.path) && "/remote-media/" !in url.path
}

private fun safeLabel(text: String) = text.lineSequence().all(::safeText)

private class Spans {
    val list = ArrayList<Span>()

    fun add(text: String, marks: Marks, target: Target?) {
        if (text.isEmpty()) return
        val full = list.size >= MAX_SPANS
        val styled = if (full) Marks.None else marks
        val linked = if (full) null else target
        val last = list.lastOrNull()
        if (last != null && last.marks == styled && last.target == linked) list[list.lastIndex] = last.copy(text = last.text + text)
        else list += Span(text, styled, linked)
    }

    fun unlink(from: Int) {
        for (i in from until list.size) list[i] = list[i].copy(target = null)
    }
}

private class Converter(private val endsWithBreak: Boolean) {
    private val notes = HashMap<String, FootnoteDefinition>()
    private val numbers = HashMap<String, Int>()
    private val order = ArrayList<String>()

    fun document(root: Node): List<Block> {
        collectNotes(root)
        val result = blocks(root)
        var index = 0
        while (index < order.size) {
            val note = notes[order[index++]] ?: continue
            result += Block.Note(index, blocks(note))
        }
        return result
    }

    private fun collectNotes(parent: Node) {
        var node = parent.firstChild
        while (node != null) {
            if (node is FootnoteDefinition) notes.putIfAbsent(node.label.lowercase(), node)
            if (node !is Paragraph && node !is Heading) collectNotes(node)
            node = node.next
        }
    }

    private fun blocks(parent: Node): ArrayList<Block> {
        val result = ArrayList<Block>()
        var node = parent.firstChild
        while (node != null) {
            block(node)?.let(result::add)
            node = node.next
        }
        return result
    }

    private fun block(node: Node): Block? = when (node) {
        is Paragraph -> Block.Paragraph(spans(node))
        is Heading -> Block.Heading(spans(node), node.level)
        is FencedCodeBlock -> {
            val language = node.info.orEmpty().trim().substringBefore(' ')
            val open = language == "mermaid" && node.closingFenceLength == null
            val text = if (open && endsWithBreak) node.literal else node.literal.removeSuffix(LINE_BREAK)
            Block.Code(language, text, open)
        }
        is IndentedCodeBlock -> Block.Code("", node.literal.removeSuffix(LINE_BREAK))
        is HtmlBlock -> Block.Paragraph(listOf(Span(node.literal.removeSuffix(LINE_BREAK))))
        is BlockQuote -> Block.Quote(blocks(node))
        is ListBlock -> list(node)
        is ThematicBreak -> Block.Rule
        is TableBlock -> table(node)
        else -> null
    }

    private fun list(node: ListBlock): Block {
        val items = ArrayList<MarkdownItem>()
        var child = node.firstChild
        while (child != null) {
            if (child is ListItem) items += item(child)
            child = child.next
        }
        return Block.Items(node is OrderedList, (node as? OrderedList)?.markerStartNumber ?: 1, items)
    }

    private fun item(node: ListItem): MarkdownItem {
        val task = (node.firstChild as? TaskListItemMarker)?.let { if (it.isChecked) Task.Done else Task.Open } ?: customTask(node)
        val blocks = blocks(node)
        if (task != Task.Cancelled) return MarkdownItem(task, blocks)
        return MarkdownItem(task, blocks.map { if (it is Block.Paragraph) Block.Paragraph(it.spans.map { span -> span.copy(marks = span.marks + Marks.Strike) }) else it })
    }

    private fun customTask(node: ListItem): Task? {
        val text = (node.firstChild as? Paragraph)?.firstChild as? Text ?: return null
        val match = TASK_STATE.find(text.literal) ?: return null
        text.literal = text.literal.substring(match.range.last + 1)
        return if (match.groupValues[1] == "-") Task.Cancelled else Task.Doing
    }

    private fun table(node: TableBlock): Block {
        val rows = ArrayList<List<List<Span>>>()
        var alignments = emptyList<Align>()
        var header = emptyList<List<Span>>()
        var section = node.firstChild
        while (section != null) {
            var row = section.firstChild
            while (row != null) {
                if (row is TableRow) {
                    val cells = ArrayList<List<Span>>()
                    val aligns = ArrayList<Align>()
                    var cell = row.firstChild
                    while (cell != null) {
                        if (cell is TableCell) {
                            cells += spans(cell)
                            aligns += when (cell.alignment) {
                                TableCell.Alignment.CENTER -> Align.Center
                                TableCell.Alignment.RIGHT -> Align.End
                                else -> Align.Start
                            }
                        }
                        cell = cell.next
                    }
                    if (section is TableHead && header.isEmpty()) {
                        header = cells
                        alignments = aligns
                    } else rows += cells
                }
                row = row.next
            }
            section = section.next
        }
        val columns = header.size
        return Block.Table(alignments, header, rows.map { row -> List(columns) { row.getOrElse(it) { emptyList() } } })
    }

    private fun spans(parent: Node): List<Span> {
        val out = Spans()
        children(parent, Marks.None, null, out)
        return out.list
    }

    private fun children(parent: Node, marks: Marks, target: Target?, out: Spans) {
        var node = parent.firstChild
        while (node != null) {
            inline(node, marks, target, out)
            node = node.next
        }
    }

    private fun inline(node: Node, marks: Marks, target: Target?, out: Spans) {
        when (node) {
            is Text -> out.add(node.literal, marks, target)
            is Code -> out.add(node.literal, marks + Marks.Code, target)
            is HtmlInline -> out.add(node.literal, marks, target)
            is SoftLineBreak, is HardLineBreak -> out.add(LINE_BREAK, marks, target)
            is Emphasis -> children(node, marks + Marks.Italic, target, out)
            is StrongEmphasis -> children(node, marks + Marks.Bold, target, out)
            is Strikethrough -> children(node, marks + Marks.Strike, target, out)
            is Link -> {
                val start = out.list.size
                val web = if (target == null && externalUrl(node.destination)) Target.Web(node.destination) else null
                children(node, marks, target ?: web, out)
                if (web != null && !out.list.subList(start, out.list.size).all { safeLabel(it.text) }) out.unlink(start)
            }
            is Image -> image(node, marks, target, out)
            is FootnoteReference -> {
                val index = number(node.label)
                out.add("[$index]", marks + Marks.Note, Target.Note(index))
            }
            else -> children(node, marks, target, out)
        }
    }

    private fun image(node: Image, marks: Marks, target: Target?, out: Spans) {
        val alt = StringBuilder().also { altText(node, it) }.toString()
        val label = if (alt.isBlank()) IMAGE else "$IMAGE: $alt"
        val own = when {
            !safeLabel(alt) -> null
            externalUrl(node.destination) -> Target.Web(node.destination)
            else -> localImageSource(node.destination)?.let(Target::Picture)
        }
        when {
            target != null -> out.add(label, marks, target)
            own != null -> out.add(label, marks, own)
            else -> out.add(alt, marks, null)
        }
    }

    private fun altText(parent: Node, out: StringBuilder) {
        var node = parent.firstChild
        while (node != null) {
            when (node) {
                is Text -> out.append(node.literal)
                is Code -> out.append(node.literal)
                is SoftLineBreak, is HardLineBreak -> out.append(' ')
                else -> altText(node, out)
            }
            node = node.next
        }
    }

    private fun number(label: String): Int {
        val key = label.lowercase()
        return numbers.getOrPut(key) {
            order += key
            order.size
        }
    }
}
