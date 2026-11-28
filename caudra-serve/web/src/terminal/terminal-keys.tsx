import { ClipboardPasteIcon, CornerDownLeftIcon, KeyboardIcon, KeyboardOffIcon, PencilLineIcon } from "lucide-react"
import { useEffect, useLayoutEffect, useRef, useState, type PointerEvent, type RefObject } from "react"

import { PASTE } from "#web/terminal/clipboard"
import { composedSteps, ENTER } from "#web/terminal/compose"
import { APP_FN_KEY, APP_KEY_ROWS, HIDE_KEYBOARD, isLatch, SHOW_KEYBOARD, type AppKey, type KeyPress, type Latch } from "#web/terminal/extra-keys"
import { startKeyGesture, type KeyGesture, type KeyHold, type Schedule } from "#web/terminal/key-gesture"
import { pointerless } from "#web/terminal/selection-overlay"
import type { TerminalSession } from "#web/terminal/session"

const KEY_CLASS =
  "relative flex min-h-11 min-w-0 flex-1 basis-0 touch-none! items-center justify-center font-mono text-xs select-none focus-visible:outline-2 focus-visible:outline-ring active:bg-accent aria-pressed:bg-accent aria-pressed:text-accent-foreground data-locked:bg-primary data-locked:text-primary-foreground"
const SIDE_KEY_CLASS =
  "flex min-h-11 items-center justify-center px-3 font-mono text-xs hover:bg-accent focus-visible:outline-2 focus-visible:outline-ring aria-pressed:bg-accent aria-pressed:text-accent-foreground [&_svg]:size-4"
const COMPOSE_FIELD_CLASS =
  "field-sizing-content max-h-28 min-h-11 min-w-0 flex-1 resize-none rounded-md border border-input bg-transparent px-2 py-3 font-mono text-sm outline-none placeholder:text-muted-foreground focus-visible:border-ring"
const COMPOSE_ACTION_CLASS = "flex min-h-11 items-center justify-center rounded-md px-3 text-sm hover:bg-accent active:bg-accent"
const POPUP_HINT_CLASS = "pointer-events-none absolute top-1 right-1 text-[0.625rem] leading-none text-muted-foreground"
const POPUP_CLASS =
  "pointer-events-none absolute bottom-full left-1/2 mb-1 min-w-full -translate-x-1/2 rounded-md border bg-popover px-3 py-2 text-center text-base whitespace-nowrap text-popover-foreground shadow-md"
const LOCKED = "locked"
const SCROLL_KEPT = { preventScroll: true }
const ENTER_KEY = "Enter"
export const ENTER_LABEL = "Enter"
export const COMPOSE = "Compose"
export const COMPOSE_FIELD = "Text for the terminal"
/** Insert types the compose field's text into the terminal, and Send presses Enter after it. */
export const COMPOSE_ACTIONS = [{ label: "Insert", enter: false }, { label: "Send", enter: true }]
const SEND_HINT = "send"
const NOT_HELD = { held: false, locked: false }
/** The rows while volume up holds Fn, which shows beside the other latches until the next key. */
const FN_ROWS = APP_KEY_ROWS.map((row) => row.flatMap((entry) => (latchOf(entry) === "Alt" ? [entry, APP_FN_KEY] : [entry])))

export type Held = Record<Latch, typeof NOT_HELD>

export const NOTHING_HELD: Held = { Control: NOT_HELD, Alt: NOT_HELD, Fn: NOT_HELD }

/** `latches` with `latch` held down or let go, and locked or not, as the session reports it. */
export function withHeld(latches: Held, latch: Latch, held: boolean, locked: boolean): Held {
  return latches[latch].held === held && latches[latch].locked === locked ? latches : { ...latches, [latch]: { held, locked } }
}

function latchOf({ press }: AppKey): Latch | null {
  return "key" in press && isLatch(press.key) ? press.key : null
}

function holdOf(entry: AppKey): KeyHold {
  if (latchOf(entry) !== null) return "lock"
  return entry.repeats ? "repeat" : "none"
}

const schedule: Schedule = (ms, fire) => {
  const timer = window.setTimeout(fire, ms)
  return () => window.clearTimeout(timer)
}

/** Ignores the pointer's press, so the focus, and the keyboard up for it, stays where it was. */
function keepFocus(event: PointerEvent) {
  event.preventDefault()
}

/**
 * The keys a touch keyboard lacks, after Termux's, under a terminal: two rows where a swipe up sends a key's second
 * label and holding repeats it or locks a latch, then Paste, Enter, Compose and the keyboard button beside them.
 * Compose opens a field above the rows, where the keyboard app may correct, suggest, glide and dictate.
 */
export function TerminalKeys({
  session,
  held,
  keyboardShown,
  onKeyboard,
  onPaste,
  composing,
  onCompose,
  composeField,
  draft,
  onDraft,
  onKey,
  onPointerless,
}: {
  session: TerminalSession | null
  held: Held
  keyboardShown: boolean
  onKeyboard: () => void
  onPaste: () => void
  composing: boolean
  onCompose: (open: boolean) => void
  composeField: RefObject<HTMLTextAreaElement | null>
  draft: string
  onDraft: (text: string) => void
  /** A key went down or a side key was pressed, for a haptic tap. */
  onKey?: () => void
  /** A key was pressed from a keyboard rather than a pointer. */
  onPointerless?: () => void
}) {
  const [popupOf, setPopupOf] = useState<string | null>(null)
  const gesture = useRef<{ pointer: number; startY: number; keys: KeyGesture } | null>(null)
  useEffect(() => () => gesture.current?.keys.cancel(), [])

  // Focused as the tap that opened it commits, so the keyboard comes up for it.
  useLayoutEffect(() => {
    if (composing) composeField.current?.focus(SCROLL_KEPT)
  }, [composing, composeField])

  /** Types the field's text into the terminal, then Enter when `enter`, and empties the field. */
  const submit = (enter: boolean) => {
    if (!session) return
    for (const step of composedSteps(draft, enter)) {
      if ("paste" in step) session.xterm.paste(step.paste)
      else session.type(step.type)
    }
    onDraft("")
  }
  const send = (press: KeyPress) => {
    if (!session) return
    if ("key" in press) session.press(press.key)
    else if ("text" in press) session.type(press.text)
    else session.jumpPrompt(press.prompt)
  }
  const keyDown = (entry: AppKey, event: PointerEvent<HTMLButtonElement>) => {
    event.preventDefault()
    event.currentTarget.setPointerCapture(event.pointerId)
    gesture.current?.keys.cancel()
    onKey?.()
    const { press, popup, name } = entry
    const latch = latchOf(entry)
    const keys = startKeyGesture(holdOf(entry), popup !== undefined, {
      press: () => send(press),
      pressPopup: () => {
        if (popup) send(popup.press)
      },
      lock: () => {
        if (latch === null) return
        onKey?.()
        session?.lock(latch)
      },
      showPopup: (shown) => setPopupOf(shown ? name : null),
    }, schedule)
    gesture.current = { pointer: event.pointerId, startY: event.clientY, keys }
  }
  /** Ends the gesture of the finger that left the key: lifted, or taken by the system. */
  const keyUp = (event: PointerEvent, lifted: boolean) => {
    const current = gesture.current
    if (current?.pointer !== event.pointerId) return
    gesture.current = null
    if (lifted) current.keys.release()
    else current.keys.cancel()
  }

  return (
    <div role="group" aria-label="Terminal keys" className="relative z-10 flex shrink-0 flex-col border-t bg-background" data-keeps-keyboard>
      {/* Inside the group: the app's WebView never shows an element added beside it in its Android accessibility tree,
          so TalkBack and Maestro would miss the field. */}
      {composing && (
        <div className="flex items-end gap-1 border-b p-1">
          <textarea
            ref={composeField}
            aria-label={COMPOSE_FIELD}
            placeholder={COMPOSE_FIELD}
            rows={1}
            value={draft}
            enterKeyHint={SEND_HINT}
            autoCapitalize="off"
            autoCorrect="on"
            spellCheck
            className={COMPOSE_FIELD_CLASS}
            onChange={(event) => onDraft(event.target.value)}
            // A hardware keyboard's Shift+Enter starts a new line.
            onKeyDown={(event) => {
              if (event.key !== ENTER_KEY || event.shiftKey || event.nativeEvent.isComposing) return
              event.preventDefault()
              submit(true)
            }}
          />
          {COMPOSE_ACTIONS.map(({ label, enter }) => (
            <button
              key={label}
              type="button"
              className={COMPOSE_ACTION_CLASS}
              onPointerDown={keepFocus}
              onClick={() => {
                onKey?.()
                submit(enter)
              }}
            >
              {label}
            </button>
          ))}
        </div>
      )}
      <div className="flex" onContextMenu={(event) => event.preventDefault()}>
        <div className="flex min-w-0 flex-1 flex-col">
          {(held.Fn.held ? FN_ROWS : APP_KEY_ROWS).map((row, index) => (
            <div key={index} className="flex">
              {row.map((entry) => {
                const latch = latchOf(entry)
                const { held: pressed, locked } = latch === null ? NOT_HELD : held[latch]
                return (
                  <button
                    key={entry.name}
                    type="button"
                    aria-label={locked ? `${entry.name} ${LOCKED}` : entry.name}
                    aria-pressed={latch === null ? undefined : pressed}
                    data-locked={locked || undefined}
                    className={KEY_CLASS}
                    onPointerDown={(event) => keyDown(entry, event)}
                    onPointerMove={(event) => {
                      const current = gesture.current
                      if (current?.pointer === event.pointerId) current.keys.move(current.startY - event.clientY)
                    }}
                    onPointerUp={(event) => keyUp(event, true)}
                    onPointerCancel={(event) => keyUp(event, false)}
                    onLostPointerCapture={(event) => keyUp(event, false)}
                    onClick={(event) => {
                      if (!pointerless(event)) return
                      send(entry.press)
                      onPointerless?.()
                    }}
                  >
                    {entry.label}
                    {entry.popup && <span aria-hidden className={POPUP_HINT_CLASS}>{entry.popup.label}</span>}
                    {entry.popup && popupOf === entry.name && <span aria-hidden className={POPUP_CLASS}>{entry.popup.label}</span>}
                  </button>
                )
              })}
            </div>
          ))}
        </div>
        <div className="grid grid-cols-2 border-l">
          <button
            type="button"
            aria-label={PASTE}
            title={PASTE}
            className={SIDE_KEY_CLASS}
            onPointerDown={keepFocus}
            onClick={() => {
              onKey?.()
              onPaste()
            }}
          >
            <ClipboardPasteIcon />
          </button>
          <button
            type="button"
            aria-label={ENTER_LABEL}
            title={ENTER_LABEL}
            className={SIDE_KEY_CLASS}
            onPointerDown={keepFocus}
            onClick={(event) => {
              onKey?.()
              session?.type(ENTER)
              if (pointerless(event)) onPointerless?.()
            }}
          >
            <CornerDownLeftIcon />
          </button>
          <button
            type="button"
            aria-label={COMPOSE}
            title={COMPOSE}
            aria-pressed={composing}
            className={SIDE_KEY_CLASS}
            onPointerDown={keepFocus}
            onClick={() => onCompose(!composing)}
          >
            <PencilLineIcon />
          </button>
          <button
            type="button"
            aria-label={keyboardShown ? HIDE_KEYBOARD : SHOW_KEYBOARD}
            title={keyboardShown ? HIDE_KEYBOARD : SHOW_KEYBOARD}
            data-testid="terminal-keyboard"
            className={SIDE_KEY_CLASS}
            onPointerDown={keepFocus}
            onClick={onKeyboard}
          >
            {keyboardShown ? <KeyboardOffIcon /> : <KeyboardIcon />}
          </button>
        </div>
      </div>
    </div>
  )
}
