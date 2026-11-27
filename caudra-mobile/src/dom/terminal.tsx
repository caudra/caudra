"use dom"

import { DomPage } from "~/dom/page"

import "@xterm/xterm/css/xterm.css"

import { useDOMImperativeHandle, type DOMImperativeFactory, type DOMProps } from "expo/dom"
import { useEffect, useRef, useState, type Ref } from "react"

import { fromBase64 } from "@/lib/base64"
import type { TerminalSize } from "@/terminal/api"
import type { FileRef } from "@/terminal/file-links"
import type { Progress } from "@/terminal/signals"
import { isLatch, type Latch } from "#web/terminal/extra-keys"
import { renderService } from "#web/terminal/measure"
import type { TerminalNotification } from "#web/terminal/osc"
import { SelectionOverlay } from "#web/terminal/selection-overlay"
import { openTerminalSession, type TerminalSession } from "#web/terminal/session"
import { NOTHING_HELD, TerminalKeys, withHeld } from "#web/terminal/terminal-keys"
import { marksOf } from "~/terminal/output-batch"

const FONT_FAMILY = 'ui-monospace, "SF Mono", Menlo, Consolas, "Liberation Mono", "Droid Sans Mono", monospace'
const SCROLL_KEPT = { preventScroll: true }
const NO_KEYBOARD = "none"
const TEXT_KEYBOARD = "text"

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
  const [held, setHeld] = useState(NOTHING_HELD)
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
  const hold = (latch: Latch) => (down: boolean, locked: boolean) => setHeld((latches) => withHeld(latches, latch, down, locked))
  const [session, setSession] = useState<TerminalSession | null>(null)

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
    const session = openTerminalSession(element, { fontSize: latestFontSize.current, fontFamily: FONT_FAMILY, keyboardAppKeys: true, touchSelects: true, touchScrollsSideways: true, advertisesClipboard: true, appearance: latestAppearance.current }, {
      input: (data, binary) => callbacks.current.onInput(data, binary),
      rtt: () => rtt.current,
      resize: (size) => void callbacks.current.onResize(size),
      fontSizeSettled: (size) => void callbacks.current.onFontSize(size),
      controlHeld: hold("Control"),
      altHeld: hold("Alt"),
      fnHeld: hold("Fn"),
      longPressed: () => void callbacks.current.onHaptic(),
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
    setSession(session)
    keyboardGone()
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
      terminal.current = null
      setSession(null)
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

  return (
    <DomPage dark={dark}>
      <div className="relative min-h-0 flex-1 touch-none overflow-hidden bg-background dark:bg-black" data-testid="terminal-screen">
        <div ref={host} className="absolute inset-1" />
        <div ref={mirror} className="pointer-events-none absolute inset-1 overflow-hidden whitespace-pre text-transparent select-none" />
        <SelectionOverlay
          session={session}
          onCopy={(text) => void callbacks.current.onClipboard?.(text, "selection")}
          onPaste={() => void callbacks.current.onPaste()}
          onOpenUrl={(url) => void callbacks.current.onOpenUrl?.(url)}
          onOpenFile={(file) => void callbacks.current.onOpenFile?.(file)}
          onAct={() => void callbacks.current.onHaptic()}
        />
      </div>
      <TerminalKeys
        session={session}
        held={held}
        keyboardShown={wanted}
        onKeyboard={() => askKeyboard(!wanted)}
        onPaste={() => void callbacks.current.onPaste()}
        composing={composing}
        onCompose={(open) => (open ? openCompose() : closeCompose())}
        composeField={composeField}
        draft={draft}
        onDraft={editDraft}
        onKey={() => void callbacks.current.onHaptic()}
      />
    </DomPage>
  )
}