import "@xterm/xterm/css/xterm.css"

import { ClipboardPasteIcon, CopyIcon, KeyboardIcon, KeyboardOffIcon, TextSelectIcon } from "lucide-react"
import { useEffect, useRef, useState } from "react"
import { toast } from "sonner"

import { tabId } from "@/center/model"
import { useResolvedTheme } from "#web/components/theme"
import { TerminalItems } from "#web/center/tab-menu"
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuSeparator,
  ContextMenuShortcut,
  ContextMenuTrigger,
} from "#web/components/ui/context-menu"
import { copiedLabel, copy, copyText, sayCopied, sizeOf } from "#web/lib/clipboard"
import type { NodeId } from "@/lib/node"
import { pressedWithoutPointer } from "#web/lib/drag"
import { COARSE_POINTER, moveKeyboardTo } from "#web/lib/soft-keyboard"
import { terminalTab, useApp } from "@/store"
import { COPY, PASTE, SELECT_ALL, onMac, opensMenu, pasteHint, pasteKeys, pasteRefused, pastesOnKey } from "#web/terminal/clipboard"
import { HIDE_KEYBOARD, KEY_ROW, SHOW_KEYBOARD } from "#web/terminal/extra-keys"
import { silenceNotice, type TerminalLink } from "@/terminal/link"
import { refusedText } from "@/terminal/open"
import { useTerminalDrop } from "#web/terminal/use-terminal-drop"
import { NEW_TAB, NO_OPENER } from "#web/terminal/links"
import type { TerminalNotification } from "#web/terminal/osc"
import { PasteField } from "#web/terminal/paste-field"
import { SelectionOverlay } from "#web/terminal/selection-overlay"
import { openTerminalSession, type TerminalSession } from "#web/terminal/session"

const OPEN_DIALOG = '[role="dialog"], [role="alertdialog"], dialog[open]'
const VISIBLE = "visible"
/** The fewest milliseconds between two notifications of one terminal. */
export const NOTIFY_INTERVAL_MS = 5000
export const BELL_BODY = "Rang the bell"
const DEFAULT_TITLE = "Terminal"
const PROMPT_JUMPS: Record<string, -1 | 1> = { ArrowUp: -1, ArrowDown: 1 }
/** How often a terminal that shows checks how long the server was silent. */
const SILENCE_CHECK_MS = 1000
const SCROLL_KEPT = { preventScroll: true }
const NO_MOUSE_TRACKING = "none"
const MOUSE = "mouse"
export const SELECTION = "Selection"
/** One toast for every terminal copy, so a drag that copies its selection as it grows shows one. */
export const COPIED_SOURCE = "terminal"
/** Where keyboard apps type every key as keydown 229, which xterm's own handling loses or doubles. */
const KEYBOARD_APP_SYSTEM = /Android/

/** Copies what a terminal's program or its selection gave, says how much
 * with `said`, and logs `failure` when the browser refuses. */
function copyFromTerminal(text: string, said: string, failure: string) {
  copyText(text).then(
    () => sayCopied(said, COPIED_SOURCE),
    (error: unknown) => console.debug(failure, error)
  )
}

function sayRefusal(refusal: string | null) {
  if (refusal !== null) toast.error(refusal)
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
  const terminal = useRef<TerminalSession | null>(null)
  const field = useRef<HTMLTextAreaElement | null>(null)
  const visible = useRef(shown)
  const linked = useRef<TerminalLink | null>(null)
  const [controlHeld, setControlHeld] = useState(false)
  // Whether the terminal has the focus. Android's back key lowers the keyboard and keeps the focus,
  // so after it the toggle offers to hide the keyboard once more.
  const [typing, setTyping] = useState(false)
  const [silence, setSilence] = useState<string | null>(null)
  const [touch] = useState(() => matchMedia(COARSE_POINTER).matches)
  const [mac] = useState(onMac)
  const [selected, setSelected] = useState(false)
  const [screen, setScreen] = useState<HTMLDivElement | null>(null)
  const [screenSession, setScreenSession] = useState<TerminalSession | null>(null)
  const [pasting, setPasting] = useState(false)
  const pasteField = useRef<HTMLTextAreaElement>(null)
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
  const appearance = useResolvedTheme()
  const latestAppearance = useRef(appearance)
  useEffect(() => {
    latestAppearance.current = appearance
    terminal.current?.setAppearance(appearance)
  }, [appearance])
  useEffect(() => {
    const element = host.current
    if (element === null) {
      return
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
    const session = openTerminalSession(element, {
      fontSize: latestFontSize.current,
      predict: latestSetting.current,
      appearance: latestAppearance.current,
      keyboardAppKeys: KEYBOARD_APP_SYSTEM.test(navigator.userAgent),
      touchSelects: touch,
    }, {
      input: (data, binary) => linked.current?.input(binary ? Uint8Array.from(data, (char) => char.charCodeAt(0)) : data),
      rtt: () => linked.current?.rtt?.srtt ?? null,
      resize: (size) => resizeTerminal(id, size, node),
      fontSizeSettled: setFontSize,
      controlHeld: setControlHeld,
      openUrl: (url, target, features) => window.open(url, target, features),
      openFile: (file) => void openClickedFile(id, node, file).then(sayRefusal),
      title: (next) => {
        title = next || DEFAULT_TITLE
        updateStatus(id, node, { title: next || null })
      },
      bell: () => alert(null),
      notify: alert,
      progress: (progress) => updateStatus(id, node, { progress }),
      // On a touch screen, a selection copies only from its bar's Copy.
      clipboard: (text, source) => {
        if (source === "selection") {
          if (!touch) copyFromTerminal(text, copiedLabel(text, SELECTION, true), "Caudra did not copy the terminal's selection")
        } else if (document.hasFocus()) copyFromTerminal(text, `The terminal copied ${sizeOf(text)}`, "Caudra did not copy for the terminal")
      },
      cwd: (cwd) => updateStatus(id, node, { cwd }),
    })
    terminal.current = session
    setScreenSession(session)
    field.current = session.xterm.textarea ?? null
    session.xterm.attachCustomKeyEventHandler((event) => {
      // Left to the browser, which pastes into xterm's field.
      if (pastesOnKey(event, mac)) return false
      const direction = PROMPT_JUMPS[event.key]
      if (direction === undefined || event.type !== "keydown" || !event.shiftKey || !(event.ctrlKey || event.metaKey)) {
        return true
      }
      session.jumpPrompt(direction)
      return false
    })
    session.reset()
    const link = linkTerminal(
      id,
      {
        write: session.write,
        mark: session.mark,
        open: (target) => openFromTerminal(tabId(terminalTab(id, node)), node, target),
        refused: (refused) => toast.error(refusedText(refused)),
      },
      node
    )
    link.show(seen(visible.current))
    linked.current = link
    return () => {
      linked.current = null
      terminal.current = null
      setScreenSession(null)
      field.current = null
      link.dispose()
      session.dispose()
    }
  }, [id, node, mac, touch, linkTerminal, resizeTerminal, updateStatus, focusTab, openFromTerminal, openClickedFile, setFontSize])
  useEffect(() => {
    latestSetting.current = predictSetting
    terminal.current?.setPrediction(predictSetting)
  }, [predictSetting])
  useEffect(() => {
    linked.current?.setMode(modeSetting)
  }, [modeSetting])
  useEffect(() => {
    latestFontSize.current = fontSize
    terminal.current?.setFontSize(fontSize)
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
  const dropParts = useTerminalDrop(screen, id, node, (text) => {
    terminal.current?.xterm.paste(text)
    moveKeyboardTo(field.current, SCROLL_KEPT)
  })
  const copySelection = (text: string) => copy(text, SELECTION, true, COPIED_SOURCE)
  const pasteText = (text: string) => terminal.current?.xterm.paste(text)
  const paste = () => {
    const reading = navigator.clipboard?.readText?.()
    if (reading === undefined) setPasting(true)
    else void reading.then(pasteText, () => (touch ? setPasting(true) : toast.error(pasteRefused(mac))))
  }
  // Moves the focus while the field still has it, so a keyboard up for it stays up for the terminal.
  const closePaste = () => {
    moveKeyboardTo(field.current, SCROLL_KEPT)
    setPasting(false)
  }
  return (
    <>
      <ContextMenu onOpenChange={(open) => open && setSelected(terminal.current?.xterm.hasSelection() ?? false)}>
        {/* On a touch screen, a long press selects, and the selection's bar copies and pastes. */}
        <ContextMenuTrigger asChild disabled={touch}>
          <div
            ref={setScreen}
            className="relative min-h-0 min-w-0 flex-1 touch-none overflow-hidden bg-background dark:bg-black"
            data-testid="terminal-screen"
            data-keyboard-surface
            onContextMenu={(event) => {
              const click = event.nativeEvent
              const mouseTracking = (terminal.current?.xterm.modes.mouseTrackingMode ?? NO_MOUSE_TRACKING) !== NO_MOUSE_TRACKING
              const pointerType = click instanceof PointerEvent ? click.pointerType : MOUSE
              if (!opensMenu({ mouseTracking, shiftKey: click.shiftKey, altKey: click.altKey, pointerType }, mac)) event.preventDefault()
            }}
          >
            <div ref={host} className="absolute inset-1" />
            {touch && (
              <SelectionOverlay
                session={screenSession}
                onCopy={copySelection}
                onPaste={paste}
                onOpenUrl={(url) => window.open(url, NEW_TAB, NO_OPENER)}
                onOpenFile={(file) => void openClickedFile(id, node, file).then(sayRefusal)}
              />
            )}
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
            moveKeyboardTo(pasteField.current ?? field.current, SCROLL_KEPT)
          }}
        >
          <ContextMenuItem disabled={!selected} onSelect={() => copySelection(terminal.current?.xterm.getSelection() ?? "")}>
            <CopyIcon />
            {COPY}
          </ContextMenuItem>
          <ContextMenuItem onSelect={paste}>
            <ClipboardPasteIcon />
            {PASTE}
            <ContextMenuShortcut>{pasteKeys(mac)}</ContextMenuShortcut>
          </ContextMenuItem>
          <ContextMenuItem onSelect={() => terminal.current?.xterm.selectAll()}>
            <TextSelectIcon />
            {SELECT_ALL}
          </ContextMenuItem>
          <ContextMenuSeparator />
          <TerminalItems id={id} node={node} kind="context" />
        </ContextMenuContent>
      </ContextMenu>
      {pasting && (
        <PasteField
          ref={pasteField}
          hint={pasteHint(mac, touch)}
          onPaste={(text) => {
            pasteText(text)
            closePaste()
          }}
          onClose={closePaste}
        />
      )}
      {dropParts}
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
                terminal.current?.press(key)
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
