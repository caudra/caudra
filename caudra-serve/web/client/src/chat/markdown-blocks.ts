import { autoCloseMarkdown, type AutoCloseOptions } from "comark/auto-close"

import { fenceAfter } from "@/chat/math-syntax"

const CONTINUATION = /^(?:\s| {0,3}(?:[-*+]|\d{1,9}[.)])(?:\s|$)|>|\|)/
const AMBIGUOUS_LINE = /^(?:[-*+\d`~$\\]|$)/
const DOCUMENT_SYNTAX = /\]:|\[\^|\]\s*\[/
const LINKED_PROTOCOLS = new Set(["http:", "https:", "mailto:"])
/** How many steps a tail's start takes across its budget. */
const TAIL_STEPS = 4
const LINK_DEFINITION = /^ {0,3}\[[^\]^][^\]]*\]:/
/** Plain Markdown, never component syntax. Inline `$` stays prose until it
 * closes, so money is never set as maths. A half-written link shows as its
 * label, and a half-written image gets no source, so neither is followed
 * nor fetched. */
const STREAMING_REPAIR: AutoCloseOptions = {
  syntax: false,
  attributes: false,
  frontmatter: false,
  blockMath: false,
  inlineMath: false,
  bracketMath: true,
  linkMode: "text-only",
  incompleteImagePlaceholder: "",
  dropTrailingOpeners: true,
}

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

export function wholeDocument(text: string): boolean {
  return DOCUMENT_SYNTAX.test(text)
}

export function fenceClosed(source: string): boolean {
  let fence: string | null = null
  for (const line of source.split("\n")) fence = fenceAfter(fence, line)
  return fence === null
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

/** `text` as a live reply shows it: the constructs its last paragraph leaves
 * open are closed rather than hidden, so nothing written is held back. Only
 * an open display-math block is held, since half an equation cannot typeset,
 * and an open code fence is shown as written. */
export function streamingText(text: string): string {
  let fence: string | null = null
  let opened = 0
  let offset = 0
  for (const line of text.split("\n")) {
    if (fence === null) opened = offset
    const after = fenceAfter(fence, line)
    offset += line.length + 1
    if (fence !== null && after === null && !text.slice(offset).trimStart()) return text
    fence = after
  }
  if (fence === null) return autoCloseMarkdown(text, STREAMING_REPAIR)
  return fence.startsWith("$") ? autoCloseMarkdown(text.slice(0, opened), STREAMING_REPAIR) : text
}
