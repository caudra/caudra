import { afterEach, beforeEach, expect, spyOn, test, type Mock } from "bun:test"

import { COARSE_POINTER, hideKeyboard, isTextField, moveKeyboardTo, wouldOpenKeyboard } from "#web/lib/soft-keyboard"

let media: Mock<typeof matchMedia>
let coarse = true

beforeEach(() => {
  coarse = true
  media = spyOn(window, "matchMedia").mockImplementation(
    query => ({ matches: query === COARSE_POINTER && coarse, media: query }) as unknown as MediaQueryList
  )
})

afterEach(() => {
  media.mockRestore()
  document.body.replaceChildren()
})

function field(html: string): HTMLElement {
  const holder = document.createElement("div")
  holder.innerHTML = html
  document.body.append(holder)
  return holder.firstElementChild as HTMLElement
}

test.each([
  ["text_input", "<input>", true],
  ["search_input", '<input type="search">', true],
  ["number_input", '<input type="number">', true],
  ["checkbox", '<input type="checkbox">', false],
  ["range", '<input type="range">', false],
  ["file", '<input type="file">', false],
  ["read_only_input", "<input readonly>", false],
  ["disabled_textarea", "<textarea disabled></textarea>", false],
  ["textarea", "<textarea></textarea>", true],
  ["content_editable", '<div contenteditable="true"></div>', true],
  ["content_editable_false", '<div contenteditable="false"></div>', false],
  ["button", "<button></button>", false],
  ["select", "<select></select>", false]
])("is_text_field_%s", (_name, html, expected) => {
  expect(isTextField(field(html))).toBe(expected)
})

test.each([
  ["coarse_pointer_nothing_focused", true, false, true],
  ["coarse_pointer_field_focused", true, true, false],
  ["fine_pointer_nothing_focused", false, false, false]
])("would_open_keyboard_%s", (_name, isCoarse, focused, expected) => {
  coarse = isCoarse
  const prompt = field("<textarea></textarea>")
  if (focused) field("<input>").focus()
  expect(wouldOpenKeyboard(prompt)).toBe(expected)
  expect(moveKeyboardTo(prompt)).toBe(!expected)
  expect(document.activeElement === prompt).toBe(!expected)
})

test("move_keyboard_to_focuses_a_button_with_the_keyboard_down", () => {
  const button = field("<button></button>")
  expect(moveKeyboardTo(button)).toBe(true)
  expect(document.activeElement).toBe(button)
})

test.each([
  ["text_field", "<textarea></textarea>", false],
  ["button", "<button></button>", true]
])("hide_keyboard_with_a_focused_%s", (_name, html, keepsFocus) => {
  const element = field(html)
  element.focus()
  hideKeyboard()
  expect(document.activeElement === element).toBe(keepsFocus)
})
