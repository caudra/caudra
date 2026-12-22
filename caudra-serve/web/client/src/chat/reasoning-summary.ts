import { brief } from "@/chat/budget"

export const THINKING_LABEL = "Thinking"
export const THOUGHT_LABEL = "Thought"
const HEADER_SEPARATOR = ": "
export const MAX_HEADING_CHARS = 4096
const TITLE_FENCE = "**"
const PARAGRAPH_BREAK = "\n\n"
const CRLF_PARAGRAPH_BREAK = "\r\n\r\n"
const BREAKS_A_TITLE = /[*\n\r]/
const CLOSING_STAR = "*"
/** Unicode White_Space, which Rust's `str::trim` strips: unlike
 * `String.prototype.trim`, it takes U+0085 and leaves U+FEFF. */
const WHITE_SPACE = /[\t\n\v\f\r \u0085\u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000]/

export interface ReasoningSummary {
  title: string | null
  body: string
}

function trimStart(text: string): string {
  let start = 0
  while (start < text.length && WHITE_SPACE.test(text[start])) start++
  return text.slice(start)
}

function trimEnd(text: string): string {
  let end = text.length
  while (end > 0 && WHITE_SPACE.test(text[end - 1])) end--
  return text.slice(0, end)
}

function trim(text: string): string {
  return trimEnd(trimStart(text))
}

/** The header the TUI draws: "Thinking" while live, "Thought" once settled,
 * and the block's own title after either when it names itself. */
export function thoughtHeader(title: string | null, live: boolean): string {
  const label = live ? THINKING_LABEL : THOUGHT_LABEL
  return title === null ? label : `${label}${HEADER_SEPARATOR}${brief(title, MAX_HEADING_CHARS)}`
}

/** A reasoning block that opens with a bold line names itself; everything
 * after that line is the thought proper. This is `reasoning_summary` in
 * caudra-agent, which the TUI titles its thoughts with, and both answer the
 * cases in caudra-agent/testdata/reasoning_summary.json. */
export function reasoningSummary(text: string): ReasoningSummary {
  const content = trim(text)
  const untitled = { title: null, body: content }
  if (!content.startsWith(TITLE_FENCE)) return untitled
  const afterOpen = content.slice(TITLE_FENCE.length)
  const close = afterOpen.indexOf(TITLE_FENCE)
  if (close === -1) return untitled
  const title = trim(afterOpen.slice(0, close))
  if (title === "" || BREAKS_A_TITLE.test(title)) return untitled
  const suffix = afterOpen.slice(close + TITLE_FENCE.length)
  if (suffix === "") return { title, body: "" }
  const separator = [CRLF_PARAGRAPH_BREAK, PARAGRAPH_BREAK].find((candidate) => suffix.startsWith(candidate))
  return separator === undefined ? untitled : { title, body: trimEnd(suffix.slice(separator.length)) }
}

/** What a still-streaming block has earned so far: a title whose fence has
 * not closed yet shows nothing rather than its own markup as body. */
export function liveReasoningSummary(text: string): ReasoningSummary {
  if (!mayBeTitled(text)) return { title: null, body: trim(text) }
  const summary = reasoningSummary(text)
  return summary.title === null ? { title: null, body: "" } : summary
}

/** Whether a prefix can still turn out to name itself. */
function mayBeTitled(prefix: string): boolean {
  const content = trimStart(prefix)
  if (!content.startsWith(TITLE_FENCE)) return TITLE_FENCE.startsWith(content)
  const afterOpen = content.slice(TITLE_FENCE.length)
  const close = afterOpen.indexOf(TITLE_FENCE)
  if (close === -1) return !BREAKS_A_TITLE.test(afterOpen.endsWith(CLOSING_STAR) ? afterOpen.slice(0, -CLOSING_STAR.length) : afterOpen)
  const title = trim(afterOpen.slice(0, close))
  if (title === "" || BREAKS_A_TITLE.test(title)) return false
  const suffix = afterOpen.slice(close + TITLE_FENCE.length)
  return [PARAGRAPH_BREAK, CRLF_PARAGRAPH_BREAK].some((separator) => suffix.startsWith(separator) || separator.startsWith(suffix))
}
