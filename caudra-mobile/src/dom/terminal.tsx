"use dom"

import { DomPage } from "~/dom/page"

import "@xterm/xterm/css/xterm.css"

import { useDOMImperativeHandle, type DOMImperativeFactory, type DOMProps } from "expo/dom"
import { KeyboardIcon, KeyboardOffIcon } from "lucide-react"
import { useEffect, useRef, useState, type Ref } from "react"

import { fromBase64 } from "@/lib/base64"
import type { TerminalSize } from "@/terminal/api"
import type { FileRef } from "@/terminal/file-links"
import type { Progress } from "@/terminal/signals"
import { PASTE } from "#web/terminal/clipboard"
import { APP_KEY_ROW, HIDE_KEYBOARD, SHOW_KEYBOARD, type Latch } from "#web/terminal/extra-keys"
import type { TerminalNotification } from "#web/terminal/osc"
import { openTerminalSession, type TerminalSession } from "#web/terminal/session"
import { marksOf } from "~/terminal/output-batch"

const FONT_FAMILY = 'ui-monospace, "SF Mono", Menlo, Consolas, "Liberation Mono", "Droid Sans Mono", monospace'
const KEY_CLASS = "min-h-11 min-w-11 shrink-0 px-3 font-mono text-xs hover:bg-accent aria-pressed:bg-accent aria-pressed:text-accent-foreground"
const SCROLL_KEPT = { preventScroll: true }
const NO_KEYBOARD = "none"
const TEXT_KEYBOARD = "text"
const LATCHES = new Set<unknown>(["Control", "Alt", "Fn"] satisfies Latch[])
/** The row while volume up holds Fn, which shows beside the other latches until the next key. */
const FN_ROW = APP_KEY_ROW.flatMap((entry) => (entry.key === "Alt" ? [entry, { key: "Fn" as const, label: "Fn", name: "Function" }] : [entry]))

function isLatch(key: unknown): key is Latch {
  return LATCHES.has(key)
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
  const [held, setHeld] = useState<Record<Latch, boolean>>({ Control: false, Alt: false, Fn: false })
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
  const hold = (latch: Latch, down: boolean) => setHeld((latches) => (latches[latch] === down ? latches : { ...latches, [latch]: down }))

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
      controlHeld: (down) => hold("Control", down),
      altHeld: (down) => hold("Alt", down),
      fnHeld: (down) => hold("Fn", down),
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

  return (
    <DomPage dark={dark}>
      <div className="relative min-h-0 flex-1 touch-none overflow-hidden bg-background dark:bg-black" data-testid="terminal-screen">
        <div ref={host} className="absolute inset-1" />
        <div ref={mirror} className="pointer-events-none absolute inset-1 overflow-hidden whitespace-pre text-transparent select-none" />
      </div>
      <div role="group" aria-label="Terminal keys" className="flex shrink-0 overflow-x-auto border-t bg-background">
        {(held.Fn ? FN_ROW : APP_KEY_ROW).map(({ key, label, name }) => (
          <button
            key={key}
            type="button"
            aria-label={name}
            aria-pressed={isLatch(key) ? held[key] : undefined}
            className={KEY_CLASS}
            onPointerDown={(event) => event.preventDefault()}
            onClick={() => {
              void callbacks.current.onHaptic()
              terminal.current?.press(key)
            }}
          >
            {label}
          </button>
        ))}
        <button type="button" className={KEY_CLASS} onPointerDown={(event) => event.preventDefault()} onClick={() => {
          void callbacks.current.onHaptic()
          void callbacks.current.onPaste()
        }}>
          {PASTE}
        </button>
        <button
          type="button"
          aria-label={wanted ? HIDE_KEYBOARD : SHOW_KEYBOARD}
          data-testid="terminal-keyboard"
          className="sticky right-0 ml-auto flex min-h-11 min-w-11 shrink-0 items-center justify-center bg-background px-3 hover:bg-accent [&_svg]:size-4"
          onPointerDown={(event) => event.preventDefault()}
          onClick={() => askKeyboard(!wanted)}
        >
          {wanted ? <KeyboardOffIcon /> : <KeyboardIcon />}
        </button>
      </div>
    </DomPage>
  )
}
