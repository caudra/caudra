import { afterEach, beforeEach, describe, expect, jest, mock, spyOn, test } from "bun:test"
import { act } from "react"

import * as clipboard from "#web/lib/clipboard"
import { COARSE_POINTER } from "#web/lib/soft-keyboard"
import { CANCEL_PASTE, COPY, PASTE, PASTE_FIELD, SELECT_ALL, onMac, pasteHint } from "#web/terminal/clipboard"
import { renderService } from "#web/terminal/measure"
import * as sessionModule from "#web/terminal/session"
import { COPIED_SOURCE, SELECTION, TerminalView } from "#web/terminal/terminal-view"
import { mountInApp, unmountAll } from "#web/workbench/source-control/testing"
import { SELF_NODE } from "@/lib/node"
import type { TerminalLink } from "@/terminal/link"

const SELECTED = "word42"
const PASTED = "pasted text"
const TERMINAL_ID = 3
const FINGER = 7
const CELL_WIDTH = 10
const CELL_HEIGHT = 20
/** Longer than Radix's own long press, which opens its menu on a touch screen. */
const RADIX_LONG_PRESS_MS = 1000
const SELECTION_BAR = '[role="group"][aria-label="Selection"]'
const MENU_ITEM = '[role="menuitem"]'
const SCREEN = '[data-testid="terminal-screen"]'

const openSession = sessionModule.openTerminalSession
const clipboardDescriptor = Object.getOwnPropertyDescriptor(navigator, "clipboard")
let opened: { session: sessionModule.TerminalSession; touchSelects: boolean | undefined }[]
let input: ReturnType<typeof mock>
let writeText: ReturnType<typeof mock>

/** The page's clipboard: one that reads, or none at all, as over plain HTTP. */
function setClipboard(reads: boolean) {
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: reads ? { writeText, readText: async () => PASTED } : undefined })
}

beforeEach(() => {
  opened = []
  input = mock()
  writeText = mock(async () => undefined)
  setClipboard(true)
  spyOn(sessionModule, "openTerminalSession").mockImplementation((element, options, host) => {
    const session = openSession(element, options, host)
    opened.push({ session, touchSelects: options.touchSelects })
    return session
  })
})

afterEach(() => {
  unmountAll()
  mock.restore()
  if (clipboardDescriptor) Object.defineProperty(navigator, "clipboard", clipboardDescriptor)
  else Reflect.deleteProperty(navigator, "clipboard")
})

/** A terminal view on a touch screen or not, showing `SELECTED`, whose typing lands in `input`. One `held` comes to
 * the front as an agent brings it there. */
async function mountTerminal(touch: boolean, held = false) {
  const listen = { addEventListener: () => {}, removeEventListener: () => {}, addListener: () => {}, removeListener: () => {} }
  spyOn(window, "matchMedia").mockImplementation((query) => ({ matches: touch && query === COARSE_POINTER, media: query, ...listen }) as unknown as MediaQueryList)
  const link = { input, rtt: null, silence: null, show: () => {}, setMode: () => {}, dispose: () => {} } as unknown as TerminalLink
  await mountInApp(<TerminalView id={TERMINAL_ID} node={SELF_NODE} shown />, (store) => {
    store.setState({ linkTerminal: () => link })
    if (held) store.getState().holdTerminalKeyboard(TERMINAL_ID, SELF_NODE)
  })
  const { session, touchSelects } = opened.at(-1)!
  Object.assign(renderService(session.xterm).dimensions!.css.cell, { width: CELL_WIDTH, height: CELL_HEIGHT })
  await act(() => new Promise<void>((done) => session.write(new TextEncoder().encode(SELECTED), done)))
  return { session, touchSelects }
}

const settle = () => act(async () => undefined)

function barLabels(): string[] {
  return Array.from(document.querySelectorAll(`${SELECTION_BAR} button`), (button) => button.textContent ?? "")
}

function finger(type: string): PointerEvent {
  return new PointerEvent(type, { bubbles: true, cancelable: true, pointerId: FINGER, pointerType: "touch" })
}

async function tapBar(label: string) {
  const button = Array.from(document.querySelectorAll<HTMLElement>(`${SELECTION_BAR} button`)).find((candidate) => candidate.textContent === label)
  if (!button) throw new Error(`the bar shows no ${label} button`)
  act(() => void button.dispatchEvent(finger("pointerdown")))
  act(() => void button.dispatchEvent(finger("pointerup")))
  await settle()
}

function pasteField(): HTMLTextAreaElement | null {
  return document.querySelector(`textarea[aria-label="${PASTE_FIELD}"]`)
}

function pasteInto(field: HTMLTextAreaElement, text: string) {
  const data = new DataTransfer()
  data.setData("text/plain", text)
  act(() => void field.dispatchEvent(new ClipboardEvent("paste", { clipboardData: data, bubbles: true, cancelable: true })))
}

describe("on a touch screen", () => {
  test("a long press selects, and the selection shows its bar rather than copying", async () => {
    const { session, touchSelects } = await mountTerminal(true)
    expect(touchSelects).toBe(true)
    expect(barLabels()).toEqual([])
    act(() => session.xterm.select(0, 0, SELECTED.length))
    await settle()
    expect(barLabels()).toEqual([COPY, PASTE, SELECT_ALL])
    expect(writeText).not.toHaveBeenCalled()
  })

  test("the bar's Copy copies the selection as the menu's Copy does", async () => {
    const copied = spyOn(clipboard, "copy")
    const { session } = await mountTerminal(true)
    act(() => session.xterm.select(0, 0, SELECTED.length))
    await tapBar(COPY)
    expect(copied.mock.calls).toEqual([[SELECTED, SELECTION, true, COPIED_SOURCE]])
    expect(writeText.mock.calls).toEqual([[SELECTED]])
  })

  test("the bar's Paste pastes what the page reads from the clipboard", async () => {
    const { session } = await mountTerminal(true)
    act(() => session.xterm.select(0, 0, SELECTED.length))
    await tapBar(PASTE)
    expect(input.mock.calls).toEqual([[PASTED]])
    expect(pasteField()).toBeNull()
  })

  test("where the page reads no clipboard, the bar's Paste opens a field whose paste goes to the terminal", async () => {
    setClipboard(false)
    const { session } = await mountTerminal(true)
    act(() => session.xterm.select(0, 0, SELECTED.length))
    await tapBar(PASTE)
    const field = pasteField()!
    expect(field.placeholder).toBe(pasteHint(onMac(), true))
    pasteInto(field, PASTED)
    expect(input.mock.calls).toEqual([[PASTED]])
    expect(pasteField()).toBeNull()
  })

  test("text a keyboard app puts in the paste field goes to the terminal", async () => {
    setClipboard(false)
    const { session } = await mountTerminal(true)
    act(() => session.xterm.select(0, 0, SELECTED.length))
    await tapBar(PASTE)
    const field = pasteField()!
    act(() => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(field, PASTED)
      field.dispatchEvent(new Event("input", { bubbles: true }))
    })
    expect(input.mock.calls).toEqual([[PASTED]])
    expect(pasteField()).toBeNull()
  })

  test.each([
    ["Escape", (field: HTMLTextAreaElement) => field.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }))],
    ["its close button", () => document.querySelector<HTMLElement>(`[aria-label="${CANCEL_PASTE}"]`)!.click()],
  ])("%s closes the paste field without pasting", async (_, close) => {
    setClipboard(false)
    const { session } = await mountTerminal(true)
    act(() => session.xterm.select(0, 0, SELECTED.length))
    await tapBar(PASTE)
    act(() => void close(pasteField()!))
    expect(pasteField()).toBeNull()
    expect(input).not.toHaveBeenCalled()
  })

  test("a long press opens no menu", async () => {
    await mountTerminal(true)
    const screen = document.querySelector(SCREEN)!
    jest.useFakeTimers()
    try {
      act(() => {
        screen.dispatchEvent(finger("pointerdown"))
        jest.advanceTimersByTime(RADIX_LONG_PRESS_MS)
        screen.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true }))
      })
    } finally {
      jest.useRealTimers()
    }
    await settle()
    expect(document.querySelector(MENU_ITEM)).toBeNull()
  })
})

describe("with a mouse", () => {
  test("a selection copies as it changes, with no bar", async () => {
    const { session, touchSelects } = await mountTerminal(false)
    expect(touchSelects).toBe(false)
    act(() => session.xterm.select(0, 0, SELECTED.length))
    await settle()
    expect(writeText.mock.calls).toEqual([[SELECTED]])
    expect(document.querySelector(SELECTION_BAR)).toBeNull()
  })

  test("where the page reads no clipboard, the menu's Paste opens a field whose paste goes to the terminal", async () => {
    setClipboard(false)
    await mountTerminal(false)
    act(() => void document.querySelector(SCREEN)!.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true })))
    await settle()
    const paste = Array.from(document.querySelectorAll<HTMLElement>(MENU_ITEM)).find((item) => item.textContent?.startsWith(PASTE))!
    expect(paste.hasAttribute("data-disabled")).toBe(false)
    act(() => paste.click())
    await settle()
    const field = pasteField()!
    expect(field.placeholder).toBe(pasteHint(onMac(), false))
    pasteInto(field, PASTED)
    expect(input.mock.calls).toEqual([[PASTED]])
    expect(pasteField()).toBeNull()
  })
})

describe("the keyboard", () => {
  test.each([
    ["a terminal that shows takes the keyboard from the field the person typed in", false],
    ["a terminal an agent brought to the front leaves the keyboard in the field the person typed in", true],
  ])("%s", async (_, held) => {
    const typedIn = document.createElement("textarea")
    document.body.append(typedIn)
    typedIn.focus()
    await mountTerminal(false, held)
    await act(() => new Promise<void>((shown) => requestAnimationFrame(() => shown())))
    expect([document.activeElement === typedIn, document.querySelector(SCREEN)!.contains(document.activeElement)]).toEqual([held, !held])
    typedIn.remove()
  })
})
