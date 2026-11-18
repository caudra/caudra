import type { TurnChanges } from "@/acp/changes"
import { brief } from "@/chat/budget"
import { PROMPT_KEY } from "@/chat/turns"
import type { Transcript } from "@/chat/types"

export const UNNAMED_TURN = "Earlier turn"

/** One turn's changed files, as the Changes screen lists them under what was asked. */
export interface ChangeSection {
  prompt: string
  turn: TurnChanges
}

function promptLine({ entities }: Pick<Transcript, "entities">, key: string): string {
  const item = entities[key]
  const line = item?.type === "message" ? item.text.trim().split("\n", 1)[0] : undefined
  return line ? brief(line) : UNNAMED_TURN
}

/** The turns that changed files, each named by the first line of its prompt, newest first. */
export function changeSections(turns: readonly TurnChanges[], transcript: Pick<Transcript, "entities" | "turns">): ChangeSection[] {
  const order = new Map(transcript.turns.order.map((id, index) => [transcript.turns.byId[id]?.prompt, index]))
  const position = (turn: TurnChanges) => order.get(`${PROMPT_KEY}${turn.messageId}`) ?? -1
  return turns
    .filter((turn) => turn.files.length > 0 || turn.omittedFiles > 0)
    .sort((left, right) => position(right) - position(left))
    .map((turn) => ({ prompt: promptLine(transcript, `${PROMPT_KEY}${turn.messageId}`), turn }))
}
