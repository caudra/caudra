import { fenceAfter } from "@/chat/math-syntax"

const CONTINUATION = /^(?:\s| {0,3}(?:[-*+]|\d{1,9}[.)])(?:\s|$)|>|\|)/
const AMBIGUOUS_LINE = /^(?:[-*+\d`~$\\]|$)/
const DOCUMENT_SYNTAX = /\]:|\[\^|\]\s*\[/
const INLINE_DEPTH = 16
const LINKED_PROTOCOLS = new Set(["http:", "https:", "mailto:"])
/** How many steps a tail's start takes across its budget. */
const TAIL_STEPS = 4
const LINK_DEFINITION = /^ {0,3}\[[^\]^][^\]]*\]:/

/** `href` as a link target when it is an absolute http(s) or mailto URL. */
export function linkable(href: unknown): string | null {
  if (typeof href !== "string") {
    return null
  }
  try {
    const url = new URL(href)
    return LINKED_PROTOCOLS.has(url.protocol) ? url.href : null
  } catch {
    return null
  }
}

function balancedEnd(line: string, start: number, open: string, close: string): number {
  let depth = 1
  for (let at = start + 1; at < line.length; at++) {
    if (line[at] === "\\") at++
    else if (line[at] === open) depth++
    else if (line[at] === close && --depth === 0) return at
  }
  return -1
}

function closingRun(line: string, start: number, run: string): number {
  for (let at = start; at < line.length; at++) {
    if (line[at] === "\\") at++
    else if (line.startsWith(run, at)) {
      if (line[at - 1] !== run[0] && line[at + run.length] !== run[0]) return at
      at += run.length - 1
    }
  }
  return -1
}

export function wholeDocument(text: string): boolean {
  return DOCUMENT_SYNTAX.test(text)
}

/** Delay an ambiguous boundary until its next line is complete. Otherwise a
 * chunk ending in `1` could freeze a list before the following `. item`. */
export function markdownBlocks(text: string): string[] {
  const blocks: string[] = []
  let start = 0
  let offset = 0
  let fence: string | null = null
  let afterBlank = false
  for (const raw of text.split("\n")) {
    const line = raw.replace(/\r$/, "")
    const complete = offset + raw.length < text.length
    if (afterBlank && line.trim() && !CONTINUATION.test(line) && (complete || !AMBIGUOUS_LINE.test(line))) {
      blocks.push(text.slice(start, offset))
      start = offset
    }
    fence = fenceAfter(fence, line)
    afterBlank = fence === null && line.trim() === ""
    offset += raw.length + 1
  }
  blocks.push(text.slice(start))
  return blocks
}

/** The link definitions in `text` before `end`, outside fences, as a block of their own. */
function definitionsBefore(text: string, end: number): string {
  const definitions: string[] = []
  let fence: string | null = null
  for (const line of text.slice(0, end).split("\n")) {
    if (fence === null && LINK_DEFINITION.test(line)) definitions.push(line)
    fence = fenceAfter(fence, line)
  }
  return definitions.length === 0 ? "" : `${definitions.join("\n")}\n\n`
}

/** The newest whole blocks of `text` within `chars`. When the newest block
 * alone is longer, it starts at a line in it instead, its fence opened again,
 * or mid-line when that line is the last. The start moves only in steps of
 * a quarter of `chars`, so between steps the blocks before the last keep
 * their places and text. Link definitions before the start come along, since
 * the blocks kept may use them. */
export function markdownTail(text: string, chars: number): string {
  const step = Math.ceil(chars / TAIL_STEPS)
  const from = Math.ceil((text.length - chars) / step) * step
  if (from <= 0) return text
  const blocks = markdownBlocks(text)
  let offset = 0
  for (const block of blocks) {
    if (offset >= from) return definitionsBefore(text, offset) + text.slice(offset)
    offset += block.length
  }
  offset = text.length - blocks.at(-1)!.length
  const lines = text.slice(offset).split("\n")
  let fence: string | null = null
  let opener = ""
  for (const [index, line] of lines.entries()) {
    if (offset >= from || index === lines.length - 1) {
      const cut = Math.max(offset, from)
      return definitionsBefore(text, cut) + (fence === null ? "" : `${opener}\n`) + text.slice(cut)
    }
    const after = fenceAfter(fence, line)
    if (fence === null && after !== null) opener = line
    fence = after
    offset += line.length + 1
  }
  return text
}

/** Hold incomplete inline constructs rather than painting punctuation which
 * the next delta would remove. Fenced source is never changed. */
export function streamingText(text: string, depth = 0): string {
  if (depth === INLINE_DEPTH) return ""
  const references = text.includes("]:")
  let fence: string | null = null
  let offset = 0
  for (const line of text.split("\n")) {
    const before = fence
    fence = fenceAfter(fence, line)
    if (before === null && fence?.startsWith("$")) {
      const rest = text.slice(offset + line.length + 1).split("\n")
      if (!rest.some((closing) => fenceAfter(fence, closing) === null)) return text.slice(0, offset)
    }
    if (before !== null || fence !== null) {
      offset += line.length + 1
      continue
    }
    if (/^ {0,3}[`~]{1,2}$/.test(line)) return text.slice(0, offset)
    for (let at = 0; at < line.length; at++) {
      const char = line[at]!
      if (char === "\\") {
        if (at === line.length - 1) return text.slice(0, offset + at)
        if (line[at + 1] === "(" || line[at + 1] === "[") {
          const close = line[at + 1] === "(" ? "\\)" : "\\]"
          const end = text.indexOf(close, offset + at + 2)
          if (end === -1) return text.slice(0, offset + at)
        }
        at++
        continue
      }
      if (char === "[") {
        const end = balancedEnd(line, at, "[", "]")
        if (end === -1 || (end === line.length - 1 && !references)) return text.slice(0, offset + at - (line[at - 1] === "!" ? 1 : 0))
        if (line[end + 1] === "(") {
          const close = balancedEnd(line, end + 1, "(", ")")
          if (close === -1) return text.slice(0, offset + at - (line[at - 1] === "!" ? 1 : 0))
          at = close
        } else at = end
        continue
      }
      if (!"*_`$~".includes(char)) continue
      if (char === "_" && /\w/.test(line[at - 1] ?? "") && /\w/.test(line[at + 1] ?? "")) continue
      const run = new RegExp(`^\\${char}+`).exec(line.slice(at))![0]
      if (/\s/.test(line[at + run.length] ?? "") && char !== "`") continue
      const end = closingRun(line, at + run.length, run)
      if (end === -1) return text.slice(0, offset + at)
      if ("*_~".includes(char)) {
        const inside = line.slice(at + run.length, end)
        if (streamingText(inside, depth + 1) !== inside) return text.slice(0, offset + at)
      }
      at = end + run.length - 1
    }
    offset += line.length + 1
  }
  return text
}
