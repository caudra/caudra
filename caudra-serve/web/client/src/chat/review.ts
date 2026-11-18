import { fenceAfter } from "@/chat/math-syntax"

export const REVIEW_OPEN = "<review>"
export const REVIEW_CLOSE = "</review>"
export const REVIEW_PREAMBLE = "Address each note on my previous message."
export const NOTE_CLOSE = "</note>"
export const QUOTE_PREFIX = "> "
export const ASSISTANT_LABEL = "assistant reply"
export const USER_LABEL = "your message"
export const THINKING_LABEL = "thinking"
export const TOOL_CALL_LABEL = "tool call"
export const TOOL_RESULT_LABEL = "tool result"
export const REVIEW_LABELS = [ASSISTANT_LABEL, USER_LABEL, THINKING_LABEL, TOOL_CALL_LABEL, TOOL_RESULT_LABEL] as const
export const REVIEW_DISPLAY_NAMES = { [ASSISTANT_LABEL]: "Reply", [USER_LABEL]: "Your message", [THINKING_LABEL]: "Thinking", [TOOL_CALL_LABEL]: "Tool call", [TOOL_RESULT_LABEL]: "Tool result" } as const
export const REVIEW_PASSAGES = "Review passages"
export const SEND_REVIEW = "Send to composer"

export type ReviewLabel = typeof REVIEW_LABELS[number]
export interface CompiledNote { label: ReviewLabel; quote: string; comment: string }
export interface ReviewSource { key: string; label: ReviewLabel; text: string; limited?: boolean }
export interface ReviewNote extends CompiledNote { id: string; source: ReviewSource; range: [number, number] }
export const NO_REVIEW_NOTES: ReviewNote[] = []

export const trimReviewText = (text: string) => text.replace(/^\p{White_Space}+|\p{White_Space}+$/gu, "")
export const noteCount = (count: number, pending = false) => `${count} ${pending ? "pending " : ""}${count === 1 ? "note" : "notes"}`

export function sourceLines(text: string): string[] {
  if (text === "") return []
  return text.replace(/\r\n/g, "\n").replace(/\n$/, "").split("\n")
}

export function selectedPassage(text: string, anchor: number, cursor: number): { quote: string; range: [number, number] } {
  const range: [number, number] = [Math.min(anchor, cursor), Math.max(anchor, cursor)]
  return { range, quote: sourceLines(text).slice(range[0], range[1] + 1).join("\n") }
}

export function compileReview(notes: readonly CompiledNote[]): string {
  const blocks = notes.map((note) => [
    `<note${note.label === ASSISTANT_LABEL ? "" : ` surface="${note.label}"`}>`,
    ...sourceLines(note.quote).map((line) => `${QUOTE_PREFIX}${line}`.replace(/\p{White_Space}+$/u, "")),
    trimReviewText(note.comment), NOTE_CLOSE,
  ].join("\n"))
  return [REVIEW_OPEN + "\n" + REVIEW_PREAMBLE, ...blocks].join("\n\n") + "\n" + REVIEW_CLOSE
}

export function parseReview(text: string): CompiledNote[] | null {
  const head = `${REVIEW_OPEN}\n${REVIEW_PREAMBLE}\n\n`
  if (!text.startsWith(head) || !text.endsWith(`\n${REVIEW_CLOSE}`)) return null
  const blocks = text.slice(head.length, -(`\n${REVIEW_CLOSE}`.length)).split(`\n${NOTE_CLOSE}\n\n`)
  const notes: CompiledNote[] = []
  for (const [index, block] of blocks.entries()) {
    const body = index === blocks.length - 1 && block.endsWith(`\n${NOTE_CLOSE}`) ? block.slice(0, -(`\n${NOTE_CLOSE}`.length)) : block
    if (index === blocks.length - 1 && body === block) return null
    const lines = body.split("\n")
    const open = /^<note(?: surface="([^"]+)")?>$/.exec(lines.shift() ?? "")
    const label = open?.[1] ?? ASSISTANT_LABEL
    if (!open || !REVIEW_LABELS.includes(label as ReviewLabel)) return null
    const quote: string[] = []
    while (lines[0] === ">" || lines[0]?.startsWith(QUOTE_PREFIX)) quote.push(lines.shift()!.slice(2))
    const comment = trimReviewText(lines.join("\n"))
    if (!comment) return null
    notes.push({ label: label as ReviewLabel, quote: quote.join("\n"), comment })
  }
  return notes.length ? notes : null
}

export function reviewParts(text: string): { text: string; notes?: CompiledNote[] }[] {
  const parts: { text: string; notes?: CompiledNote[] }[] = []
  let fence: string | null = null
  let start: number | null = null
  let offset = 0
  let consumed = 0
  for (const line of text.split("\n")) {
    if (start === null) {
      if (fence === null && line === REVIEW_OPEN) start = offset
      else fence = fenceAfter(fence, line)
    } else if (line === REVIEW_CLOSE) {
      const end = offset + line.length
      const block = text.slice(start, end)
      const notes = parseReview(block)
      if (notes) {
        if (consumed < start) parts.push({ text: text.slice(consumed, start) })
        parts.push({ text: block, notes })
        consumed = end
      }
      start = null
    }
    offset += line.length + 1
  }
  if (consumed < text.length || !parts.length) parts.push({ text: text.slice(consumed) })
  return parts
}
