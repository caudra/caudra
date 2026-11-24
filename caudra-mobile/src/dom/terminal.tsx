"use dom"

import { DomPage } from "~/dom/page"

import "@xterm/xterm/css/xterm.css"

import { useDOMImperativeHandle, type DOMImperativeFactory, type DOMProps } from "expo/dom"
import { KeyboardIcon, KeyboardOffIcon } from "lucide-react"
import { useEffect, useRef, useState, type PointerEvent, type Ref } from "react"

import { fromBase64 } from "@/lib/base64"
import type { TerminalSize } from "@/terminal/api"
import type { FileRef } from "@/terminal/file-links"
import type { Progress } from "@/terminal/signals"
import { PASTE } from "#web/terminal/clipboard"
import { APP_FN_KEY, APP_KEY_ROWS, HIDE_KEYBOARD, isLatch, SHOW_KEYBOARD, type AppKey, type KeyPress, type Latch } from "#web/terminal/extra-keys"
import type { TerminalNotification } from "#web/terminal/osc"
import { openTerminalSession, type TerminalSession } from "#web/terminal/session"
import { startKeyGesture, type KeyGesture, type KeyHold, type Schedule } from "~/terminal/key-gesture"
import { marksOf } from "~/terminal/output-batch"

const FONT_FAMILY = 'ui-monospace, "SF Mono", Menlo, Consolas, "Liberation Mono", "Droid Sans Mono", monospace'
const KEY_CLASS =
  "relative flex min-h-11 min-w-0 flex-1 basis-0 touch-none! items-center justify-center font-mono text-xs select-none active:bg-accent aria-pressed:bg-accent aria-pressed:text-accent-foreground data-locked:bg-primary data-locked:text-primary-foreground"
const SIDE_KEY_CLASS = "flex min-h-11 items-center justify-center px-3 font-mono text-xs hover:bg-accent [&_svg]:size-4"
const POPUP_HINT_CLASS = "pointer-events-none absolute bottom-2/3 left-full text-[0.625rem] leading-none text-muted-foreground"
const POPUP_CLASS =
  "pointer-events-none absolute bottom-full left-1/2 mb-1 min-w-full -translate-x-1/2 rounded-md border bg-popover px-3 py-2 text-center text-base whitespace-nowrap text-popover-foreground shadow-md"
const LOCKED = "locked"
const SCROLL_KEPT = { preventScroll: true }
const NO_KEYBOARD = "none"
const TEXT_KEYBOARD = "text"
const NOT_HELD = { held: false, locked: false }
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
  onTitle?: (title: string) => Promise<void>
  onCwd?: (path: string) => Promise<void>
  onNotify?: (notification: TerminalNotification) => Promise<void>
  onBell?: () => Promise<void>
  onProgress?: (progress: Progress | null) => Promise<void>
  onClipboard?: (text: string, source: "osc" | "selection") => Promise<void>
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
  const hold = (latch: Latch) => (down: boolean, locked: boolean) =>
    setHeld((latches) => (latches[latch].held === down && latches[latch].locked === locked ? latches : { ...latches, [latch]: { held: down, locked } }))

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
    }),
    []
  )

  useEffect(() => {
    const element = host.current
    if (element === null) return
    const session = openTerminalSession(element, { fontSize: latestFontSize.current, fontFamily: FONT_FAMILY, keyboardAppKeys: true, appearance: latestAppearance.current }, {
      input: (data, binary) => callbacks.current.onInput(data, binary),
      rtt: () => rtt.current,
      resize: (size) => void callbacks.current.onResize(size),
      fontSizeSettled: (size) => void callbacks.current.onFontSize(size),
      controlHeld: hold("Control"),
      altHeld: hold("Alt"),
      fnHeld: hold("Fn"),
      title: (title) => void callbacks.current.onTitle?.(title),
      cwd: (path) => void callbacks.current.onCwd?.(path),
      notify: (notification) => void callbacks.current.onNotify?.(notification),
      bell: () => void callbacks.current.onBell?.(),
      progress: (progress) => void callbacks.current.onProgress?.(progress),
      clipboard: (text, source) => void callbacks.current.onClipboard?.(text, source),
      openUrl: (url) => void callbacks.current.onOpenUrl?.(url),
      openFile: (file) => void callbacks.current.onOpenFile?.(file),
    })
    terminal.current = session
    keyboardGone()
    // The page losing the window, as the app leaves the screen, must not take the keyboard back with it
    // when the field regains the focus. The native side's word of it can come too late.
    const away = () => {
      if (latestWanted.current) keyboardGone()
    }
    window.addEventListener("blur", away)
    void callbacks.current.onReady()
    return () => {
      window.removeEventListener("blur", away)
      gesture.current?.keys.cancel()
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
      rows.replaceChildren(
        ...Array.from({ length: xterm.rows }, (_, y) => {
          const row = document.createElement("div")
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
  const askKeyboard = (keyboard: boolean) => {
    const textarea = field()
    if (!textarea) return
    want(keyboard)
    textarea.inputMode = keyboard ? TEXT_KEYBOARD : NO_KEYBOARD
    // Android reads the keyboard a field asks for only as it gains the focus.
    textarea.blur()
    if (keyboard) textarea.focus(SCROLL_KEPT)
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

  return (
    <DomPage dark={dark}>
      <div className="relative min-h-0 flex-1 touch-none overflow-hidden bg-background dark:bg-black" data-testid="terminal-screen">
        <div ref={host} className="absolute inset-1" />
        <div ref={mirror} className="pointer-events-none absolute inset-1 overflow-hidden whitespace-pre text-transparent select-none" />
      </div>
      <div role="group" aria-label="Terminal keys" className="relative z-10 flex shrink-0 border-t bg-background" onContextMenu={(event) => event.preventDefault()}>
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
        <div className="flex flex-col border-l">
          <button type="button" className={SIDE_KEY_CLASS} onPointerDown={(event) => event.preventDefault()} onClick={() => {
            void callbacks.current.onHaptic()
            void callbacks.current.onPaste()
          }}>
            {PASTE}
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
    </DomPage>
  )
}
