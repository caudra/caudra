import type { Delivery } from "@/composer/draft"

const MAC = /Mac|iPhone|iPad/.test(globalThis.navigator?.platform ?? "")

/** What a prompt sent while another waits does, in the TUI's words. */
export const SEND_ACTIONS = ["next", "guide", "replace"] as const
export type SendAction = (typeof SEND_ACTIONS)[number]

export const SEND_DELIVERY: Record<SendAction, Delivery> = { next: "queue", guide: "steer", replace: "interrupt" }

export const SEND_LABEL = "Send"
export const NEXT_LABEL = "Next"
export const MENU_LABELS: Record<Exclude<SendAction, "next">, string> = { guide: "Guide", replace: "Replace" }

export const SEND_TIPS: Record<SendAction, string> = {
  next: "Waits until this run and its background work finish",
  guide: "Joins this run before its next model request, without stopping it",
  replace: "Stops this run and its background work, then sends this instead",
}

interface Pressed {
  key: string
  shiftKey: boolean
  ctrlKey: boolean
  metaKey: boolean
}

/** What Enter sends: alone next, with Ctrl or Cmd guide, with Shift as well
 * replace. Shift+Enter alone adds a line, so it sends nothing. */
export function sendActionOf(event: Pressed): SendAction | null {
  if (event.key !== "Enter") return null
  const modified = event.ctrlKey || event.metaKey
  if (!modified) return event.shiftKey ? null : "next"
  return event.shiftKey ? "replace" : "guide"
}

const MODIFIER = MAC ? "Cmd" : "Ctrl"

export const SEND_KEYS: Record<SendAction, string> = {
  next: "Enter",
  guide: `${MODIFIER}+Enter`,
  replace: `${MODIFIER}+Shift+Enter`,
}

/** "Ctrl+Enter guide": a hint as its row reads. */
export function hintText(action: SendAction): string {
  return `${SEND_KEYS[action]} ${action}`
}

/** The `aria-keyshortcuts` value of each action. */
export const SEND_SHORTCUTS: Record<SendAction, string> = {
  next: "Enter",
  guide: `${MAC ? "Meta" : "Control"}+Enter`,
  replace: `${MAC ? "Meta" : "Control"}+Shift+Enter`,
}
