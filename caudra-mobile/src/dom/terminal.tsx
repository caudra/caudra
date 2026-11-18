"use dom"

import { DomPage } from "~/dom/page"

import "@xterm/xterm/css/xterm.css"

import { FitAddon } from "@xterm/addon-fit"
import { Unicode11Addon } from "@xterm/addon-unicode11"
import { Terminal as XTerm } from "@xterm/xterm"
import { useDOMImperativeHandle, type DOMImperativeFactory, type DOMProps } from "expo/dom"
import { useEffect, useRef, useState, type Ref } from "react"

import type { TerminalSize } from "@/terminal/api"
import { KEY_ROW, extraKeyBytes, withControl, type ExtraKey } from "#web/terminal/extra-keys"
import { measuredSize, renderService } from "#web/terminal/measure"
import { attachTouch, scrollsBack, turnWheel } from "#web/terminal/touch"
import { fromBase64 } from "~/terminal/bytes"

const FONT_FAMILY = 'ui-monospace, "SF Mono", Menlo, Consolas, "Liberation Mono", "Droid Sans Mono", monospace'
const SCROLLBACK_LINES = 5000
/** Emoji take two cells, as they do in the shell's own idea of widths. */
const UNICODE_VERSION = "11"
const CONTROL = "Control"

export interface TerminalHandle extends DOMImperativeFactory {
  /** Draws output number `write` of the stream, base64 encoded, and calls `onDrawn(write)` once drawn.
   * The bridge types arguments only as JSON, so they are checked. */
  write: (write: unknown, output: unknown) => void
  /** Clears the screen and its scrollback, before a new stream replays the terminal. */
  reset: () => void
}

/**
 * The xterm screen of one server terminal, drawn with xterm's DOM renderer. The app streams output
 * into it through its handle and sends on what is typed, so the socket stays on the native side,
 * where it carries the server's origin.
 */
export default function TerminalDom({
  ref,
  fontSize,
  dark,
  onReady,
  onInput,
  onResize,
  onDrawn,
  onFontSize,
}: {
  ref: Ref<TerminalHandle>
  fontSize: number
  dark: boolean
  /** The screen is open and takes output: from the start of the stream after a reload. */
  onReady: () => Promise<void>
  /** Typed text, or with `binary` one byte per character as xterm reports mouse events. */
  onInput: (data: string, binary: boolean) => Promise<void>
  onResize: (size: TerminalSize) => Promise<void>
  onDrawn: (write: number) => Promise<void>
  /** A pinch settled on a new font size. */
  onFontSize: (size: number) => Promise<void>
  dom?: DOMProps
}) {
  const host = useRef<HTMLDivElement>(null)
  const terminal = useRef<XTerm | null>(null)
  const control = useRef(false)
  const showFontSize = useRef<(size: number) => void>(() => undefined)
  const latestFontSize = useRef(fontSize)
  const callbacks = useRef({ onReady, onInput, onResize, onDrawn, onFontSize })
  callbacks.current = { onReady, onInput, onResize, onDrawn, onFontSize }
  const [controlHeld, setControlHeld] = useState(false)

  useDOMImperativeHandle(
    ref,
    () => ({
      write: (write, output) => {
        if (typeof write === "number" && typeof output === "string") terminal.current?.write(fromBase64(output), () => void callbacks.current.onDrawn(write))
      },
      reset: () => void terminal.current?.reset(),
    }),
    []
  )

  useEffect(() => {
    const element = host.current
    if (element === null) return
    const xterm = new XTerm({ fontFamily: FONT_FAMILY, fontSize: latestFontSize.current, scrollback: SCROLLBACK_LINES, allowProposedApi: true })
    xterm.loadAddon(new Unicode11Addon())
    xterm.unicode.activeVersion = UNICODE_VERSION
    const fit = new FitAddon()
    xterm.loadAddon(fit)
    xterm.open(element)
    xterm.textarea?.setAttribute("autocomplete", "off")
    const typed = xterm.onData((data) => {
      void callbacks.current.onInput(control.current ? withControl(data) : data, false)
      control.current = false
      setControlHeld(false)
    })
    const binary = xterm.onBinary((data) => void callbacks.current.onInput(data, true))
    let size = ""
    const refit = () => {
      if (element.clientWidth === 0 || element.clientHeight === 0) return
      fit.fit()
      const next = measuredSize(xterm)
      const key = JSON.stringify(next)
      if (key === size) return
      size = key
      void callbacks.current.onResize(next)
    }
    const remeasured = renderService(xterm).onDimensionsChange(refit)
    const observer = new ResizeObserver(refit)
    observer.observe(element)
    refit()
    showFontSize.current = (next) => {
      if (xterm.options.fontSize === next) return
      xterm.options.fontSize = next
      refit()
    }
    const touches = attachTouch(element, {
      cellHeight: () => renderService(xterm).dimensions?.css.cell.height ?? 0,
      fontSize: () => xterm.options.fontSize ?? latestFontSize.current,
      scroll: (lines, at) => {
        if (scrollsBack(xterm.buffer.active.type, xterm.modes.mouseTrackingMode)) xterm.scrollLines(lines)
        else turnWheel(xterm.element, lines, at)
      },
      resize: (next) => showFontSize.current(next),
      resized: (next) => void callbacks.current.onFontSize(next),
    })
    terminal.current = xterm
    void callbacks.current.onReady()
    return () => {
      terminal.current = null
      showFontSize.current = () => undefined
      touches.dispose()
      observer.disconnect()
      remeasured.dispose()
      typed.dispose()
      binary.dispose()
      xterm.dispose()
    }
  }, [])

  useEffect(() => {
    latestFontSize.current = fontSize
    showFontSize.current(fontSize)
  }, [fontSize])

  function press(key: ExtraKey | typeof CONTROL) {
    const xterm = terminal.current
    if (xterm === null) return
    if (key === CONTROL) {
      control.current = !control.current
      setControlHeld(control.current)
    } else {
      xterm.input(extraKeyBytes(key, { applicationCursor: xterm.modes.applicationCursorKeysMode, control: control.current }), true)
    }
  }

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
            onClick={() => press(key)}
          >
            {label}
          </button>
        ))}
      </div>
    </DomPage>
  )
}
