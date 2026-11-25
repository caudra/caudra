import { afterEach, beforeEach, describe, expect, jest, mock, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { DEFAULT_FONT_SIZE } from "@/terminal/font-size"
import { COPY, PASTE, SELECT_ALL } from "#web/terminal/clipboard"
import { renderService } from "#web/terminal/measure"
import { OPEN_FILE, OPEN_LINK, SelectionBar, SelectionOverlay, type SelectionAction } from "#web/terminal/selection-overlay"
import { openTerminalSession, type TerminalSession } from "#web/terminal/session"
import { LONG_PRESS_MS } from "#web/terminal/touch"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const SELECTED = "word42"
const LINK = "https://caudra.ai/docs"
const FILE = "src/main.rs:4"
const FINGER = 7
const TOUCH = "touch"
const CELL_WIDTH = 10
const CELL_HEIGHT = 20

let root: Root
let session: TerminalSession | null = null

beforeEach(() => {
  const container = document.body.appendChild(document.createElement("div"))
  root = createRoot(container)
})

afterEach(() => {
  act(() => root.unmount())
  session?.dispose()
  session = null
  document.body.replaceChildren()
})

/** A finger's pointer event, as the WebView sends it. */
function finger(type: string, pointerId = FINGER, pointerType = TOUCH): PointerEvent {
  return new PointerEvent(type, { bubbles: true, cancelable: true, pointerId, pointerType })
}

function fire(target: EventTarget, event: Event) {
  act(() => void target.dispatchEvent(event))
}

function button(label: string): HTMLButtonElement | undefined {
  return Array.from(document.querySelectorAll("button")).find((candidate) => candidate.textContent === label)
}

function labels(): string[] {
  return Array.from(document.querySelectorAll("button"), (candidate) => candidate.textContent ?? "")
}

/** Presses `label` with a finger and lifts it, as a tap on the bar does. */
function tapBar(label: string) {
  const pressed = button(label)
  if (!pressed) throw new Error(`the bar shows no ${label} button`)
  fire(pressed, finger("pointerdown"))
  fire(pressed, finger("pointerup"))
  fire(pressed, finger("click"))
}

describe("the bar", () => {
  let selected = SELECTED
  const copied = mock<SelectionAction["act"]>()
  const acted = mock()
  const bar = (shown: boolean) =>
    act(() => root.render(shown ? <SelectionBar top={0} actions={[{ label: COPY, act: copied }]} selected={() => selected} onAct={acted} /> : null))
  const copyButton = () => button(COPY)!

  beforeEach(() => {
    selected = SELECTED
    copied.mockReset()
    acted.mockReset()
    bar(true)
  })

  test("copies the text selected as the finger went down after the selection and bar went away", () => {
    fire(copyButton(), finger("pointerdown"))
    selected = ""
    bar(false)
    fire(document.body, finger("pointerup"))
    fire(document.body, finger("click"))
    expect(copied.mock.calls).toEqual([[SELECTED]])
    expect(acted).toHaveBeenCalledTimes(1)
  })

  test("acts once for a tap whose click follows its lift", () => {
    tapBar(COPY)
    expect(copied.mock.calls).toEqual([[SELECTED]])
  })

  test("does nothing for a finger the system took", () => {
    fire(copyButton(), finger("pointerdown"))
    fire(document.body, finger("pointercancel"))
    fire(document.body, finger("pointerup"))
    expect(copied).not.toHaveBeenCalled()
  })

  test("ignores the lift of another finger", () => {
    fire(copyButton(), finger("pointerdown"))
    fire(document.body, finger("pointerup", FINGER + 1))
    expect(copied).not.toHaveBeenCalled()
    fire(document.body, finger("pointerup"))
    expect(copied.mock.calls).toEqual([[SELECTED]])
  })

  test("acts for a screen reader's click with no pointer", () => {
    act(() => copyButton().click())
    expect(copied.mock.calls).toEqual([[SELECTED]])
    expect(acted).toHaveBeenCalledTimes(1)
  })

  test("keeps its touch from the screen under it", () => {
    const heard = mock()
    for (const type of ["touchstart", "pointerdown"]) document.body.addEventListener(type, heard)
    fire(copyButton(), new Event("touchstart", { bubbles: true }))
    fire(copyButton(), finger("pointerdown"))
    expect(heard).not.toHaveBeenCalled()
    fire(document.body, finger("pointercancel"))
  })
})

/** A terminal showing `line` with the overlay beside it, as the app lays them out. */
async function overlaid(line: string) {
  const element = document.body.appendChild(document.createElement("div"))
  const noop = () => undefined
  const opened = openTerminalSession(element, { fontSize: DEFAULT_FONT_SIZE, touchSelects: true }, {
    input: noop, rtt: () => null, resize: noop, fontSizeSettled: noop, controlHeld: noop,
    title: noop, bell: noop, notify: noop, progress: noop, clipboard: noop, cwd: noop,
    openUrl: noop, openFile: noop,
  })
  session = opened
  const css = renderService(opened.xterm).dimensions!.css
  Object.assign(css.cell, { width: CELL_WIDTH, height: CELL_HEIGHT })
  await new Promise<void>((done) => opened.write(new TextEncoder().encode(line), done))
  const handlers = { onCopy: mock(), onPaste: mock(), onOpenUrl: mock(), onOpenFile: mock(), onAct: mock() }
  act(() => root.render(<SelectionOverlay session={opened} {...handlers} />))
  return { session: opened, handlers }
}

test("a selection shows its bar, whose Copy copies it and clears it", async () => {
  const { session, handlers } = await overlaid(SELECTED)
  expect(labels()).toEqual([])
  act(() => session.xterm.select(0, 0, SELECTED.length))
  expect(labels()).toEqual([COPY, PASTE, SELECT_ALL])
  tapBar(COPY)
  expect(handlers.onCopy.mock.calls).toEqual([[SELECTED]])
  expect(handlers.onAct).toHaveBeenCalledTimes(1)
  expect(session.xterm.hasSelection()).toBe(false)
  expect(labels()).toEqual([])
})

test("the bar's Paste clears the selection and pastes", async () => {
  const { session, handlers } = await overlaid(SELECTED)
  act(() => session.xterm.select(0, 0, SELECTED.length))
  tapBar(PASTE)
  expect(handlers.onPaste).toHaveBeenCalledTimes(1)
  expect(session.xterm.hasSelection()).toBe(false)
})

test.each<[string, string, string, "onOpenUrl" | "onOpenFile", unknown]>([
  ["a link", LINK, OPEN_LINK, "onOpenUrl", LINK],
  ["a file", FILE, OPEN_FILE, "onOpenFile", { path: "src/main.rs", line: 4 }],
])("selected, %s opens from the bar", async (_, line, label, handler, opened) => {
  const { session, handlers } = await overlaid(line)
  act(() => session.xterm.select(0, 0, line.length))
  tapBar(label)
  expect(handlers[handler].mock.calls).toEqual([[opened]])
  expect(session.xterm.hasSelection()).toBe(false)
})

test("a long press shows the bar again on the link a cleared selection held", async () => {
  const { session } = await overlaid(LINK)
  const element = session.xterm.element!.parentElement!
  const longPress = () => {
    const touches = [new Touch({ identifier: 0, target: element, clientX: CELL_WIDTH / 2, clientY: CELL_HEIGHT / 2 })]
    act(() => {
      element.dispatchEvent(new TouchEvent("touchstart", { touches, cancelable: true }))
      jest.advanceTimersByTime(LONG_PRESS_MS)
      element.dispatchEvent(new TouchEvent("touchend", { touches: [], cancelable: true }))
    })
  }
  jest.useFakeTimers()
  try {
    longPress()
    expect(labels()).toEqual([COPY, PASTE, SELECT_ALL, OPEN_LINK])
    tapBar(COPY)
    expect(labels()).toEqual([])
    longPress()
  } finally {
    jest.useRealTimers()
  }
  expect(session.xterm.getSelection()).toBe(LINK)
  expect(labels()).toEqual([COPY, PASTE, SELECT_ALL, OPEN_LINK])
})
