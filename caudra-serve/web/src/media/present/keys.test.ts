import { expect, test } from "bun:test"

import { commandOf, overviewMove, typedNumber, type Command, type KeyPress } from "./keys"

const press = (key: string, modifiers: Partial<KeyPress> = {}): KeyPress => ({ key, shiftKey: false, ctrlKey: false, metaKey: false, altKey: false, ...modifiers })
const SHIFT = { shiftKey: true }

test.each<[KeyPress, Command | null]>([
  [press("ArrowRight"), "next-step"],
  [press(" "), "next-step"],
  [press("PageDown"), "next-step"],
  [press("ArrowLeft"), "previous-step"],
  [press(" ", SHIFT), "previous-step"],
  [press("PageUp"), "previous-step"],
  [press("ArrowDown"), "next-slide"],
  [press("ArrowRight", SHIFT), "next-slide"],
  [press("ArrowUp"), "previous-slide"],
  [press("ArrowLeft", SHIFT), "previous-slide"],
  [press("Home"), "first"],
  [press("End"), "last"],
  [press("7"), "7"],
  [press("7", SHIFT), "7"],
  [press("Enter"), "enter"],
  [press("Escape"), "escape"],
  [press("f"), "fullscreen"],
  [press("o"), "overview"],
  [press("g"), "go-to"],
  [press("b"), "black"],
  [press("."), "black"],
  [press("w"), "white"],
  [press("?", SHIFT), "help"],
  [press("F", SHIFT), null],
  [press("ArrowRight", { ctrlKey: true }), null],
  [press("ArrowRight", { metaKey: true }), null],
  [press("f", { altKey: true }), null],
  [press("x"), null],
  [press("d"), "draw"],
  [press("e"), "eraser"],
  [press("z"), "undo"],
  [press("Z", SHIFT), "redo"],
  [press("c"), "clear-ink"],
  [press("z", { ctrlKey: true }), null],
  [press("F"), "fullscreen"],
  [press("z", SHIFT), "redo"],
  [press("а", { code: "KeyF" }), "fullscreen"],
  [press("Я", { code: "KeyZ", shiftKey: true }), "redo"],
  [press("u", { code: "KeyF" }), null],
])("%o gives %p", (pressed, command) => {
  expect(commandOf(pressed)).toBe(command)
})

test.each<[KeyPress, Command | null]>([
  [press("z", { ctrlKey: true }), "undo"],
  [press("z", { metaKey: true }), "undo"],
  [press("Z", { ctrlKey: true, shiftKey: true }), "redo"],
  [press("y", { ctrlKey: true }), "redo"],
  [press("ArrowRight", { ctrlKey: true }), null],
  [press("z", { ctrlKey: true, altKey: true }), null],
  [press("d"), "draw"],
])("in ink mode %o gives %p", (pressed, command) => {
  expect(commandOf(pressed, true)).toBe(command)
})

test.each([
  ["", "1", "1"],
  ["1", "2", "12"],
  ["", "0", ""],
  ["1234", "5", "1234"],
] as const)("typing %p then %p reads %p", (typed, digit, number) => {
  expect(typedNumber(typed, digit, 4)).toBe(number)
})

/** A grid of 10 slides in 4 columns: 0-3, 4-7, 8-9. */
test.each<[number, Command, number | null]>([
  [5, "next-step", 6],
  [5, "previous-step", 4],
  [5, "next-slide", 9],
  [5, "previous-slide", 1],
  [7, "next-slide", 7],
  [1, "previous-slide", 1],
  [9, "next-step", 9],
  [5, "first", 0],
  [5, "last", 9],
  [5, "help", null],
])("the overview's selection moves from %d on %p to %p", (from, command, to) => {
  expect(overviewMove(from, command, 4, 10)).toBe(to)
})
