import { expect, test } from "bun:test"
import { forwardRef, lazy, memo } from "react"

import { isComponent } from "./component"

function App() {
  return null
}

test.each([
  ["a function", App],
  ["a memo", memo(App)],
  ["a forwardRef", forwardRef(App)],
  ["a lazy", lazy(async () => ({ default: App }))],
])("takes %s as the app's component", (_, value) => {
  expect(isComponent(value)).toBe(true)
})

test.each([null, undefined, "App", 1, {}, { default: App }])("refuses %p", (value) => {
  expect(isComponent(value)).toBe(false)
})
