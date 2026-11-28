import { afterEach, beforeEach, expect, mock, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { DEFAULT_FONT_SIZE } from "@/terminal/font-size"
import { PASTE } from "#web/terminal/clipboard"
import { openTerminalSession, type TerminalSession } from "#web/terminal/session"
import { COMPOSE_ACTIONS, ENTER_LABEL, NOTHING_HELD, TerminalKeys, withHeld } from "#web/terminal/terminal-keys"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const ESC = "\x1b"
const ENTER = "\r"
const FINGER = 7
const TOUCH = "touch"
const DOWN_Y = 100
const SWIPED_Y = 40
const DRAFT = "ls -la"
const [INSERT, SEND] = COMPOSE_ACTIONS

let root: Root
let session: TerminalSession
let typed: string[]

beforeEach(() => {
  typed = []
  const noop = () => undefined
  const element = document.body.appendChild(document.createElement("div"))
  session = openTerminalSession(element, { fontSize: DEFAULT_FONT_SIZE }, {
    input: (data) => void typed.push(data), rtt: () => null, resize: noop, fontSizeSettled: noop, controlHeld: noop,
    title: noop, bell: noop, notify: noop, progress: noop, clipboard: noop, cwd: noop,
    openUrl: noop, openFile: noop,
  })
  root = createRoot(document.body.appendChild(document.createElement("div")))
})

afterEach(() => {
  act(() => root.unmount())
  session.dispose()
  document.body.replaceChildren()
})

function finger(type: string, clientY = DOWN_Y): PointerEvent {
  return new PointerEvent(type, { bubbles: true, cancelable: true, pointerId: FINGER, pointerType: TOUCH, clientY })
}

function fire(target: EventTarget, event: Event) {
  act(() => void target.dispatchEvent(event))
}

function key(name: string): HTMLButtonElement {
  const found = document.querySelector<HTMLButtonElement>(`button[aria-label="${name}"]`)
  if (!found) throw new Error(`no ${name} key`)
  return found
}

function button(text: string | undefined): HTMLButtonElement {
  const found = Array.from(document.querySelectorAll("button")).find((candidate) => candidate.textContent === text)
  if (!found) throw new Error(`no ${text} button`)
  return found
}

function click(target: HTMLButtonElement) {
  fire(target, new MouseEvent("click", { bubbles: true }))
}

/** A finger down on `target`, risen to `liftY`, and lifted. */
function tap(target: HTMLButtonElement, liftY = DOWN_Y) {
  fire(target, finger("pointerdown"))
  if (liftY !== DOWN_Y) fire(target, finger("pointermove", liftY))
  fire(target, finger("pointerup", liftY))
}

function render(overrides: Partial<Parameters<typeof TerminalKeys>[0]> = {}) {
  const handlers = { onPaste: mock(), onKeyboard: mock(), onCompose: mock(), onDraft: mock(), onKey: mock() }
  act(() =>
    root.render(
      <TerminalKeys session={session} held={NOTHING_HELD} keyboardShown={false} composing={false} composeField={{ current: null }} draft="" {...handlers} {...overrides} />
    )
  )
  return handlers
}

test("Enter presses Enter in the terminal, with Alt when Alt is held", () => {
  const { onKey } = render()
  click(key(ENTER_LABEL))
  tap(key("Alt"))
  click(key(ENTER_LABEL))
  expect(typed).toEqual([ENTER, ESC + ENTER])
  expect(onKey).toHaveBeenCalledTimes(3)
})

test("Paste hands the paste to the host", () => {
  const { onPaste } = render()
  click(key(PASTE))
  expect(onPaste).toHaveBeenCalledTimes(1)
})

test("a tap sends a key on release, and a swipe up sends its second label", () => {
  render()
  fire(key("Slash"), finger("pointerdown"))
  expect(typed).toEqual([])
  fire(key("Slash"), finger("pointerup"))
  tap(key("Slash"), SWIPED_Y)
  expect(typed).toEqual(["/", "\\"])
})

test("a locked latch shows as locked", () => {
  render({ held: withHeld(NOTHING_HELD, "Control", true, true) })
  expect(key("Control locked").getAttribute("aria-pressed")).toBe("true")
})

test.each([
  [INSERT!.label, [DRAFT]],
  [SEND!.label, [DRAFT, ENTER]],
])("%s types the draft and empties it", (label, sent) => {
  const { onDraft } = render({ composing: true, draft: DRAFT })
  click(button(label))
  expect(typed).toEqual(sent)
  expect(onDraft).toHaveBeenCalledWith("")
})
