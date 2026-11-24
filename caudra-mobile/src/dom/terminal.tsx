"use dom"

import { DomPage } from "~/dom/page"

import "@xterm/xterm/css/xterm.css"

import { useDOMImperativeHandle, type DOMImperativeFactory, type DOMProps } from "expo/dom"
import { KeyboardIcon, KeyboardOffIcon, PencilLineIcon } from "lucide-react"
import { useEffect, useLayoutEffect, useRef, useState, type PointerEvent, type Ref } from "react"

import { fromBase64 } from "@/lib/base64"
import type { TerminalSize } from "@/terminal/api"
import type { FileRef } from "@/terminal/file-links"
import type { Progress } from "@/terminal/signals"
import { COPY, PASTE, SELECT_ALL } from "#web/terminal/clipboard"
import { APP_FN_KEY, APP_KEY_ROWS, HIDE_KEYBOARD, isLatch, SHOW_KEYBOARD, type AppKey, type KeyPress, type Latch } from "#web/terminal/extra-keys"
import { renderService } from "#web/terminal/measure"
import type { TerminalNotification } from "#web/terminal/osc"
import { openTerminalSession, type SelectionEnd, type TerminalSession } from "#web/terminal/session"
import type { Point } from "#web/terminal/touch"
import { composedSteps } from "~/terminal/compose"
import { startKeyGesture, type KeyGesture, type KeyHold, type Schedule } from "~/terminal/key-gesture"
import { marksOf } from "~/terminal/output-batch"
import { OPEN_LINK, selectedTarget } from "~/terminal/targets"

const FONT_FAMILY = 'ui-monospace, "SF Mono", Menlo, Consolas, "Liberation Mono", "Droid Sans Mono", monospace'
const KEY_CLASS =
  "relative flex min-h-11 min-w-0 flex-1 basis-0 touch-none! items-center justify-center font-mono text-xs select-none active:bg-accent aria-pressed:bg-accent aria-pressed:text-accent-foreground data-locked:bg-primary data-locked:text-primary-foreground"
const SIDE_KEY_CLASS = "flex min-h-11 items-center justify-center px-3 font-mono text-xs hover:bg-accent aria-pressed:bg-accent aria-pressed:text-accent-foreground [&_svg]:size-4"
const COMPOSE_FIELD_CLASS =
  "field-sizing-content max-h-28 min-h-11 min-w-0 flex-1 resize-none rounded-md border border-input bg-transparent px-2 py-3 font-mono text-sm outline-none placeholder:text-muted-foreground focus-visible:border-ring"
const COMPOSE_ACTION_CLASS = "flex min-h-11 items-center justify-center rounded-md px-3 text-sm hover:bg-accent active:bg-accent"
const POPUP_HINT_CLASS = "pointer-events-none absolute bottom-2/3 left-full text-[0.625rem] leading-none text-muted-foreground"
const POPUP_CLASS =
  "pointer-events-none absolute bottom-full left-1/2 mb-1 min-w-full -translate-x-1/2 rounded-md border bg-popover px-3 py-2 text-center text-base whitespace-nowrap text-popover-foreground shadow-md"
const LOCKED = "locked"
const SCROLL_KEPT = { preventScroll: true }
const NO_KEYBOARD = "none"
const TEXT_KEYBOARD = "text"
const NOT_HELD = { held: false, locked: false }
const COMPOSE = "Compose"
const COMPOSE_FIELD = "Text for the terminal"
/** Insert types the compose field's text into the terminal, and Send presses Enter after it. */
const COMPOSE_ACTIONS = [{ label: "Insert", enter: false }, { label: "Send", enter: true }]
const ENTER_KEY = "Enter"
const SEND_HINT = "send"
const SELECTION = "Selection"
const OPEN_FILE = "Open file"
const SELECTION_BAR_CLASS = "pointer-events-auto absolute left-1/2 flex -translate-x-1/2 overflow-hidden rounded-md border bg-popover text-popover-foreground shadow-md"
const SELECTION_ACTION_CLASS = "flex min-h-11 items-center px-3 text-sm whitespace-nowrap active:bg-accent"
const HANDLE_CLASS = "pointer-events-auto absolute size-11 touch-none"
const HANDLE_DROP_CLASS = "absolute top-0 size-5 rounded-full bg-primary"
/** A handle's touch target, which hangs below the selection's end, as wide and tall as its class's `size-11`. */
const HANDLE_PX = 44
/** Room the selection's bar takes, with its gap to the selection. */
const BAR_SPACE_PX = 52
/** The rows while volume up holds Fn, which shows beside the other latches until the next key. */
const FN_ROWS = APP_KEY_ROWS.map((row) => row.flatMap((entry) => (latchOf(entry) === "Alt" ? [entry, APP_FN_KEY] : [entry])))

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

/** Where the selection's handles and bar show inside the screen: the bottom left of its first cell, the bottom right of its last. */
interface SelectionMarks {
  start: Point
  end: Point
  barTop: number
}

function sameMarks(one: SelectionMarks | null, other: SelectionMarks | null): boolean {
  return one === other || (one !== null && other !== null && one.start.x === other.start.x && one.start.y === other.start.y && one.end.x === other.end.x && one.end.y === other.end.y && one.barTop === other.barTop)
}

/** The bar goes above the selection where it fits, else below its end handle, and always inside the screen. */
function barTop(top: number, endBottom: number, height: number): number {
  const above = top - BAR_SPACE_PX
  return Math.min(Math.max(above >= 0 ? above : endBottom + HANDLE_PX, 0), Math.max(height - BAR_SPACE_PX, 0))
}

function isCount(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0
}

export interface TerminalHandle extends DOMImperativeFactory {
  /** Draws output number `write` of the stream, base64 encoded, acting on each of `marks` at its
   * byte, and calls `onDrawn(write)` once drawn. The bridge types arguments only as JSON, so they
   * are checked. */
  write: (write: unknown, output: unknown, marks: unknown) => void
  /** Clears the screen and its scrollback, before a new stream replays the terminal, and keeps
   * the replay's side effects quiet until its live mark. */
  reset: () => void
  /** The link's smoothed round trip in milliseconds, or null before it measured one. */
  setRtt: (srtt: unknown) => void
  /** Pastes `text` as the keyboard would, bracketed when the program asked for it. */
  paste: (text: unknown) => void
  /** Whether the system shows its keyboard over the screen, so the keyboard button offers to hide
   * one a keyboard app raised itself, as for a hardware keyboard's typing. Once it goes (Back, its
   * own hide key, the screen leaving sight) the screen asks for none again. */
  setKeyboard: (shown: unknown) => void
  /** Holds `key`, Ctrl or Fn, for the next key, or lets it go, as the volume keys do. */
  latch: (key: unknown) => void
  /** Fills the compose field with the draft the app kept for this terminal. */
  restoreDraft: (text: unknown) => void
}

/**
 * The app streams output into the screen and sends on what is typed, so the socket stays on the
 * native side, where it carries the server's origin.
 */
export default function TerminalDom({
  ref,
  fontSize,
  dark,
  mirrorRows,
  ...props
}: {
  ref: Ref<TerminalHandle>
  fontSize: number
  dark: boolean
  /** Mirrors the shown rows as transparent text, which is how a test reads them. xterm's screen
   * reader mode would too, but then ignores a keyboard app's input events. */
  mirrorRows: boolean
  /** The screen is open and takes output: from the start of the stream after a reload. */
  onReady: () => Promise<void>
  /** Typed text, or with `binary` one byte per character. Return the link's input sequence for local echo. */
  onInput: (data: string, binary: boolean) => Promise<number | null | void>
  onResize: (size: TerminalSize) => Promise<void>
  onDrawn: (write: number) => Promise<void>
  /** A pinch settled on a new font size. */
  onFontSize: (size: number) => Promise<void>
  /** The Paste key: the app reads its clipboard and hands the text to `paste`. */
  onPaste: () => Promise<void>
  /** A key on the row was pressed, for a haptic tap. */
  onHaptic: () => Promise<void>
  /** The compose field's text changed, for the app to keep across reloads. */
  onDraft: (text: string) => Promise<void>
  onTitle?: (title: string) => Promise<void>
  onCwd?: (path: string) => Promise<void>
  onNotify?: (notification: TerminalNotification) => Promise<void>
  onBell?: () => Promise<void>
  onProgress?: (progress: Progress | null) => Promise<void>
  onClipboard?: (text: string, source: "osc" | "selection") => Promise<void>
  /** A program asked for the clipboard's text: the app answers it, or `null` to leave the program unanswered. */
  onClipboardRead?: () => Promise<string | null>
  onOpenUrl?: (url: string) => Promise<void>
  onOpenFile?: (file: FileRef) => Promise<void>
  dom?: DOMProps
}) {
  const host = useRef<HTMLDivElement>(null)
  const mirror = useRef<HTMLDivElement>(null)
  const terminal = useRef<TerminalSession | null>(null)
  const rtt = useRef<number | null>(null)
  const latestFontSize = useRef(fontSize)
  const appearance = dark ? "dark" : "light"
  const latestAppearance = useRef<typeof appearance>(appearance)
  useEffect(() => {
    latestAppearance.current = appearance
    terminal.current?.setAppearance(appearance)
  }, [appearance])
  const callbacks = useRef(props)
  callbacks.current = props
  const [held, setHeld] = useState<Record<Latch, typeof NOT_HELD>>({ Control: NOT_HELD, Alt: NOT_HELD, Fn: NOT_HELD })
  const [popupOf, setPopupOf] = useState<string | null>(null)
  const gesture = useRef<{ pointer: number; startY: number; keys: KeyGesture } | null>(null)
  // Whether the on-screen keyboard is up by the person's or a keyboard app's choice. Every tap focuses the
  // field, which keeps the focus for a hardware keyboard and the extra keys, but asks for no on-screen
  // keyboard until the keyboard button.
  const [wanted, setWanted] = useState(false)
  const latestWanted = useRef(false)
  const want = (keyboard: boolean) => {
    latestWanted.current = keyboard
    setWanted(keyboard)
  }
  const keyboardGone = () => {
    const textarea = terminal.current?.xterm.textarea
    if (textarea) textarea.inputMode = NO_KEYBOARD
    want(false)
  }
  // A field of its own, outside xterm, where the keyboard app may correct, suggest, glide and dictate.
  const composeField = useRef<HTMLTextAreaElement>(null)
  const [composing, setComposing] = useState(false)
  const [draft, setDraft] = useState("")
  const keyboardBeforeCompose = useRef(false)
  const hold = (latch: Latch) => (down: boolean, locked: boolean) =>
    setHeld((latches) => (latches[latch].held === down && latches[latch].locked === locked ? latches : { ...latches, [latch]: { held: down, locked } }))
  const screenFrame = useRef<HTMLDivElement>(null)
  const [selectionMarks, setSelectionMarks] = useState<SelectionMarks | null>(null)
  const [selectionTarget, setSelectionTarget] = useState<ReturnType<typeof selectedTarget>>(null)
  // The finger on a selection handle, and how far the middle of the cell the handle holds is from it.
  const handleDrag = useRef<{ pointer: number; grab: Point } | null>(null)

  useDOMImperativeHandle(
    ref,
    () => ({
      write: (write, output, marks) => {
        if (!isCount(write) || typeof output !== "string") return
        const bytes = fromBase64(output)
        terminal.current?.write(bytes, () => void callbacks.current.onDrawn(write), marksOf(marks, bytes.length))
      },
      reset: () => {
        rtt.current = null
        terminal.current?.reset()
      },
      setRtt: (srtt) => {
        if (srtt === null || (typeof srtt === "number" && Number.isFinite(srtt) && srtt >= 0)) rtt.current = srtt
      },
      paste: (text) => {
        if (typeof text === "string" && text !== "") terminal.current?.xterm.paste(text)
      },
      setKeyboard: (shown) => {
        if (shown === false) keyboardGone()
        else if (shown === true) want(true)
      },
      latch: (key) => {
        if (isLatch(key)) terminal.current?.press(key)
      },
      restoreDraft: (text) => {
        if (typeof text === "string") setDraft(text)
      },
    }),
    []
  )

  useEffect(() => {
    const element = host.current
    if (element === null) return
    const session = openTerminalSession(element, { fontSize: latestFontSize.current, fontFamily: FONT_FAMILY, keyboardAppKeys: true, touchSelects: true, appearance: latestAppearance.current }, {
      input: (data, binary) => callbacks.current.onInput(data, binary),
      rtt: () => rtt.current,
      resize: (size) => void callbacks.current.onResize(size),
      fontSizeSettled: (size) => void callbacks.current.onFontSize(size),
      controlHeld: hold("Control"),
      altHeld: hold("Alt"),
      fnHeld: hold("Fn"),
      selectionStarted: () => void callbacks.current.onHaptic(),
      title: (title) => void callbacks.current.onTitle?.(title),
      cwd: (path) => void callbacks.current.onCwd?.(path),
      notify: (notification) => void callbacks.current.onNotify?.(notification),
      bell: () => void callbacks.current.onBell?.(),
      progress: (progress) => void callbacks.current.onProgress?.(progress),
      // A selection copies only from its Copy button.
      clipboard: (text, source) => {
        if (source === "osc") void callbacks.current.onClipboard?.(text, source)
      },
      clipboardRead: async () => (await callbacks.current.onClipboardRead?.()) ?? null,
      openUrl: (url) => void callbacks.current.onOpenUrl?.(url),
      openFile: (file) => void callbacks.current.onOpenFile?.(file),
    })
    terminal.current = session
    keyboardGone()
    const placeSelection = () => {
      const cells = session.selectionCells()
      const frame = screenFrame.current?.getBoundingClientRect()
      const next = cells && frame
        ? {
            start: { x: cells.first.left - frame.left, y: cells.first.bottom - frame.top },
            end: { x: cells.last.right - frame.left, y: cells.last.bottom - frame.top },
            barTop: barTop(cells.first.top - frame.top, cells.last.bottom - frame.top, frame.height),
          }
        : null
      setSelectionMarks((shown) => (sameMarks(shown, next) ? shown : next))
    }
    const selectionWatch = [
      session.xterm.onSelectionChange(() => {
        placeSelection()
        setSelectionTarget(selectedTarget(session.xterm.getSelection()))
      }),
      session.xterm.onRender(placeSelection),
      session.xterm.onScroll(placeSelection),
    ]
    // The page losing the window, as the app leaves the screen, must not take the keyboard back with it
    // when the field regains the focus. The native side's word of it can come too late.
    const away = () => {
      if (!latestWanted.current) return
      keyboardGone()
      composeField.current?.blur()
    }
    window.addEventListener("blur", away)
    void callbacks.current.onReady()
    return () => {
      window.removeEventListener("blur", away)
      gesture.current?.keys.cancel()
      for (const watch of selectionWatch) watch.dispose()
      terminal.current = null
      session.dispose()
    }
  }, [])

  useEffect(() => {
    const xterm = terminal.current?.xterm
    const rows = mirror.current
    if (!mirrorRows || !xterm || !rows) return
    const copy = () => {
      const buffer = xterm.buffer.active
      const height = renderService(xterm).dimensions?.css.cell.height
      rows.replaceChildren(
        ...Array.from({ length: xterm.rows }, (_, y) => {
          const row = document.createElement("div")
          // A test presses a row's middle, which is where xterm draws it only at xterm's row height.
          if (height) row.style.height = `${height}px`
          row.textContent = buffer.getLine(buffer.viewportY + y)?.translateToString(true) ?? ""
          return row
        })
      )
    }
    copy()
    const rendered = xterm.onRender(copy)
    return () => {
      rendered.dispose()
      rows.replaceChildren()
    }
  }, [mirrorRows])

  useEffect(() => {
    latestFontSize.current = fontSize
    terminal.current?.setFontSize(fontSize)
  }, [fontSize])

  const field = () => terminal.current?.xterm.textarea
  /** Raises or lowers the keyboard for the open compose field, else for the terminal. */
  const askKeyboard = (keyboard: boolean, composed = composing) => {
    const textarea = field()
    if (!textarea) return
    want(keyboard)
    textarea.inputMode = keyboard && !composed ? TEXT_KEYBOARD : NO_KEYBOARD
    const typed = composed ? composeField.current : textarea
    // Android reads the keyboard a field asks for only as it gains the focus.
    typed?.blur()
    if (keyboard) typed?.focus(SCROLL_KEPT)
  }

  // Focused as the tap that opened it commits, so the keyboard comes up for it.
  useLayoutEffect(() => {
    if (composing) composeField.current?.focus(SCROLL_KEPT)
  }, [composing])
  const editDraft = (text: string) => {
    setDraft(text)
    void callbacks.current.onDraft(text)
  }
  const openCompose = () => {
    keyboardBeforeCompose.current = field()?.inputMode === TEXT_KEYBOARD
    setComposing(true)
  }
  /** Hands the keyboard back to the terminal if it was up for the terminal and still is, else lowers it. Focusing
   * the terminal's field instead would keep the keyboard up, as a field that asks for none hides no keyboard. */
  const closeCompose = () => {
    const keyboard = keyboardBeforeCompose.current && latestWanted.current
    composeField.current?.blur()
    setComposing(false)
    if (keyboard) askKeyboard(true, false)
    else keyboardGone()
  }
  /** Types the field's text into the terminal, then Enter when `enter`, and empties the field. */
  const submit = (enter: boolean) => {
    const session = terminal.current
    const text = composeField.current?.value
    if (!session || text === undefined) return
    for (const step of composedSteps(text, enter)) {
      if ("paste" in step) session.xterm.paste(step.paste)
      else session.type(step.type)
    }
    editDraft("")
  }

  const send = (press: KeyPress) => {
    const session = terminal.current
    if (!session) return
    if ("key" in press) session.press(press.key)
    else if ("text" in press) session.type(press.text)
    else session.jumpPrompt(press.prompt)
  }
  const keyDown = (entry: AppKey, event: PointerEvent<HTMLButtonElement>) => {
    event.preventDefault()
    event.currentTarget.setPointerCapture(event.pointerId)
    gesture.current?.keys.cancel()
    void callbacks.current.onHaptic()
    const { press, popup, name } = entry
    const latch = latchOf(entry)
    const keys = startKeyGesture(holdOf(entry), popup !== undefined, {
      press: () => send(press),
      pressPopup: () => {
        if (popup) send(popup.press)
      },
      lock: () => {
        if (latch === null) return
        void callbacks.current.onHaptic()
        terminal.current?.lock(latch)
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

  const grabHandle = (end: SelectionEnd, event: PointerEvent<HTMLDivElement>) => {
    event.preventDefault()
    const session = terminal.current
    const cells = session?.selectionCells()
    if (!session || !cells) return
    event.currentTarget.setPointerCapture(event.pointerId)
    session.grabSelection(end)
    const cell = end === "start" ? cells.first : cells.last
    handleDrag.current = { pointer: event.pointerId, grab: { x: (cell.left + cell.right) / 2 - event.clientX, y: (cell.top + cell.bottom) / 2 - event.clientY } }
  }
  const dragHandle = (event: PointerEvent) => {
    const drag = handleDrag.current
    if (drag?.pointer === event.pointerId) terminal.current?.dragSelection({ x: event.clientX + drag.grab.x, y: event.clientY + drag.grab.y })
  }
  const dropHandle = (event: PointerEvent) => {
    if (handleDrag.current?.pointer === event.pointerId) handleDrag.current = null
  }
  const clearSelection = () => terminal.current?.xterm.clearSelection()
  const selectionActions = [
    {
      label: COPY,
      act: () => {
        const text = terminal.current?.xterm.getSelection()
        if (text) void callbacks.current.onClipboard?.(text, "selection")
        clearSelection()
      },
    },
    {
      label: PASTE,
      act: () => {
        clearSelection()
        void callbacks.current.onPaste()
      },
    },
    { label: SELECT_ALL, act: () => terminal.current?.xterm.selectAll() },
    ...(selectionTarget === null
      ? []
      : [
          {
            label: "url" in selectionTarget ? OPEN_LINK : OPEN_FILE,
            act: () => {
              if ("url" in selectionTarget) void callbacks.current.onOpenUrl?.(selectionTarget.url)
              else void callbacks.current.onOpenFile?.(selectionTarget.file)
              clearSelection()
            },
          },
        ]),
  ]

  return (
    <DomPage dark={dark}>
      <div ref={screenFrame} className="relative min-h-0 flex-1 touch-none overflow-hidden bg-background dark:bg-black" data-testid="terminal-screen">
        <div ref={host} className="absolute inset-1" />
        <div ref={mirror} className="pointer-events-none absolute inset-1 overflow-hidden whitespace-pre text-transparent select-none" />
        {/* Always there: the WebView's Android accessibility tree misses an element added beside the others later. */}
        <div role="group" aria-label={SELECTION} className="pointer-events-none absolute inset-0">
          {selectionMarks && (
            <>
              {(["start", "end"] as const).map((end) => (
                <div
                  key={end}
                  aria-hidden
                  className={HANDLE_CLASS}
                  style={{ left: end === "start" ? selectionMarks.start.x - HANDLE_PX : selectionMarks.end.x, top: selectionMarks[end].y }}
                  onPointerDown={(event) => grabHandle(end, event)}
                  onPointerMove={dragHandle}
                  onPointerUp={dropHandle}
                  onPointerCancel={dropHandle}
                  onLostPointerCapture={dropHandle}
                >
                  <span className={`${HANDLE_DROP_CLASS} ${end === "start" ? "right-0 rounded-tr-none" : "left-0 rounded-tl-none"}`} />
                </div>
              ))}
              <div className={SELECTION_BAR_CLASS} style={{ top: selectionMarks.barTop }}>
                {selectionActions.map(({ label, act }) => (
                  <button
                    key={label}
                    type="button"
                    className={SELECTION_ACTION_CLASS}
                    onPointerDown={(event) => event.preventDefault()}
                    onClick={() => {
                      void callbacks.current.onHaptic()
                      act()
                    }}
                  >
                    {label}
                  </button>
                ))}
              </div>
            </>
          )}
        </div>
      </div>
      <div role="group" aria-label="Terminal keys" className="relative z-10 flex shrink-0 flex-col border-t bg-background">
        {/* Inside the group: the WebView's Android accessibility tree never shows an element added beside it, so
            TalkBack and Maestro would miss the field. */}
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
              onChange={(event) => editDraft(event.target.value)}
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
                onPointerDown={(event) => event.preventDefault()}
                onClick={() => {
                  void callbacks.current.onHaptic()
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
                      // A screen reader's activation clicks with no pointer. A finger's click follows its gesture.
                      onClick={(event) => {
                        if (!(event.nativeEvent as { pointerType?: string }).pointerType) send(entry.press)
                      }}
                    >
                      <span className="relative">
                        {entry.label}
                        {entry.popup && <span aria-hidden className={POPUP_HINT_CLASS}>{entry.popup.label}</span>}
                      </span>
                      {entry.popup && popupOf === entry.name && <span aria-hidden className={POPUP_CLASS}>{entry.popup.label}</span>}
                    </button>
                  )
                })}
              </div>
            ))}
          </div>
          <div className="grid grid-cols-2 border-l">
            <button type="button" className={`col-span-2 ${SIDE_KEY_CLASS}`} onPointerDown={(event) => event.preventDefault()} onClick={() => {
              void callbacks.current.onHaptic()
              void callbacks.current.onPaste()
            }}>
              {PASTE}
            </button>
            <button
              type="button"
              aria-label={COMPOSE}
              aria-pressed={composing}
              className={SIDE_KEY_CLASS}
              onPointerDown={(event) => event.preventDefault()}
              onClick={() => (composing ? closeCompose() : openCompose())}
            >
              <PencilLineIcon />
            </button>
            <button
              type="button"
              aria-label={wanted ? HIDE_KEYBOARD : SHOW_KEYBOARD}
              data-testid="terminal-keyboard"
              className={SIDE_KEY_CLASS}
              onPointerDown={(event) => event.preventDefault()}
              onClick={() => askKeyboard(!wanted)}
            >
              {wanted ? <KeyboardOffIcon /> : <KeyboardIcon />}
            </button>
          </div>
        </div>
      </div>
    </DomPage>
  )
}
