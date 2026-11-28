import type { AvailableCommand } from "@agentclientprotocol/sdk"

import { BTW_FEATURE } from "@/acp/btw"
import { BTW_CATCHUP_FEATURE, BTW_NEW_THREAD_FEATURE, BTW_SUMMARIZE_FEATURE, BTW_TASKS_FEATURE } from "@/acp/controls"
import type { BtwState } from "@/store/btw"

const SIDE_PROMPT = /^\/(btw|catchup)(?:\s+([\s\S]*))?$/
const BTW_COMMAND: AvailableCommand = {
  name: "btw", description: "Ask a side question that never enters the conversation", input: { hint: "question" }
}
const NEW_COMMAND: AvailableCommand = { name: "new", description: "Start a new side conversation" }
export const CATCHUP_COMMAND: AvailableCommand = {
  name: "catchup", description: "Catch up on this session in a side question", input: { hint: "focus" }
}
export const SUMMARIZE_COMMAND: AvailableCommand = {
  name: "summarize", description: "Summarize this side conversation for the chat, plan, or form /btw opened from"
}

export function composerCommands(features: readonly string[], listed: AvailableCommand[]): AvailableCommand[] {
  const extra = [
    ...(features.includes(BTW_FEATURE) ? [BTW_COMMAND] : []),
    ...(features.includes(BTW_CATCHUP_FEATURE) ? [CATCHUP_COMMAND] : [])
  ]
  return [...listed, ...extra.filter(({ name }) => !listed.some((command) => command.name === name))]
}

export function sidePrompt(features: readonly string[], text: string) {
  const match = SIDE_PROMPT.exec(text.trim())
  if (!match) return null
  const catchUp = match[1] === "catchup"
  return features.includes(catchUp ? BTW_CATCHUP_FEATURE : BTW_FEATURE) ? { catchUp, text: match[2]?.trim() ?? "" } : null
}

export function openSidePrompt({ setBtwOpen, askBtw }: Pick<BtwState, "setBtwOpen" | "askBtw">, sessionId: string, prompt: { catchUp: boolean; text: string }) {
  setBtwOpen(sessionId)
  if (prompt.catchUp) void askBtw(sessionId, "", undefined, undefined, { catchUp: prompt.text })
  else if (prompt.text) void askBtw(sessionId, prompt.text)
}

export function btwCommands(features: readonly string[], listed: AvailableCommand[]): AvailableCommand[] {
  const newThreads = !features.includes(BTW_TASKS_FEATURE) || features.includes(BTW_NEW_THREAD_FEATURE)
  return [
    ...(newThreads ? [NEW_COMMAND] : []),
    ...(features.includes(BTW_CATCHUP_FEATURE) ? [CATCHUP_COMMAND] : []),
    ...(features.includes(BTW_SUMMARIZE_FEATURE) ? [SUMMARIZE_COMMAND] : []),
    ...listed.filter(({ _meta }) => {
      const meta = _meta?.caudra
      return typeof meta === "object" && meta !== null && "custom" in meta && meta.custom === true
    })
  ]
}

export const sideCommandRefusal = (name: string) => `/${name} does not run in side questions`

type BtwLine =
  | { type: "ask" | "new-thread"; question: string }
  | { type: "catch-up"; focus: string }
  | { type: "summarize" }
  | { type: "refused"; name: string }

export function btwLine(text: string, commands: AvailableCommand[], listed: AvailableCommand[]): BtwLine {
  const match = /^\/(\S+)(?:\s+([\s\S]*))?$/.exec(text.trim())
  if (match) {
    const [, name, rest = ""] = match
    if (commands.some((command) => command.name === name)) {
      if (name === "new") return { type: "new-thread", question: rest }
      if (name === "catchup") return { type: "catch-up", focus: rest }
      if (name === SUMMARIZE_COMMAND.name && !rest) return { type: "summarize" }
    } else if (name === "btw" || name === "queue" || listed.some((command) => command.name === name)) {
      return { type: "refused", name }
    }
  }
  return { type: "ask", question: text }
}
