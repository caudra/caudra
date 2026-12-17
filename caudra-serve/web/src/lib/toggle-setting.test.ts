import { afterEach, expect, test } from "bun:test"
import { act, createElement } from "react"
import { createRoot, type Root } from "react-dom/client"

import { toggleSetting } from "#web/lib/toggle-setting"

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const KEY = "caudra-test-toggle"
const STORED = { on: "on", off: "off" }

type Setting = ReturnType<ReturnType<typeof toggleSetting>>
const roots: Root[] = []

afterEach(() => {
  act(() => { for (const root of roots.splice(0)) root.unmount() })
  localStorage.removeItem(KEY)
})

/** The setting as a mounted component reads it, kept up to date. */
function mount(useSetting: () => Setting): { current: Setting } {
  const seen = {} as { current: Setting }
  const Probe = () => { seen.current = useSetting(); return null }
  const root = createRoot(document.createElement("div"))
  roots.push(root)
  act(() => root.render(createElement(Probe)))
  return seen
}

test.each([
  ["on unless turned off", true, null, true],
  ["on unless turned off, turned off", true, "off", false],
  ["off unless turned on", false, null, false],
  ["off unless turned on, turned on", false, "on", true],
])("a setting %s reads its stored choice", (_, fallback, stored, expected) => {
  if (stored !== null) localStorage.setItem(KEY, stored)
  expect(mount(toggleSetting(KEY, { ...STORED, fallback })).current[0]).toBe(expected)
})

test("a choice is stored and every reader follows it", () => {
  const useSetting = toggleSetting(KEY, { ...STORED, fallback: false })
  const first = mount(useSetting)
  const second = mount(useSetting)
  act(() => first.current[1](true))
  expect(localStorage.getItem(KEY)).toBe("on")
  expect(second.current[0]).toBe(true)
})

test("a choice another tab stores reaches this tab's readers", () => {
  const setting = mount(toggleSetting(KEY, { ...STORED, fallback: false }))
  localStorage.setItem(KEY, STORED.on)
  act(() => { dispatchEvent(new StorageEvent("storage", { key: KEY, newValue: STORED.on })) })
  expect(setting.current[0]).toBe(true)
})

test("a choice storage refuses lasts until the page reloads", () => {
  const setting = mount(toggleSetting(KEY, { ...STORED, fallback: false }))
  const storage = Object.getOwnPropertyDescriptor(globalThis, "localStorage")!
  const refusing = { getItem: () => null, setItem: () => { throw new Error("full") } }
  Object.defineProperty(globalThis, "localStorage", { value: refusing, configurable: true })
  try {
    act(() => setting.current[1](true))
  } finally {
    Object.defineProperty(globalThis, "localStorage", storage)
  }
  expect(setting.current[0]).toBe(true)
  expect(localStorage.getItem(KEY)).toBeNull()
})
