import type { RequestId, Transcript } from "@/chat/types"

type Listener = (requestId?: RequestId, callId?: string) => void

/** How many of an ask's choices a digit key picks, 1 to 9. */
const CHOICE_KEYS = 9
const CHOICE_ATTRIBUTE = "data-choice"
const FOCUSABLE = "input, textarea, select, button, a[href], [tabindex]:not([tabindex='-1'])"

const listeners = new Set<Listener>()

/** What names the child an ask came from, before its name. */
export const ASKED_BY = "Asked by"

export function askedBy(name: string): string {
  return `${ASKED_BY} ${name}`
}

/** Moves focus to the attention seat, at the ask `requestId` names, or the one it shows when none is named. */
export function attend(requestId?: RequestId) {
  for (const listener of listeners) listener(requestId)
}

/** Moves focus to the attention seat, at the permission ask about the call `callId`, where one waits. */
export function attendCall(callId: string) {
  for (const listener of listeners) listener(undefined, callId)
}

/** The open permission ask about the call `callId`, read once when someone asks for it. */
export function askAbout(transcript: Transcript, callId: string): RequestId | undefined {
  for (const item of Object.values(transcript.entities))
    if (item.type === "ask" && !item.settled && item.ask.kind === "permission" && item.ask.toolCall.toolCallId === callId) return item.ask.requestId
  return undefined
}

/** The control focus lands on in an ask: its first choice, else whatever takes focus first. */
export function firstControl(ask: HTMLElement): HTMLElement | null {
  return ask.querySelector<HTMLElement>(`[${CHOICE_ATTRIBUTE}]:not([disabled])`) ?? ask.querySelector<HTMLElement>(FOCUSABLE)
}

/** Hears every `attend`, until the returned function is called. */
export function onAttend(listener: Listener): () => void {
  listeners.add(listener)
  return () => void listeners.delete(listener)
}

/** The attributes that let the digit `index + 1` pick a choice, for the first nine. */
export function choiceKey(index: number): Record<string, string> {
  if (index >= CHOICE_KEYS) return {}
  const key = String(index + 1)
  return { [CHOICE_ATTRIBUTE]: key, "aria-keyshortcuts": key }
}

/** The choice a key press inside `seat` picks: a bare digit, never one typed into a field. */
export function chosen(seat: HTMLElement, event: Pick<KeyboardEvent, "key" | "target" | "altKey" | "ctrlKey" | "metaKey" | "shiftKey">): HTMLElement | null {
  if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey || !/^[1-9]$/.test(event.key)) return null
  const target = event.target
  if (target instanceof HTMLElement && (target.isContentEditable || target.matches("input:not([type=radio]):not([type=checkbox]), textarea, select"))) return null
  return seat.querySelector<HTMLElement>(`[${CHOICE_ATTRIBUTE}="${event.key}"]:not([disabled])`)
}
