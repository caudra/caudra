"use dom"

import { DomPage } from "~/dom/page"

import "@xterm/xterm/css/xterm.css"

import { useDOMImperativeHandle, type DOMImperativeFactory, type DOMProps } from "expo/dom"
import { useEffect, useRef, useState, type Ref } from "react"

import { fromBase64 } from "@/lib/base64"
import type { TerminalSize } from "@/terminal/api"
import type { FileRef } from "@/terminal/file-links"
import type { Progress } from "@/terminal/signals"
import { KEY_ROW } from "#web/terminal/extra-keys"
import type { TerminalNotification } from "#web/terminal/osc"
import { openTerminalSession, type TerminalSession } from "#web/terminal/session"

const FONT_FAMILY = 'ui-monospace, "SF Mono", Menlo, Consolas, "Liberation Mono", "Droid Sans Mono", monospace'
const CONTROL = "Control"

export interface TerminalHandle extends DOMImperativeFactory {
  /** Draws output number `write` of the stream, base64 encoded, and calls `onDrawn(write)` once drawn.
   * The bridge types arguments only as JSON, so they are checked. */
  write: (write: unknown, output: unknown) => void
  /** Clears the screen and its scrollback, before a new stream replays the terminal. */
  reset: () => void
  echoed: (seq: unknown) => void
  setRtt: (srtt: unknown) => void
}

/**
 * The app streams output into the screen and sends on what is typed, so the socket stays on the
 * native side, where it carries the server's origin.
 */
export default function TerminalDom({
  ref,
  fontSize,
  dark,
  ...props
}: {
  ref: Ref<TerminalHandle>
  fontSize: number
  dark: boolean
  /** The screen is open and takes output: from the start of the stream after a reload. */
  onReady: () => Promise<void>
  /** Typed text, or with `binary` one byte per character. Return the link's input sequence for local echo. */
  onInput: (data: string, binary: boolean) => Promise<number | null | void>
  onResize: (size: TerminalSize) => Promise<void>
  onDrawn: (write: number) => Promise<void>
  /** A pinch settled on a new font size. */
  onFontSize: (size: number) => Promise<void>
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
  const terminal = useRef<TerminalSession | null>(null)
  const rtt = useRef<number | null>(null)
  const latestFontSize = useRef(fontSize)
  const callbacks = useRef(props)
  callbacks.current = props
  const [controlHeld, setControlHeld] = useState(false)

  useDOMImperativeHandle(
    ref,
    () => ({
      write: (write, output) => {
        if (typeof write === "number" && typeof output === "string") terminal.current?.write(fromBase64(output), () => void callbacks.current.onDrawn(write))
      },
      reset: () => {
        rtt.current = null
        terminal.current?.reset()
      },
      echoed: (seq) => {
        if (typeof seq === "number" && Number.isSafeInteger(seq) && seq >= 0) terminal.current?.echoed(seq)
      },
      setRtt: (srtt) => {
        if (srtt === null || (typeof srtt === "number" && Number.isFinite(srtt) && srtt >= 0)) rtt.current = srtt
      },
    }),
    []
  )

  useEffect(() => {
    const element = host.current
    if (element === null) return
    const session = openTerminalSession(element, { fontSize: latestFontSize.current, fontFamily: FONT_FAMILY }, {
      input: (data, binary) => callbacks.current.onInput(data, binary),
      rtt: () => rtt.current,
      resize: (size) => void callbacks.current.onResize(size),
      fontSizeSettled: (size) => void callbacks.current.onFontSize(size),
      controlHeld: setControlHeld,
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
    void callbacks.current.onReady()
    return () => {
      terminal.current = null
      session.dispose()
    }
  }, [])

  useEffect(() => {
    latestFontSize.current = fontSize
    terminal.current?.setFontSize(fontSize)
  }, [fontSize])

  return (
    <DomPage dark={dark}>
      <div className="relative min-h-0 flex-1 touch-none overflow-hidden bg-black" data-testid="terminal-screen">
        <div ref={host} className="absolute inset-1" />
      </div>
      <div role="group" aria-label="Terminal keys" className="flex shrink-0 overflow-x-auto border-t bg-background">
        {KEY_ROW.map(({ key, label, name }) => (
          <button
            key={key}
            type="button"
            aria-label={name}
            aria-pressed={key === CONTROL ? controlHeld : undefined}
            className="min-h-11 min-w-11 shrink-0 px-3 font-mono text-xs hover:bg-accent aria-pressed:bg-accent aria-pressed:text-accent-foreground"
            onPointerDown={(event) => event.preventDefault()}
            onClick={() => terminal.current?.press(key)}
          >
            {label}
          </button>
        ))}
      </div>
    </DomPage>
  )
}
