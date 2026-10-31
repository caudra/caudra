import "@xterm/xterm/css/xterm.css"

import { FitAddon } from "@xterm/addon-fit"
import { Unicode11Addon } from "@xterm/addon-unicode11"
import { WebglAddon } from "@xterm/addon-webgl"
import { Terminal as XTerm } from "@xterm/xterm"
import { getNonce } from "get-nonce"
import { useEffect, useRef } from "react"

import { useApp } from "@/store"
import { webLinkHandler } from "@/terminal/links"
import { pageRenderer } from "@/terminal/renderer"

const FONT_FAMILY = 'ui-monospace, "SF Mono", Menlo, Consolas, "Liberation Mono", monospace'
const FONT_SIZE = 13
const SCROLLBACK_LINES = 5000
const STYLE_TAG = "style"
const NONCE_ATTRIBUTE = "nonce"
/** Emoji take two cells, as they do in the shell's own idea of widths. */
const UNICODE_VERSION = "11"
const OPEN_DIALOG = '[role="dialog"], [role="alertdialog"], dialog[open]'
const VISIBLE = "visible"

/** Whether the page coming back may hand the keyboard to the terminal on
 * `screen`: not while a dialog is open, nor away from a field the reader was
 * typing in. */
function mayRefocus(screen: HTMLElement): boolean {
  if (document.visibilityState !== VISIBLE || document.querySelector(OPEN_DIALOG) !== null) {
    return false
  }
  const active = document.activeElement
  const typing =
    active instanceof HTMLInputElement ||
    active instanceof HTMLTextAreaElement ||
    active instanceof HTMLSelectElement ||
    (active instanceof HTMLElement && active.isContentEditable)
  return !typing || screen.contains(active)
}

/** xterm adds `<style>` elements of its own as it opens. Each gets the
 * page's style nonce, so the page's policy admits them and still no inline
 * style without it. */
function openWithNonce(xterm: XTerm, element: HTMLElement) {
  const nonce = getNonce()
  const create = document.createElement
  document.createElement = function (this: Document, tag: string, options?: ElementCreationOptions) {
    const created = create.call(this, tag, options)
    if (nonce !== undefined && tag.toLowerCase() === STYLE_TAG) {
      created.setAttribute(NONCE_ATTRIBUTE, nonce)
    }
    return created
  } as typeof document.createElement
  try {
    xterm.open(element)
  } finally {
    document.createElement = create
  }
}

/** Draws the screen on the GPU where the page chose to. xterm's DOM renderer,
 * which draws it otherwise, paints 24-bit colours with inline styles, which
 * the page's policy blocks, so there they show in the default colour. */
function drawWithWebgl(xterm: XTerm) {
  if (pageRenderer.current() !== "webgl") {
    return
  }
  try {
    const webgl = new WebglAddon()
    webgl.onContextLoss(() => {
      pageRenderer.failed()
      webgl.dispose()
    })
    xterm.loadAddon(webgl)
  } catch (error) {
    pageRenderer.failed()
    console.debug("Caudra draws the terminal without WebGL", error)
  }
}

/** One terminal's screen, streamed from the server while it is mounted.
 * It fits its pane while `shown`, and tells the server each new size. Shown,
 * it takes the keyboard, and takes it back as the page regains focus. */
export function TerminalView({ id, shown }: { id: number; shown: boolean }) {
  const host = useRef<HTMLDivElement>(null)
  const focus = useRef<() => void>(() => undefined)
  const linkTerminal = useApp((state) => state.linkTerminal)
  const resizeTerminal = useApp((state) => state.resizeTerminal)
  useEffect(() => {
    const element = host.current
    if (element === null) {
      return
    }
    const xterm = new XTerm({
      cursorBlink: true,
      fontFamily: FONT_FAMILY,
      fontSize: FONT_SIZE,
      scrollback: SCROLLBACK_LINES,
      allowProposedApi: true,
      linkHandler: webLinkHandler((url, target, features) => window.open(url, target, features)),
    })
    xterm.loadAddon(new Unicode11Addon())
    xterm.unicode.activeVersion = UNICODE_VERSION
    const fit = new FitAddon()
    xterm.loadAddon(fit)
    openWithNonce(xterm, element)
    drawWithWebgl(xterm)
    const link = linkTerminal(id, {
      write: (output, drawn) => xterm.write(output, drawn),
    })
    const typed = xterm.onData((data) => link.input(data))
    const binary = xterm.onBinary((data) => link.input(Uint8Array.from(data, (char) => char.charCodeAt(0))))
    let size = ""
    const refit = () => {
      if (element.clientWidth === 0 || element.clientHeight === 0) {
        return
      }
      fit.fit()
      const next = `${xterm.cols}x${xterm.rows}`
      if (next !== size) {
        size = next
        resizeTerminal(id, xterm.cols, xterm.rows)
      }
    }
    const observer = new ResizeObserver(refit)
    observer.observe(element)
    refit()
    focus.current = () => xterm.focus()
    return () => {
      focus.current = () => undefined
      observer.disconnect()
      typed.dispose()
      binary.dispose()
      link.dispose()
      xterm.dispose()
    }
  }, [id, linkTerminal, resizeTerminal])
  useEffect(() => {
    const element = host.current
    if (!shown || element === null) {
      return
    }
    // A click on a tab focuses the tab itself once its handlers ran, so the
    // terminal takes the keyboard on the next frame.
    const frame = requestAnimationFrame(() => focus.current())
    const refocus = () => {
      if (mayRefocus(element)) {
        focus.current()
      }
    }
    window.addEventListener("focus", refocus)
    document.addEventListener("visibilitychange", refocus)
    return () => {
      cancelAnimationFrame(frame)
      window.removeEventListener("focus", refocus)
      document.removeEventListener("visibilitychange", refocus)
    }
  }, [shown])
  return (
    <div className="relative min-h-0 min-w-0 flex-1 overflow-hidden bg-black" data-testid="terminal-screen">
      <div ref={host} className="absolute inset-1" />
    </div>
  )
}
