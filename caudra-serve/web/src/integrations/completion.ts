import { fenceAfter } from "@/chat/math-syntax"

export const COMPLETION_DELAY_MS = 200
export const COMPLETION_LIMIT = 8
const MAX_QUERY = 128
export type CompletionTrigger = { start: number; end: number; sigil: string; query: string }

export function completionTrigger(text: string, caret: number, end: number, sigils: string[]): CompletionTrigger | null {
  if (caret !== end) return null
  let start = caret
  while (start > 0 && /[\p{L}\p{N}_.\/-]/u.test(text[start - 1]!) && caret - start <= MAX_QUERY) start--
  const sigil = sigils.find(sigil => sigil.length === 1 && text[start - 1] === sigil)
  if (!sigil || caret - start > MAX_QUERY) return null
  start--
  if (start > 0 && !/[\s([{>"']/.test(text[start - 1]!)) return null
  let fence: string | null = null
  const lines = text.slice(0, start).split("\n")
  for (const line of lines.slice(0, -1)) fence = fenceAfter(fence, line)
  if (fence || ((lines.at(-1)?.match(/`/g)?.length ?? 0) % 2 !== 0)) return null
  return { start, end: caret, sigil, query: text.slice(start + sigil.length, caret) }
}

export function insertCompletion(text: string, trigger: CompletionTrigger, completion: string) {
  const inserted = `${trigger.sigil}${completion} `
  return { text: text.slice(0, trigger.start) + inserted + text.slice(trigger.end), caret: trigger.start + inserted.length }
}
