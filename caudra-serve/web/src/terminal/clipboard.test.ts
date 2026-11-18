import { expect, test } from "bun:test"

import { opensMenu, pastesOnKey, type MenuPress } from "#web/terminal/clipboard"

const KEY = { type: "keydown", key: "v", code: "KeyV", ctrlKey: true, altKey: false, metaKey: false }
const MAC = true
const ELSEWHERE = false

test.each<[string, Partial<typeof KEY>, boolean, boolean]>([
  ["Ctrl+V", {}, ELSEWHERE, true],
  ["Ctrl+Shift+V", { key: "V" }, ELSEWHERE, true],
  ["Ctrl+V on a Cyrillic layout", { key: "м" }, ELSEWHERE, true],
  ["Ctrl+V on a layout with v elsewhere", { key: "v", code: "Period" }, ELSEWHERE, true],
  ["Ctrl+Alt+V", { altKey: true }, ELSEWHERE, false],
  ["Ctrl+Cmd+V", { metaKey: true }, ELSEWHERE, false],
  ["Cmd+V", { ctrlKey: false, metaKey: true }, ELSEWHERE, false],
  ["Ctrl+V released", { type: "keyup" }, ELSEWHERE, false],
  ["Ctrl+C", { key: "c", code: "KeyC" }, ELSEWHERE, false],
  ["Ctrl+V on a Mac", {}, MAC, false],
])("%s pastes: %p", (_, change, mac, pastes) => {
  expect(pastesOnKey({ ...KEY, ...change }, mac)).toBe(pastes)
})

const PLAIN: MenuPress = { mouseTracking: false, shiftKey: false, altKey: false, pointerType: "mouse" }
const TRACKING: MenuPress = { ...PLAIN, mouseTracking: true }

test.each<[string, MenuPress, boolean, boolean]>([
  ["a right-click", PLAIN, ELSEWHERE, true],
  ["a right-click on a Mac", PLAIN, MAC, true],
  ["a right-click a program tracks", TRACKING, ELSEWHERE, false],
  ["a right-click a program tracks on a Mac", TRACKING, MAC, false],
  ["Shift+right-click a program tracks", { ...TRACKING, shiftKey: true }, ELSEWHERE, true],
  ["Shift+right-click a program tracks on a Mac", { ...TRACKING, shiftKey: true }, MAC, false],
  ["Option+right-click a program tracks on a Mac", { ...TRACKING, altKey: true }, MAC, true],
  ["Alt+right-click a program tracks", { ...TRACKING, altKey: true }, ELSEWHERE, false],
  ["a touch and hold a program tracks", { ...TRACKING, pointerType: "touch" }, ELSEWHERE, true],
  ["a pen a program tracks", { ...TRACKING, pointerType: "pen" }, ELSEWHERE, false],
])("%s opens the menu: %p", (_, press, mac, opens) => {
  expect(opensMenu(press, mac)).toBe(opens)
})
