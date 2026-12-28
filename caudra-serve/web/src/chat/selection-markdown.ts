import {
  ASSISTANT_HEADING,
  ERROR_HEADING,
  METADATA_SEPARATOR,
  NOTICE_HEADING,
  NOTICES_HEADING,
  STATUS_LABELS,
  USER_HEADING,
  WORK_HEADING,
  closeOpenBlocks,
  codeSpan,
  fenced,
  sectionsMarkdown,
  sourceOffset,
  thinkingHeading,
  toolHeading,
  viewLabel,
  type Section,
} from "@/chat/copy-markdown"
import { SOURCE_ATOMIC, SOURCE_END, SOURCE_START, SOURCE_TABLE } from "@/chat/source-spans"
import type { Execution } from "@/chat/types"

/** Marks the element agent Markdown draws in, whose source `holdMarkdownSource` keeps. */
export const MARKDOWN_SOURCE = "data-markdown-source"
/** Marks the conversation whose rows a copy turns into Markdown. */
export const MESSAGE_LIST = "data-message-list"
/** Marks what a copy leaves out, such as a row's controls. */
export const COPY_SKIP = "data-copy-skip"
/** Holds the Markdown a copy takes in place of an element's text. */
export const COPY_MARKDOWN = "data-copy-markdown"
/** Marks one line of a code block, which draws its lines as boxes rather than line breaks. */
export const COPY_LINE = "data-copy-line"
/** The title a thought's reasoning opens with. */
export const THOUGHT_TITLE = "data-thought-title"

const ROW = "[data-row-key]"
const CALL = "section.tool, section.delegation"
/** A notice, or the card that stands for one when a space ended the turn. */
const NOTICE = ".chat-notice, [data-ended]"
const STAMPED = `[${SOURCE_START}]`
const HEADER = "tool-header"
/** Where the browser's own copy of the selected text is the one to keep. */
const NATIVE_COPY = "pre, input, textarea, [contenteditable], .cm-editor, .xterm"
const TYPING = "input, textarea, [contenteditable]"
const SKIPPED = `button:not([aria-expanded]), svg, [aria-hidden="true"], [hidden], .sr-only, [role="menu"], [${COPY_SKIP}], input, textarea, select, style, script`
const BLOCKS = new Set([
  "ARTICLE", "ASIDE", "BLOCKQUOTE", "DD", "DETAILS", "DIV", "DL", "DT", "FIGCAPTION", "FIGURE", "FOOTER", "H1", "H2", "H3", "H4", "H5", "H6",
  "HEADER", "HR", "LI", "NAV", "OL", "P", "SECTION", "SUMMARY", "TABLE", "TR", "UL",
])
const LISTS = new Set(["OL", "UL"])
const SPACED_LAYOUTS = new Set(["flex", "inline-flex", "grid", "inline-grid"])
const LIST_INDENT = "  "
const ITEM_MARKER = "- "
const LEADING_DOT = /^·\s*/
const CALL_HEADING = "Tool"
const OTHER_HEADINGS: Readonly<Record<string, string>> = {
  ask: "Ask",
  compaction: "Compaction",
  decision: "Decisions",
  "deferred-event": "Event",
  usage: "Usage",
}

const sources = new WeakMap<Element, string>()

/** Keeps `source` as the Markdown `host` draws, for a copy to slice. */
export function holdMarkdownSource(host: Element, source: string) {
  sources.set(host, source)
}

function isElement(node: Node): node is Element {
  return node.nodeType === Node.ELEMENT_NODE
}

function offsetOf(element: Element, name: string): number {
  return Number(element.getAttribute(name))
}

/** The text `range` covers in a text node. */
function clamped(node: Text, range: Range): string {
  const start = node === range.startContainer ? range.startOffset : 0
  const end = node === range.endContainer ? range.endOffset : node.data.length
  return node.data.slice(start, end)
}

/** The stamped element nearest above `element` inside `host`, or null for `host` itself. */
function stampedAbove(element: Element | null, host: Element): Element | null {
  const stamped = element?.closest(STAMPED) ?? null
  return stamped !== null && stamped !== host && host.contains(stamped) ? stamped : null
}

function outermostAtomic(element: Element | null, host: Element): Element | null {
  let atomic: Element | null = null
  for (let at = element; at !== null && at !== host; at = at.parentElement) {
    if (at.hasAttribute(SOURCE_ATOMIC)) atomic = at
  }
  return atomic
}

/** Where in `source`, the Markdown `host` draws, the point `node`, `offset`
 * falls. A point inside a construct that copies whole, such as a code block,
 * stands for its start or end. Anywhere else the text between
 * the elements around the point is matched against the source between them. */
function sourcePoint(host: Element, source: string, node: Node, offset: number, edge: "start" | "end"): number {
  if (!host.contains(node)) return edge === "start" ? 0 : source.length
  const scope = stampedAbove(isElement(node) ? node : node.parentElement, host)
  const atomic = outermostAtomic(scope, host)
  if (atomic !== null) return offsetOf(atomic, edge === "start" ? SOURCE_START : SOURCE_END)
  const point = document.createRange()
  point.setStart(node, offset)
  let before: Element | null = null
  let after: Element | null = null
  for (const element of (scope ?? host).querySelectorAll(STAMPED)) {
    if (stampedAbove(element.parentElement, host) !== scope) continue
    if (point.comparePoint(element, 0) < 0) before = element
    else {
      after = element
      break
    }
  }
  const from = before ? offsetOf(before, SOURCE_END) : scope ? offsetOf(scope, SOURCE_START) : 0
  const to = after ? offsetOf(after, SOURCE_START) : scope ? offsetOf(scope, SOURCE_END) : source.length
  const segment = document.createRange()
  if (before) segment.setStartAfter(before)
  else segment.setStart(scope ?? host, 0)
  if (after) segment.setEndBefore(after)
  else segment.setEnd(scope ?? host, (scope ?? host).childNodes.length)
  const rendered = segment.toString()
  segment.setEnd(node, offset)
  return from + sourceOffset(source.slice(from, to), rendered, segment.toString().length)
}

function tableAt(host: Element, node: Node): Element | null {
  if (!host.contains(node)) return null
  return (isElement(node) ? node : node.parentElement)?.closest(`[${SOURCE_TABLE}]`) ?? null
}

function tableSlice(table: Element, source: string, range: Range): string {
  const rows: string[] = []
  let complete = true
  let allCells = true
  for (const row of table.querySelectorAll("tr")) {
    if (!complete && !range.intersectsNode(row)) continue
    const cells: string[] = []
    for (const cell of row.children) {
      const covered = range.intersectsNode(cell)
      if (!covered) allCells = false
      const walker = document.createTreeWalker(cell, NodeFilter.SHOW_TEXT)
      let text = ""
      let empty = true
      for (let node = walker.nextNode(); node; node = walker.nextNode()) {
        if (!node.textContent || node.parentElement?.closest(SKIPPED)) continue
        empty = false
        const selected = range.intersectsNode(node) ? clamped(node as Text, range) : ""
        if (selected !== node.textContent) complete = false
        text += selected
      }
      if (covered && (empty || text !== "")) cells.push(text)
    }
    if (cells.length > 0) rows.push(cells.join("\t"))
  }
  const text = rows.join("\n")
  if (complete && (allCells || text.trim() !== "")) return source.slice(offsetOf(table, SOURCE_START), offsetOf(table, SOURCE_END))
  return text
}

/** The Markdown source of the part of `host` that `range` covers. */
function markdownSlice(host: Element, source: string, range: Range): string {
  const first = tableAt(host, range.startContainer)
  const last = tableAt(host, range.endContainer)
  if (first && first === last) return tableSlice(first, source, range)
  const start = first ? offsetOf(first, SOURCE_END) : sourcePoint(host, source, range.startContainer, range.startOffset, "start")
  const end = last ? offsetOf(last, SOURCE_START) : sourcePoint(host, source, range.endContainer, range.endOffset, "end")
  const middle = closeOpenBlocks(source.slice(start, end))
  return (first ? tableSlice(first, source, range) : "") + middle + (last ? tableSlice(last, source, range) : "")
}

/** Text a walk writes, with the line breaks and spaces its elements ask for. */
class Writer {
  private out = ""
  private breaks = 0
  private spaced = false
  private prefix = ""
  private lines = 0

  write(text: string) {
    if (text === "") return
    if (this.out !== "" && this.breaks > 0) {
      const present = /\n*$/.exec(this.out)![0].length
      this.out = this.out.replace(/[ \t]+$/, "") + "\n".repeat(Math.max(0, this.breaks - present))
    } else if (this.spaced && this.out !== "" && !/\s$/.test(this.out) && !/^\s/.test(text)) this.out += " "
    this.out += this.prefix + text
    this.breaks = 0
    this.spaced = false
    this.prefix = ""
  }

  lineBreak(count = 1) {
    this.breaks = Math.max(this.breaks, count)
  }

  space() {
    this.spaced = true
  }

  item(prefix: string) {
    this.lineBreak()
    this.prefix = prefix
  }

  block(text: string) {
    this.lineBreak(2)
    this.write(text)
    this.lineBreak(2)
  }

  /** Starts a line of preformatted text, empty or not. */
  line() {
    if (this.lines++ > 0) this.out += "\n"
  }

  text(root: Element, range: Range): string {
    const text = tableAt(root, range.startContainer) ? this.out : this.out.trimStart()
    return tableAt(root, range.endContainer) ? text : text.trimEnd()
  }
}

function spacesChildren(element: Element): boolean {
  return element.childElementCount > 1 && SPACED_LAYOUTS.has(getComputedStyle(element).display)
}

/** The selected part of `root` as Markdown: agent text as its source, code
 * fenced, list items marked, and controls left out. */
function serialize(root: Element | null | undefined, range: Range, skip: Element | null = null): string {
  if (!root) return ""
  const writer = new Writer()
  const walk = (node: Node, depth: number, preformatted: boolean, spaced: boolean) => {
    if (!range.intersectsNode(node)) return
    if (node.nodeType === Node.TEXT_NODE) {
      writer.write(clamped(node as Text, range))
      if (spaced) writer.space()
      return
    }
    if (!isElement(node) || node === skip || node.matches(SKIPPED)) return
    const markdown = node.getAttribute(COPY_MARKDOWN)
    const source = node.hasAttribute(MARKDOWN_SOURCE) ? sources.get(node) : undefined
    if (markdown !== null) writer.block(markdown)
    else if (source !== undefined) writer.block(markdownSlice(node, source, range))
    else if (node.tagName === "PRE" && !preformatted) {
      const language = node.closest("[data-language]")?.getAttribute("data-language") ?? undefined
      const code = serialize(node, range).replace(/^\n+|\n+$/g, "")
      if (code !== "") writer.block(fenced(code, language))
    } else if (node.tagName === "BR") writer.lineBreak()
    else {
      const block = !preformatted && BLOCKS.has(node.tagName)
      if (preformatted && (BLOCKS.has(node.tagName) || node.hasAttribute(COPY_LINE))) writer.line()
      if (node.tagName === "LI") writer.item(LIST_INDENT.repeat(Math.max(0, depth - 1)) + ITEM_MARKER)
      else if (block) writer.lineBreak()
      const childDepth = LISTS.has(node.tagName) ? depth + 1 : depth
      const spacesOut = !preformatted && spacesChildren(node)
      const children = node.tagName === "DETAILS" && !node.hasAttribute("open") ? [...node.children].filter((child) => child.tagName === "SUMMARY") : [...node.childNodes]
      for (const child of children) walk(child, childDepth, preformatted || node.tagName === "PRE", spacesOut)
      if (block) writer.lineBreak()
    }
    if (spaced) writer.space()
  }
  walk(root, 0, root.tagName === "PRE", false)
  return writer.text(root, range)
}

function headerOf(call: Element): Element | undefined {
  return [...call.children].find((child) => child.classList.contains(HEADER))
}

/** The line that names a call: what it did and to what. */
function headerLine(header: Element | undefined): string {
  return [".tool-verb", ".tool-target", ".tool-summary"]
    .map((part) => header?.querySelector(part)?.textContent?.trim() ?? "")
    .filter((part) => part !== "")
    .join(" ")
}

/** The calls under `root` with no other call between them and it. */
function callsUnder(root: Element): Element[] {
  return [...root.querySelectorAll(CALL)].filter((call) => {
    const above = call.parentElement?.closest(CALL)
    return !above || above === root || !root.contains(above)
  })
}

function callBody(call: Element, range: Range): string {
  return serialize(call, range, headerOf(call) ?? null)
}

function callSection(call: Element, range: Range): Section {
  const header = headerOf(call)
  const line = headerLine(header)
  const name = call.getAttribute("data-tool")
  const status = call.getAttribute("data-status") as Execution | null
  const open = call.getAttribute("data-open") !== "false"
  const metadata = [status && `Status: ${STATUS_LABELS[status] ?? status}`, viewLabel(open)].filter(Boolean).join(METADATA_SEPARATOR)
  const heading = name ? toolHeading(name) : line || CALL_HEADING
  const nested = callsUnder(call)
  if (nested.length > 0) {
    const children = nested.flatMap((child, index) => {
      if (!range.intersectsNode(child)) return []
      const childName = child.getAttribute("data-tool")
      const title = [`### ${index + 1}.`, childName && codeSpan(childName), headerLine(headerOf(child))].filter(Boolean).join(" ")
      const body = callBody(child, range)
      return [body === "" ? title : `${title}\n\n${fenced(body)}`]
    })
    return { heading, metadata, body: [line, ...children].join("\n\n") }
  }
  const body = callBody(call, range)
  return { heading, metadata, body: body === "" ? line : `${line}\n\n${fenced(body)}` }
}

function thoughtSection(thought: Element, range: Range): Section {
  const open = thought.querySelector(".thought-line")?.getAttribute("aria-expanded") === "true"
  const time = thought.querySelector(".thought-time")?.textContent?.replace(LEADING_DOT, "")
  return {
    heading: thinkingHeading(thought.getAttribute(THOUGHT_TITLE)),
    metadata: [viewLabel(open), time && `Duration: ${time}`].filter(Boolean).join(METADATA_SEPARATOR),
    body: open ? serialize(thought.querySelector(".thought-body"), range) : "",
  }
}

/** A part of the conversation a copy over several gives a section of its own. */
interface Unit {
  element: Element
  section: () => Section
}

function unit(element: Element | null | undefined, section: (element: Element) => Section): Unit[] {
  return element ? [{ element, section: () => section(element) }] : []
}

function callUnits(root: Element, range: Range): Unit[] {
  return callsUnder(root).flatMap((call) => unit(call, () => callSection(call, range)))
}

function noticeSection(notice: Element, range: Range): Section {
  const body = serialize(notice, range)
  return notice.getAttribute("data-ended") === "error" ? { heading: ERROR_HEADING, body, fenced: true } : { heading: NOTICE_HEADING, body }
}

/** The parts of `row`: a work group's calls each, a collapsed one's line too. */
function rowParts(row: Element, kind: string, range: Range): Unit[] {
  switch (kind) {
    case "prompt":
    case "reply":
      return unit(row.querySelector("article"), (article) => ({ heading: kind === "prompt" ? USER_HEADING : ASSISTANT_HEADING, body: serialize(article, range) }))
    case "thinking":
      return unit(row.querySelector("section.thought"), (thought) => thoughtSection(thought, range))
    case "notice":
      return unit(row.querySelector(NOTICE), (notice) => noticeSection(notice, range))
    case "notice-group": {
      const stack = row.querySelector(".notice-stack")
      if (stack?.getAttribute("data-open") === "false") {
        return unit(stack.querySelector(".notice-stack-line"), (line) => ({ heading: NOTICES_HEADING, metadata: viewLabel(false), body: serialize(line, range) }))
      }
      return [...row.querySelectorAll(".chat-notice")].flatMap((notice) => unit(notice, (element) => noticeSection(element, range)))
    }
    case "work-group": {
      const group = row.querySelector(".work-group")
      if (!group || group.hasAttribute("data-single") || group.getAttribute("data-open") === "true") return callUnits(row, range)
      return [...unit(headerOf(group), (header) => ({ heading: WORK_HEADING, metadata: viewLabel(false), body: headerLine(header) })), ...callUnits(group, range)]
    }
    case "tool":
    case "task":
      return callUnits(row, range)
    default:
      return []
  }
}

function rowUnits(row: Element, range: Range): Unit[] {
  const kind = row.getAttribute("data-kind") ?? ""
  const parts = rowParts(row, kind, range)
  return parts.length > 0 ? parts : unit(row, (element) => ({ heading: OTHER_HEADINGS[kind] ?? NOTICE_HEADING, body: serialize(element, range) }))
}

/** What `range` selects in the conversation `list`, as the terminal copies a
 * selection: one row's part as its Markdown, several as a section each under
 * a heading. Null when it selects no row, or stays inside text the browser
 * copies as it is, such as one code block. */
export function selectionMarkdown(range: Range, list: Element): string | null {
  const common = range.commonAncestorContainer
  if ((isElement(common) ? common : common.parentElement)?.closest(NATIVE_COPY)) return null
  const rows = [...list.querySelectorAll(ROW)].filter((row) => row.closest(`[${MESSAGE_LIST}]`) === list && range.intersectsNode(row))
  if (rows.length === 0) return null
  const units = rows.flatMap((row) => rowUnits(row, range)).filter((unit) => range.intersectsNode(unit.element))
  if (units.length > 1) return sectionsMarkdown(units.map((unit) => unit.section()))
  return serialize(units[0]?.element ?? rows[0], range) || null
}

/** Whether a copy of `range` keeps any text, leaving out what it skips. */
export function copiesText(range: Range): boolean {
  const common = range.commonAncestorContainer
  return serialize(isElement(common) ? common : common.parentElement, range) !== ""
}

/** Fills a copy from the conversation `list` with the selection as Markdown,
 * and its HTML as the browser would copy it. */
export function copyAsMarkdown(event: ClipboardEvent, list: Element) {
  const selection = document.getSelection()
  if (event.defaultPrevented || !event.clipboardData || !selection?.rangeCount || selection.isCollapsed) return
  if (document.activeElement?.matches(TYPING)) return
  const range = selection.getRangeAt(0)
  const markdown = selectionMarkdown(range, list)
  if (markdown === null) return
  const html = document.createElement("div")
  html.append(range.cloneContents())
  event.clipboardData.setData("text/plain", markdown)
  event.clipboardData.setData("text/html", html.innerHTML)
  event.preventDefault()
}
