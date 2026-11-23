import { fenceAfter } from "@/chat/math-syntax"
import type { Execution } from "@/chat/types"

export const USER_HEADING = "User"
export const ASSISTANT_HEADING = "Assistant"
const THINKING_HEADING = "Thinking"
export const ERROR_HEADING = "Error"
export const NOTICE_HEADING = "Notice"
export const NOTICES_HEADING = "Notices"
export const WORK_HEADING = "Work"
export const SECTION_BREAK = "\n\n---\n\n"
export const METADATA_SEPARATOR = " | "
const PLAIN_LANGUAGE = "text"
const MIN_FENCE = 3
const BACKTICK_RUNS = /`+/g
const SPACE = /\s/
/** How far past where the last drawn character came from the next may sit in
 * the source, over the escapes and entities that drew as one character. */
const LOOKAHEAD = 32

/** A call's state in the words the terminal's copy uses. */
export const STATUS_LABELS: Readonly<Record<Execution, string>> = {
  drafting: "in progress",
  queued: "in progress",
  awaitingApproval: "in progress",
  running: "in progress",
  cancelling: "in progress",
  succeeded: "success",
  failed: "error",
  cancelled: "cancelled",
  unknown: "unknown",
}

export interface Section {
  heading: string
  metadata?: string
  body: string
  fenced?: boolean
}

/** Where in `source` each character of `rendered`, the text drawn from it,
 * came from, or -1 for one drawn from nothing in it. Any white space matches
 * any other, since a line break may draw as a space. */
function align(source: string, rendered: string): number[] {
  const positions: number[] = []
  let cursor = 0
  for (const char of rendered.split("")) {
    const space = SPACE.test(char)
    let found = -1
    for (let at = cursor; at < Math.min(source.length, cursor + LOOKAHEAD); at++) {
      if (source[at] === char || (space && SPACE.test(source[at]!))) {
        found = at
        break
      }
    }
    positions.push(found)
    if (found >= 0) cursor = found + 1
  }
  return positions
}

/** The offset in `source` that `index` in `rendered`, the text drawn from
 * it, stands for: just after the last drawn character before it. Syntax
 * between two characters, such as an escape, goes with the later one, and
 * either end of the text stands for that end of the source. */
export function sourceOffset(source: string, rendered: string, index: number): number {
  if (index <= 0) return 0
  if (index >= rendered.length) return source.length
  const positions = align(source, rendered)
  for (let at = index - 1; at >= 0; at--) {
    if (positions[at]! >= 0) return positions[at]! + 1
  }
  return 0
}

/** `markdown` with a closing line for a code fence or display math it leaves open. */
export function closeOpenBlocks(markdown: string): string {
  const open = markdown.split("\n").reduce<string | null>(fenceAfter, null)
  if (open === null) return markdown
  return `${markdown}${markdown.endsWith("\n") ? "" : "\n"}${open}`
}

function longestBacktickRun(text: string): number {
  return (text.match(BACKTICK_RUNS) ?? []).reduce((longest, run) => Math.max(longest, run.length), 0)
}

/** `text` in a code fence longer than any backtick run inside it. */
export function fenced(text: string, language = PLAIN_LANGUAGE): string {
  const fence = "`".repeat(Math.max(MIN_FENCE, longestBacktickRun(text) + 1))
  return `${fence}${language}\n${text}${text.endsWith("\n") ? "" : "\n"}${fence}`
}

/** `text` as inline code, whatever backticks it holds. */
export function codeSpan(text: string): string {
  const ticks = "`".repeat(longestBacktickRun(text) + 1)
  const pad = text.startsWith("`") || text.endsWith("`") ? " " : ""
  return `${ticks}${pad}${text}${pad}${ticks}`
}

export function toolHeading(name: string): string {
  return `Tool: ${codeSpan(name)}`
}

export function thinkingHeading(title: string | null): string {
  return title ? `${THINKING_HEADING}: ${title}` : THINKING_HEADING
}

export function viewLabel(open: boolean): string {
  return `View: ${open ? "open" : "collapsed"}`
}

/** One part of a transcript after another, each under its heading with its
 * facts in italics, apart by a rule, as the terminal copies a selection over
 * several. */
export function sectionsMarkdown(sections: readonly Section[]): string {
  return sections
    .map(({ heading, metadata, body, fenced: inFence = false }) => {
      const head = metadata ? `## ${heading}\n\n_${metadata}_` : `## ${heading}`
      if (body === "") return head
      return `${head}\n\n${inFence ? fenced(body) : closeOpenBlocks(body)}`
    })
    .join(SECTION_BREAK)
}
