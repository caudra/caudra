import type { ChangeView } from "@/acp/changes"
import { PROMPT_KEY } from "@/chat/turns"
import type { ChatSession, Transcript } from "@/chat/types"
import { NOTES } from "./review"

const PREVIEW_LINES = 12
const LINE_WIDTH = 200

export function finishedTurn(session: Transcript) {
  const id = session.turns.order.findLast(id => session.turns.byId[id].state !== "running")
  if (!id) return null
  const turn = session.turns.byId[id]
  const messageId = turn.prompt?.startsWith(PROMPT_KEY) ? turn.prompt.slice(PROMPT_KEY.length) : null
  const key = turn.items.findLast(key => {
    const item = session.entities[key]
    return item?.type === "message" && item.role === "agent" && item.text.trim() !== ""
  })
  const item = key && session.entities[key]
  return { id, messageId, state: turn.state, reply: item && item.type === "message" ? item.text : null }
}

export function replyText(session: ChatSession | undefined, turn: ReturnType<typeof finishedTurn> | undefined) {
  return turn?.reply ?? session?.failure ?? (!session || session.readiness === "loading" ? NOTES.loadingSession : NOTES.noReply)
}

export function hunkPreviews({ structure, before, after, excerpt }: ChangeView) {
  const old = before.split(/\r?\n/), next = after.split(/\r?\n/)
  return structure.hunks.flatMap(hunk => {
    const changed = hunk.rows.filter(row => row[0] !== "=")
    const first = changed[0]
    if (!first) return []
    const side = first[0] === "-" ? "old" : "new"
    const at = first[0] === "~" ? first[2] : first[1]
    const run = excerpt?.[side].findLast(([start]) => start <= at)
    const line = run ? run[1] + at - run[0] : at
    const text = changed.slice(0, PREVIEW_LINES).flatMap(row => [
      ...(row[0] === "+" ? [] : [`-${(old[row[1] - 1] ?? "").slice(0, LINE_WIDTH)}`]),
      ...(row[0] === "-" ? [] : [`+${(next[(row[0] === "~" ? row[2] : row[1]) - 1] ?? "").slice(0, LINE_WIDTH)}`]),
    ]).join("\n")
    return [{ line, side, text: changed.length > PREVIEW_LINES ? `${text}\n…` : text }]
  })
}
