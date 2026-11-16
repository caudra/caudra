import "@xterm/xterm/css/xterm.css"

import { FitAddon } from "@xterm/addon-fit"
import { ImageAddon } from "@xterm/addon-image"
import { Unicode11Addon } from "@xterm/addon-unicode11"
import { WebglAddon } from "@xterm/addon-webgl"
import { Terminal as XTerm, type IDisposable, type ILink } from "@xterm/xterm"
import { getNonce } from "get-nonce"
import { KeyboardIcon, KeyboardOffIcon } from "lucide-react"
import { useEffect, useRef, useState } from "react"
import { toast } from "sonner"

import { tabId } from "@/center/model"
import { TerminalItems } from "@/center/tab-menu"
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuLabel,
  ContextMenuSeparator,
  ContextMenuShortcut,
  ContextMenuTrigger,
} from "@/components/ui/context-menu"
import { copiedLabel, copy, copyText, sayCopied, sizeOf } from "@/lib/clipboard"
import type { NodeId } from "@/lib/node"
import { pressedWithoutPointer } from "@/lib/drag"
import { COARSE_POINTER, moveKeyboardTo } from "@/lib/soft-keyboard"
import { terminalTab, useApp } from "@/store"
import type { TerminalSize } from "@/terminal/api"
import { COPY, PASTE, SELECT_ALL, onMac, opensMenu, pasteHint, pasteKeys, pasteRefused, pastesOnKey } from "@/terminal/clipboard"
import { HIDE_KEYBOARD, KEY_ROW, SHOW_KEYBOARD, extraKeyBytes, withControl, type ExtraKey } from "@/terminal/extra-keys"
import { silenceNotice, type TerminalLink } from "@/terminal/link"
import { fileLinks, lineText, type FileRef } from "@/terminal/file-links"
import { linkHandler } from "@/terminal/links"
import { refusedText } from "@/terminal/open"
import { attachOsc, PromptMarks, type TerminalNotification } from "@/terminal/osc"
import { PredictionOverlay } from "@/terminal/overlay"
import { type Grid, type PredictEvent, shown as predicted, startPredictor, step } from "@/terminal/predict"
import { pageRenderer } from "@/terminal/renderer"
import { attachTouch, REDUCED_MOTION, scrollsBack, turnWheel } from "@/terminal/touch"

const FONT_FAMILY = 'ui-monospace, "SF Mono", Menlo, Consolas, "Liberation Mono", monospace'
const SCROLLBACK_LINES = 5000
const STYLE_TAG = "style"
const NONCE_ATTRIBUTE = "nonce"
/** Emoji take two cells, as they do in the shell's own idea of widths. */
const UNICODE_VERSION = "11"
/** The megabytes of decoded pictures each terminal keeps, oldest dropped
 * first, well under the addon's 128 since every tab keeps its own. */
const IMAGE_STORAGE_MB = 16
const OPEN_DIALOG = '[role="dialog"], [role="alertdialog"], dialog[open]'
const VISIBLE = "visible"
/** The fewest milliseconds between two notifications of one terminal. */
export const NOTIFY_INTERVAL_MS = 5000
export const BELL_BODY = "Rang the bell"
const DEFAULT_TITLE = "Terminal"
const PROMPT_JUMPS: Record<string, -1 | 1> = { ArrowUp: -1, ArrowDown: 1 }
/** How often a terminal that shows checks how long the server was silent. */
const SILENCE_CHECK_MS = 1000
/** How often a terminal ages its predictions and reads the round trip. */
const PREDICT_TICK_MS = 250
const ALTERNATE_BUFFER = "alternate"
const SCROLL_KEPT = { preventScroll: true }
const NO_MOUSE_TRACKING = "none"
const MOUSE = "mouse"
const SELECTION = "Selection"
/** One toast for every terminal copy, so a drag that copies its selection as it grows shows one. */
const COPIED_SOURCE = "terminal"

/** Copies what a terminal's program or its selection gave, says how much
 * with `said`, and logs `failure` when the browser refuses. */
function copyFromTerminal(text: string, said: string, failure: string) {
  copyText(text).then(
    () => sayCopied(said, COPIED_SOURCE),
    (error: unknown) => console.debug(failure, error)
  )
}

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

/** xterm adds `<style>` elements of its own as it opens, and as it falls
 * back to its DOM renderer. Each gets the page's style nonce while `build`
 * runs, so the page's policy admits them and still no inline style without
 * it. */
function withStyleNonce(build: () => void) {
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
    build()
  } finally {
    document.createElement = create
  }
}

/** Draws the screen on the GPU where the page chose to, and with xterm's DOM
 * renderer otherwise. */
function drawWithWebgl(xterm: XTerm) {
  if (pageRenderer.current() !== "webgl") {
    return
  }
  try {
    const webgl = new WebglAddon()
    webgl.onContextLoss(() => {
      pageRenderer.failed()
      withStyleNonce(() => webgl.dispose())
    })
    xterm.loadAddon(webgl)
  } catch (error) {
    pageRenderer.failed()
    console.debug("Caudra draws the terminal without WebGL", error)
  }
}

/** The part of xterm's renderer it keeps private, which sizes pictures. */
interface RenderService {
  dimensions?: { css: { cell: { width: number; height: number }; canvas: { width: number; height: number } } }
  onDimensionsChange: (listener: () => void) => IDisposable
}

function renderService(xterm: XTerm): RenderService {
  return (xterm as unknown as { _core: { _renderService: RenderService } })._core._renderService
}

/** The size the server keeps in step with: the cells, and the CSS pixels
 * xterm's image support sizes pictures with. */
function measuredSize(xterm: XTerm): TerminalSize {
  const css = renderService(xterm).dimensions?.css
  return {
    cols: xterm.cols,
    rows: xterm.rows,
    cellWidth: css?.cell.width || 0,
    cellHeight: css?.cell.height || 0,
    pixelWidth: css?.canvas.width || 0,
    pixelHeight: css?.canvas.height || 0,
  }
}

/** A file named in the output opens on a click with Ctrl, or Cmd on a Mac,
 * held, so a plain click still selects text. */
function opensFiles(event: MouseEvent): boolean {
  return event.ctrlKey || event.metaKey
}

/** Whether the person can see `shown`'s terminal now. */
function seen(shown: boolean): boolean {
  return shown && document.visibilityState === VISIBLE
}

/** One terminal's screen, streamed from the server while it is mounted.
 * It fits its pane while `shown`, and tells the server each new size. Shown,
 * it takes the keyboard, and takes it back as the page regains focus, but
 * never raises an on-screen keyboard nobody tapped for. */
export function TerminalView({ id, node, shown }: { id: number; node: NodeId; shown: boolean }) {
  const host = useRef<HTMLDivElement>(null)
  const terminal = useRef<XTerm | null>(null)
  const field = useRef<HTMLTextAreaElement | null>(null)
  const press = useRef<(key: ExtraKey) => void>(() => undefined)
  const control = useRef(false)
  const visible = useRef(shown)
  const linked = useRef<TerminalLink | null>(null)
  const predict = useRef<(event: PredictEvent) => void>(() => undefined)
  const showFontSize = useRef<(size: number) => void>(() => undefined)
  const [controlHeld, setControlHeld] = useState(false)
  // Whether the terminal has the focus. Android's back key lowers the keyboard and keeps the focus,
  // so after it the toggle offers to hide the keyboard once more.
  const [typing, setTyping] = useState(false)
  const [silence, setSilence] = useState<string | null>(null)
  const [touch] = useState(() => matchMedia(COARSE_POINTER).matches)
  const [mac] = useState(onMac)
  const [selected, setSelected] = useState(false)
  const linkTerminal = useApp((state) => state.linkTerminal)
  const resizeTerminal = useApp((state) => state.resizeTerminal)
  const updateStatus = useApp((state) => state.updateTerminalStatus)
  const focusTab = useApp((state) => state.focusCenterTab)
  const openFromTerminal = useApp((state) => state.openFromTerminal)
  const openClickedFile = useApp((state) => state.openClickedFile)
  const predictSetting = useApp((state) => state.terminalPredict)
  const modeSetting = useApp((state) => state.terminalMode)
  const fontSize = useApp((state) => state.terminalFontSize)
  const setFontSize = useApp((state) => state.setTerminalFontSize)
  const latestSetting = useRef(predictSetting)
  const latestFontSize = useRef(fontSize)
  useEffect(() => {
    const element = host.current
    if (element === null) {
      return
    }
    const openFile = (file: FileRef) =>
      void openClickedFile(id, node, file).then((refusal) => {
        if (refusal !== null) toast.error(refusal)
      })
    const xterm = new XTerm({
      cursorBlink: !matchMedia(REDUCED_MOTION).matches,
      fontFamily: FONT_FAMILY,
      fontSize: latestFontSize.current,
      scrollback: SCROLLBACK_LINES,
      allowProposedApi: true,
      macOptionClickForcesSelection: true,
      rightClickSelectsWord: false,
      linkHandler: linkHandler((url, target, features) => window.open(url, target, features), openFile),
    })
    const files = xterm.registerLinkProvider({
      provideLinks: (y, provide) => {
        const line = xterm.buffer.active.getLine(y - 1)
        if (line === undefined) return provide(undefined)
        const { text, cells } = lineText(line, xterm.cols)
        const links = fileLinks(text).map((found): ILink => {
          const decorations = { pointerCursor: false, underline: false }
          return {
            range: { start: { x: cells[found.start]! + 1, y }, end: { x: cells[found.end - 1]! + 1, y } },
            text: text.slice(found.start, found.end),
            decorations,
            hover: (event) => {
              decorations.pointerCursor = decorations.underline = opensFiles(event)
            },
            activate: (event) => {
              if (opensFiles(event)) openFile(found)
            },
          }
        })
        provide(links.length > 0 ? links : undefined)
      },
    })
    xterm.loadAddon(new Unicode11Addon())
    xterm.unicode.activeVersion = UNICODE_VERSION
    xterm.loadAddon(new ImageAddon({ storageLimit: IMAGE_STORAGE_MB }))
    const fit = new FitAddon()
    xterm.loadAddon(fit)
    withStyleNonce(() => xterm.open(element))
    drawWithWebgl(xterm)
    element.style.setProperty("--terminal-font", FONT_FAMILY)
    element.style.setProperty("--terminal-font-size", `${latestFontSize.current}px`)
    let predictor = startPredictor(latestSetting.current)
    const overlay = new PredictionOverlay(xterm)
    predict.current = (event) => {
      predictor = step(predictor, event)
      overlay.draw(predicted(predictor, performance.now()))
    }
    const grid: Grid = {
      get cols() {
        return xterm.cols
      },
      char: ({ x, y }) => xterm.buffer.active.getLine(y)?.getCell(x)?.getChars() ?? "",
    }
    const typedIn = (data: string, seq: number | null) => {
      if (seq === null) return
      const buffer = xterm.buffer.active
      const cursor = { x: buffer.cursorX, y: buffer.baseY + buffer.cursorY }
      predict.current({ kind: "typed", data, seq, cursor, grid, now: performance.now() })
    }
    let title = DEFAULT_TITLE
    let lastNotified = -Infinity
    const alert = (notification: TerminalNotification | null) => {
      if (seen(visible.current)) return
      updateStatus(id, node, { attention: true })
      const now = Date.now()
      if (typeof Notification === "undefined" || Notification.permission !== "granted" || now - lastNotified < NOTIFY_INTERVAL_MS) {
        return
      }
      lastNotified = now
      const shown = new Notification(notification?.title ?? title, { body: notification?.body ?? BELL_BODY })
      shown.onclick = () => {
        window.focus()
        focusTab(tabId(terminalTab(id, node)))
      }
    }
    const marks = new PromptMarks()
    const osc = attachOsc(
      xterm,
      {
        title: (next) => {
          title = next || DEFAULT_TITLE
          updateStatus(id, node, { title: next || null })
        },
        bell: () => alert(null),
        notify: alert,
        progress: (progress) => updateStatus(id, node, { progress }),
        clipboard: (text) => {
          if (document.hasFocus()) {
            copyFromTerminal(text, `The terminal copied ${sizeOf(text)}`, "Caudra did not copy for the terminal")
          }
        },
        cwd: (cwd) => updateStatus(id, node, { cwd }),
        prompt: (state) => predict.current({ kind: "prompt", state }),
      },
      marks
    )
    xterm.attachCustomKeyEventHandler((event) => {
      // Left to the browser, which pastes into xterm's field.
      if (pastesOnKey(event, mac)) return false
      const direction = PROMPT_JUMPS[event.key]
      if (direction === undefined || event.type !== "keydown" || !event.shiftKey || !(event.ctrlKey || event.metaKey)) {
        return true
      }
      const line = marks.next(xterm.buffer.active.viewportY, direction)
      if (line !== null) xterm.scrollToLine(line)
      return false
    })
    const link = linkTerminal(
      id,
      {
        write: (output, drawn) => xterm.write(output, drawn),
        echoed: (seq) => predict.current({ kind: "echoed", seq, grid }),
        open: (target) => openFromTerminal(tabId(terminalTab(id, node)), node, target),
        refused: (refused) => toast.error(refusedText(refused)),
      },
      node
    )
    link.show(seen(visible.current))
    linked.current = link
    const typed = xterm.onData((data) => {
      const input = control.current ? withControl(data) : data
      typedIn(input, link.input(input))
      control.current = false
      setControlHeld(false)
    })
    const copied = xterm.onSelectionChange(() => {
      const selection = xterm.getSelection()
      if (selection !== "") copyFromTerminal(selection, copiedLabel(selection, SELECTION, true), "Caudra did not copy the terminal's selection")
    })
    const binary = xterm.onBinary((data) => typedIn(data, link.input(Uint8Array.from(data, (char) => char.charCodeAt(0)))))
    const switched = xterm.buffer.onBufferChange((buffer) => predict.current({ kind: "screen", alternate: buffer.type === ALTERNATE_BUFFER }))
    const resized = xterm.onResize(() => predict.current({ kind: "resize" }))
    const ticking = window.setInterval(() => {
      const rtt = link.rtt
      if (rtt !== null) predict.current({ kind: "rtt", srtt: rtt.srtt })
      predict.current({ kind: "tick", now: performance.now() })
    }, PREDICT_TICK_MS)
    let size = ""
    const refit = () => {
      if (element.clientWidth === 0 || element.clientHeight === 0) {
        return
      }
      fit.fit()
      const next = measuredSize(xterm)
      const key = JSON.stringify(next)
      if (key !== size) {
        size = key
        resizeTerminal(id, next, node)
      }
    }
    const remeasured = renderService(xterm).onDimensionsChange(refit)
    const observer = new ResizeObserver(refit)
    observer.observe(element)
    refit()
    showFontSize.current = (size) => {
      if (xterm.options.fontSize === size) return
      xterm.options.fontSize = size
      element.style.setProperty("--terminal-font-size", `${size}px`)
      refit()
    }
    const touches = attachTouch(element, {
      cellHeight: () => renderService(xterm).dimensions?.css.cell.height ?? 0,
      fontSize: () => xterm.options.fontSize ?? latestFontSize.current,
      scroll: (lines, at) => {
        if (scrollsBack(xterm.buffer.active.type, xterm.modes.mouseTrackingMode)) xterm.scrollLines(lines)
        else turnWheel(xterm.element, lines, at)
      },
      resize: (size) => showFontSize.current(size),
      resized: setFontSize,
    })
    terminal.current = xterm
    field.current = xterm.textarea ?? null
    field.current?.setAttribute("autocomplete", "off")
    press.current = (key) =>
      xterm.input(
        extraKeyBytes(key, {
          applicationCursor: xterm.modes.applicationCursorKeysMode,
          control: control.current
        }),
        true
      )
    return () => {
      linked.current = null
      terminal.current = null
      field.current = null
      press.current = () => undefined
      predict.current = () => undefined
      showFontSize.current = () => undefined
      touches.dispose()
      observer.disconnect()
      window.clearInterval(ticking)
      files.dispose()
      typed.dispose()
      copied.dispose()
      binary.dispose()
      switched.dispose()
      resized.dispose()
      remeasured.dispose()
      overlay.dispose()
      osc.dispose()
      link.dispose()
      xterm.dispose()
    }
  }, [id, node, mac, linkTerminal, resizeTerminal, updateStatus, focusTab, openFromTerminal, openClickedFile, setFontSize])
  useEffect(() => {
    latestSetting.current = predictSetting
    predict.current({ kind: "setting", setting: predictSetting })
  }, [predictSetting])
  useEffect(() => {
    linked.current?.setMode(modeSetting)
  }, [modeSetting])
  useEffect(() => {
    latestFontSize.current = fontSize
    showFontSize.current(fontSize)
  }, [fontSize])
  useEffect(() => {
    visible.current = shown
    linked.current?.show(seen(shown))
    const element = host.current
    if (!shown || element === null) {
      return
    }
    const noticed = () => {
      linked.current?.show(seen(true))
      if (seen(true)) updateStatus(id, node, { attention: false })
    }
    noticed()
    const listening = window.setInterval(() => setSilence(silenceNotice(linked.current?.silence ?? null)), SILENCE_CHECK_MS)
    // A click on a tab focuses the tab itself once its handlers ran, so the
    // terminal takes the keyboard on the next frame.
    const frame = requestAnimationFrame(() => moveKeyboardTo(field.current, SCROLL_KEPT))
    const refocus = () => {
      noticed()
      if (mayRefocus(element)) {
        moveKeyboardTo(field.current, SCROLL_KEPT)
      }
    }
    const typed = () => setTyping(element.contains(document.activeElement))
    typed()
    element.addEventListener("focusin", typed)
    element.addEventListener("focusout", typed)
    window.addEventListener("focus", refocus)
    document.addEventListener("visibilitychange", refocus)
    return () => {
      window.clearInterval(listening)
      setSilence(null)
      cancelAnimationFrame(frame)
      window.removeEventListener("focus", refocus)
      document.removeEventListener("visibilitychange", refocus)
      element.removeEventListener("focusin", typed)
      element.removeEventListener("focusout", typed)
    }
  }, [shown, id, node, updateStatus])
  const readsClipboard = typeof navigator.clipboard?.readText === "function"
  const paste = () =>
    void navigator.clipboard?.readText().then(
      (text) => terminal.current?.paste(text),
      () => toast.error(pasteRefused(mac))
    )
  return (
    <>
      <ContextMenu onOpenChange={(open) => open && setSelected(terminal.current?.hasSelection() ?? false)}>
        <ContextMenuTrigger asChild>
          <div
            className="relative min-h-0 min-w-0 flex-1 touch-none overflow-hidden bg-black"
            data-testid="terminal-screen"
            data-keyboard-surface
            onContextMenu={(event) => {
              const click = event.nativeEvent
              const mouseTracking = (terminal.current?.modes.mouseTrackingMode ?? NO_MOUSE_TRACKING) !== NO_MOUSE_TRACKING
              const pointerType = click instanceof PointerEvent ? click.pointerType : MOUSE
              if (!opensMenu({ mouseTracking, shiftKey: click.shiftKey, altKey: click.altKey, pointerType }, mac)) event.preventDefault()
            }}
          >
            <div ref={host} className="absolute inset-1" />
            {silence !== null && (
              <div role="status" className="pointer-events-none absolute top-2 right-2 rounded bg-background/90 px-2 py-1 text-xs text-muted-foreground shadow">
                {silence}
              </div>
            )}
          </div>
        </ContextMenuTrigger>
        <ContextMenuContent
          onCloseAutoFocus={(event) => {
            event.preventDefault()
            moveKeyboardTo(field.current, SCROLL_KEPT)
          }}
        >
          <ContextMenuItem disabled={!selected} onSelect={() => copy(terminal.current?.getSelection() ?? "", SELECTION, true, COPIED_SOURCE)}>
            {COPY}
          </ContextMenuItem>
          <ContextMenuItem disabled={!readsClipboard} onSelect={paste}>
            {PASTE}
            <ContextMenuShortcut>{pasteKeys(mac)}</ContextMenuShortcut>
          </ContextMenuItem>
          {!readsClipboard && <ContextMenuLabel className="font-normal text-muted-foreground">{pasteHint(mac)}</ContextMenuLabel>}
          <ContextMenuItem onSelect={() => terminal.current?.selectAll()}>{SELECT_ALL}</ContextMenuItem>
          <ContextMenuSeparator />
          <TerminalItems id={id} node={node} kind="context" />
        </ContextMenuContent>
      </ContextMenu>
      {touch && (
        <div
          role="group"
          aria-label="Terminal keys"
          className="flex shrink-0 overflow-x-auto border-t bg-background"
          data-keeps-keyboard
        >
          {KEY_ROW.map(({ key, label, name }) => (
            <button
              key={key}
              type="button"
              aria-label={name}
              aria-pressed={key === "Control" ? controlHeld : undefined}
              className="min-h-11 min-w-11 shrink-0 px-3 font-mono text-xs hover:bg-accent focus-visible:outline-2 focus-visible:outline-ring aria-pressed:bg-accent aria-pressed:text-accent-foreground"
              onClick={(event) => {
                if (key === "Control") {
                  control.current = !control.current
                  setControlHeld(control.current)
                } else press.current(key)
                if (pressedWithoutPointer(event)) field.current?.focus(SCROLL_KEPT)
                else moveKeyboardTo(field.current, SCROLL_KEPT)
              }}
            >
              {label}
            </button>
          ))}
          <button
            type="button"
            aria-label={typing ? HIDE_KEYBOARD : SHOW_KEYBOARD}
            title={typing ? HIDE_KEYBOARD : SHOW_KEYBOARD}
            data-testid="terminal-keyboard"
            className="ml-auto flex min-h-11 min-w-11 shrink-0 items-center justify-center px-3 hover:bg-accent focus-visible:outline-2 focus-visible:outline-ring [&_svg]:size-4"
            onClick={() => (typing ? field.current?.blur() : field.current?.focus(SCROLL_KEPT))}
          >
            {typing ? <KeyboardOffIcon /> : <KeyboardIcon />}
          </button>
        </div>
      )}
    </>
  )
}
