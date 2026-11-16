import type { RequestId, Transcript } from "@/chat/types"

type Listener = (requestId?: RequestId, callId?: string) => void

/** How many of an ask's choices a digit key picks, 1 to 9. */
const CHOICE_KEYS = 9
const CHOICE_ATTRIBUTE = "data-choice"
const FOCUSABLE = "input, textarea, select, button, a[href], [tabindex]:not([tabindex='-1'])"
const ACTION_ATTRIBUTE = "data-ask-action"
const NOTE_BOX_ATTRIBUTE = "data-ask-note"
const TEXT_FIELD = "input:not([type=radio]):not([type=checkbox]), textarea, select, [contenteditable]"

/** An ask's actions a key presses, by `event.code`, so a Mac's Option never
 * types a character instead. F2 and F4 work wherever the ask shows; the rest
 * only from inside the seat, where Alt+N is not New. */
export const ASK_KEYS = {
  about: { code: "F2", alt: false, label: "F2", shortcut: "F2" },
  later: { code: "F4", alt: false, label: "F4", shortcut: "F4" },
  note: { code: "KeyN", alt: true, label: "Alt+N", shortcut: "Alt+N" },
  stop: { code: "KeyS", alt: true, label: "Alt+S", shortcut: "Alt+S" },
  dismiss: { code: "Escape", alt: false, label: "Esc", shortcut: "Escape" },
} as const
export type AskAction = keyof typeof ASK_KEYS
const ANYWHERE: ReadonlySet<AskAction> = new Set(["about", "later"])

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

/** The attributes that let `action`'s key press a button. */
export function actionKey(action: AskAction): Record<string, string> {
  return { [ACTION_ATTRIBUTE]: action, "aria-keyshortcuts": ASK_KEYS[action].shortcut }
}

/** Marks the note box, where Esc closes the box rather than the ask. */
export const NOTE_BOX = { [NOTE_BOX_ATTRIBUTE]: "" }

type KeyPress = Pick<KeyboardEvent, "code" | "target" | "altKey" | "ctrlKey" | "metaKey" | "shiftKey" | "isComposing" | "repeat">

/** The action a key press asks of the shown ask, `inside` the seat or not.
 * On a Mac, Option+letter in a text field types a character instead. */
export function askAction(event: KeyPress, inside: boolean, mac: boolean): AskAction | null {
  if (event.isComposing || event.repeat || event.ctrlKey || event.metaKey || event.shiftKey) return null
  const action = (Object.keys(ASK_KEYS) as AskAction[]).find((each) => ASK_KEYS[each].code === event.code && ASK_KEYS[each].alt === event.altKey)
  if (action === undefined || (!inside && !ANYWHERE.has(action))) return null
  const target = event.target instanceof Element ? event.target : null
  const typing = target?.matches(TEXT_FIELD) ?? false
  if (ASK_KEYS[action].alt) return mac && typing ? null : action
  if (action !== "dismiss") return action
  if (target?.hasAttribute(NOTE_BOX_ATTRIBUTE)) return "note"
  return typing ? null : "dismiss"
}

/** The button of `ask` that `action` presses, when it offers one. */
export function actionButton(ask: HTMLElement, action: AskAction): HTMLElement | null {
  return ask.querySelector<HTMLElement>(`[${ACTION_ATTRIBUTE}="${action}"]:not(:disabled)`)
}
