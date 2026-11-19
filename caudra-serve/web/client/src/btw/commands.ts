import type { AvailableCommand } from "@agentclientprotocol/sdk"

import { BTW_CATCHUP_FEATURE, BTW_NEW_THREAD_FEATURE, BTW_TASKS_FEATURE } from "@/acp/controls"

const NEW_COMMAND: AvailableCommand = { name: "new", description: "Start a new side conversation" }
export const CATCHUP_COMMAND: AvailableCommand = {
  name: "catchup", description: "Catch up on this session in a side question", input: { hint: "focus" }
}

export function btwCommands(features: readonly string[], listed: AvailableCommand[]): AvailableCommand[] {
  const newThreads = !features.includes(BTW_TASKS_FEATURE) || features.includes(BTW_NEW_THREAD_FEATURE)
  return [
    ...(newThreads ? [NEW_COMMAND] : []),
    ...(features.includes(BTW_CATCHUP_FEATURE) ? [CATCHUP_COMMAND] : []),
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
  | { type: "refused"; name: string }

export function btwLine(text: string, commands: AvailableCommand[], listed: AvailableCommand[]): BtwLine {
  const match = /^\/(\S+)(?:\s+([\s\S]*))?$/.exec(text.trim())
  if (match) {
    const [, name, rest = ""] = match
    if (commands.some((command) => command.name === name)) {
      if (name === "new") return { type: "new-thread", question: rest }
      if (name === "catchup") return { type: "catch-up", focus: rest }
    } else if (name === "btw" || name === "queue" || listed.some((command) => command.name === name)) {
      return { type: "refused", name }
    }
  }
  return { type: "ask", question: text }
}
