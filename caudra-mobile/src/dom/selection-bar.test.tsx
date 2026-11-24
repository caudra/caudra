/** @jest-environment jsdom */
import { afterEach, beforeEach, expect, jest, test } from "@jest/globals"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { SelectionBar, type SelectionAction } from "~/dom/selection-bar"

const COPY = "Copy"
const SELECTED = "word42"
const FINGER = 7
const TOUCH = "touch"

let screen: HTMLDivElement
let root: Root
let selected: string
const copied = jest.fn<SelectionAction["act"]>()
const acted = jest.fn()

function bar(shown: boolean) {
  act(() => root.render(shown ? <SelectionBar top={0} actions={[{ label: COPY, act: copied }]} selected={() => selected} onAct={acted} /> : null))
}

function copyButton(): HTMLButtonElement {
  const button = Array.from(screen.querySelectorAll("button")).find((candidate) => candidate.textContent === COPY)
  if (!button) throw new Error("the bar shows no Copy button")
  return button
}

/** A pointer event as the WebView sends it. jsdom has no `PointerEvent`. */
function pointerEvent(type: string, pointerType: string, pointerId = FINGER): MouseEvent {
  const event = new MouseEvent(type, { bubbles: true, cancelable: true })
  Object.defineProperties(event, { pointerId: { value: pointerId }, pointerType: { value: pointerType } })
  return event
}

function fire(target: EventTarget, event: Event) {
  act(() => void target.dispatchEvent(event))
}

beforeEach(() => {
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true })
  screen = document.createElement("div")
  const container = document.createElement("div")
  screen.append(container)
  document.body.append(screen)
  root = createRoot(container)
  selected = SELECTED
  bar(true)
})

afterEach(() => {
  act(() => root.unmount())
  screen.remove()
  copied.mockReset()
  acted.mockReset()
})

test("copies_the_text_selected_as_the_finger_went_down_after_the_selection_and_bar_went_away", () => {
  fire(copyButton(), pointerEvent("pointerdown", TOUCH))
  selected = ""
  bar(false)
  fire(document.body, pointerEvent("pointerup", TOUCH))
  fire(document.body, pointerEvent("click", TOUCH))
  expect(copied.mock.calls).toEqual([[SELECTED]])
  expect(acted).toHaveBeenCalledTimes(1)
})

test("acts_once_for_a_tap_whose_click_follows_its_lift", () => {
  const button = copyButton()
  fire(button, pointerEvent("pointerdown", TOUCH))
  fire(button, pointerEvent("pointerup", TOUCH))
  fire(button, pointerEvent("click", TOUCH))
  expect(copied.mock.calls).toEqual([[SELECTED]])
})

test("does_nothing_for_a_finger_the_system_took", () => {
  fire(copyButton(), pointerEvent("pointerdown", TOUCH))
  fire(document.body, pointerEvent("pointercancel", TOUCH))
  fire(document.body, pointerEvent("pointerup", TOUCH))
  expect(copied).not.toHaveBeenCalled()
})

test("ignores_the_lift_of_another_finger", () => {
  fire(copyButton(), pointerEvent("pointerdown", TOUCH))
  fire(document.body, pointerEvent("pointerup", TOUCH, FINGER + 1))
  expect(copied).not.toHaveBeenCalled()
  fire(document.body, pointerEvent("pointerup", TOUCH))
  expect(copied.mock.calls).toEqual([[SELECTED]])
})

test("acts_for_a_screen_reader_click_with_no_pointer", () => {
  fire(copyButton(), pointerEvent("click", ""))
  expect(copied.mock.calls).toEqual([[SELECTED]])
  expect(acted).toHaveBeenCalledTimes(1)
})

test("keeps_its_touch_from_the_screen_under_it", () => {
  const heard = jest.fn()
  for (const type of ["touchstart", "pointerdown"]) screen.addEventListener(type, heard)
  fire(copyButton(), new Event("touchstart", { bubbles: true }))
  fire(copyButton(), pointerEvent("pointerdown", TOUCH))
  expect(heard).not.toHaveBeenCalled()
  fire(document.body, pointerEvent("pointercancel", TOUCH))
})
