import { rowText, type TimelineRow } from "@/chat/timeline"
import type { Transcript } from "@/chat/types"

export const FIND = "Find in conversation"
export const PREVIOUS_MATCH = "Previous match"
export const NEXT_MATCH = "Next match"
export const CLOSE_FIND = "Close find"
export const CONVERSATION_TURNS = "Conversation turns"
export const turnLabel = (index: number) => `Go to turn ${index + 1}`
export const matchCount = (hit: number, length: number) => length ? `${hit + 1}/${length}` : "0 matches"

export function matchingRows(rows: readonly TimelineRow[], entities: Transcript["entities"], query: string): number[] {
  const wanted = query.trim().toLocaleLowerCase()
  if (!wanted) return []
  return rows.flatMap((row, index) => rowText(row, entities).toLocaleLowerCase().includes(wanted) ? [index] : [])
}

export function turnStops(rows: readonly TimelineRow[]) {
  return rows.flatMap((row, index) => row.kind === "prompt" ? [{ index, id: row.id }] : [])
}
