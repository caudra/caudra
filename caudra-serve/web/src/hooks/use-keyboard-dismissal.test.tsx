import { afterEach, beforeEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { useKeyboardDismissal } from "#web/hooks/use-keyboard-dismissal"
import { SLOP_PX } from "#web/lib/edge-swipe"
import { LONG_PRESS_MS } from "#web/lib/long-press"
import { KEEPS_KEYBOARD, KEYBOARD_SURFACE } from "#web/lib/soft-keyboard"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const PROMPT = "prompt"
const COMPOSER_BUTTON = "composer-button"
const BLANK = "blank"
const ACTION = "action"
const SEND = "send"
const CODE = "code"
const CODE_GUTTER = "code-gutter"
const START: [number, number] = [100, 100]
const DRAGGED: [number, number] = [100, 100 + SLOP_PX]
const NUDGED: [number, number] = [100, 100 + SLOP_PX - 1]

let root: Root

function Probe() {
  useKeyboardDismissal()
  return (
    <>
      <div {...{ [KEYBOARD_SURFACE]: "" }}>
        <textarea id={PROMPT} />
        <button id={COMPOSER_BUTTON} />
      </div>
      <p id={BLANK}>Reply text</p>
      <button id={ACTION} />
      <button id={SEND} {...{ [KEEPS_KEYBOARD]: "" }} />
      <div className="cm-editor">
        <div id={CODE_GUTTER} />
        <div id={CODE} contentEditable suppressContentEditableWarning />
      </div>
    </>
  )
}

beforeEach(() => {
  const container = document.createElement("div")
  document.body.append(container)
  root = createRoot(container)
  act(() => root.render(<Probe />))
})

afterEach(() => {
  act(() => root.unmount())
  document.body.replaceChildren()
})

const byId = (id: string) => document.getElementById(id)!

function touch(type: string, id: string, [x, y]: [number, number], time: number) {
  const point = { clientX: x, clientY: y } as Touch
  const event = new TouchEvent(type, { bubbles: true, touches: type === "touchend" ? [] : [point] })
  Object.defineProperty(event, "timeStamp", { value: time })
  byId(id).dispatchEvent(event)
}

function gesture(id: string, points: [number, number][], heldMs = 0) {
  touch("touchstart", id, points[0]!, 0)
  for (const point of points.slice(1)) touch("touchmove", id, point, 0)
  touch("touchend", id, points.at(-1)!, heldMs)
}

test.each<[string, string, [number, number][], number, boolean]>([
  ["drag_on_the_timeline_hides", BLANK, [START, DRAGGED], 0, true],
  ["drag_on_a_button_hides", ACTION, [START, DRAGGED], 0, true],
  ["drag_inside_the_surface_keeps", COMPOSER_BUTTON, [START, DRAGGED], 0, false],
  ["nudge_within_slop_on_a_button_keeps", ACTION, [START, NUDGED], 0, false],
  ["tap_on_blank_content_hides", BLANK, [START], 0, true],
  ["tap_on_a_button_keeps", ACTION, [START], 0, false],
  ["tap_inside_the_surface_keeps", COMPOSER_BUTTON, [START], 0, false],
  ["long_press_on_blank_content_keeps", BLANK, [START], LONG_PRESS_MS, false]
])("%s", (_name, id, points, heldMs, hides) => {
  byId(PROMPT).focus()
  gesture(id, points, heldMs)
  expect(document.activeElement === byId(PROMPT)).toBe(!hides)
})

test("drag_in_a_code_editor_keeps_its_keyboard", () => {
  byId(CODE).focus()
  gesture(CODE_GUTTER, [START, DRAGGED])
  expect(document.activeElement).toBe(byId(CODE))
})

test("two_fingers_never_hide", () => {
  byId(PROMPT).focus()
  const pinch = new TouchEvent("touchstart", { bubbles: true, touches: [{ clientX: 0, clientY: 0 }, { clientX: 50, clientY: 50 }] as Touch[] })
  byId(BLANK).dispatchEvent(pinch)
  touch("touchmove", BLANK, DRAGGED, 0)
  touch("touchend", BLANK, DRAGGED, 0)
  expect(document.activeElement).toBe(byId(PROMPT))
})

test.each([
  ["keeps_keyboard_control_with_a_field_focused_is_prevented", SEND, true, true],
  ["keeps_keyboard_control_with_nothing_focused_passes", SEND, false, false],
  ["other_button_with_a_field_focused_passes", ACTION, true, false]
])("pointerdown_on_%s", (_name, id, focused, prevented) => {
  if (focused) byId(PROMPT).focus()
  const press = new PointerEvent("pointerdown", { bubbles: true, cancelable: true })
  byId(id).dispatchEvent(press)
  expect(press.defaultPrevented).toBe(prevented)
})
