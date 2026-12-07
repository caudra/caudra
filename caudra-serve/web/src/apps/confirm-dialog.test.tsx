import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import type { Confirmation, ConfirmRequest } from "@/apps/api"
import { ALLOW_ONCE, ALWAYS_ALLOW, ConfirmDialog, cutNotice, DECLINE, MAX_INPUT_CHARS, SHOW_ALL } from "./confirm-dialog"

const APP = "tracker"
const REQUEST: ConfirmRequest = {
  tool: "close_issue",
  description: "Closes an issue",
  destructive: true,
  input: { id: 7 },
  connections: [{ role: "tracker", service: "github", connection: "c1", label: "Work GitHub", identity: "ada", methods: ["PATCH"] }],
  approval: "a1",
}
const roots: Root[] = []

globalThis.IS_REACT_ACT_ENVIRONMENT = true

afterEach(() => {
  for (const root of roots.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function show(request: ConfirmRequest = REQUEST): (Confirmation | null)[] {
  const answers: (Confirmation | null)[] = []
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  roots.push(root)
  act(() => root.render(<ConfirmDialog app={APP} request={request} answer={(answer) => answers.push(answer)} />))
  return answers
}

function button(label: string): HTMLButtonElement {
  const found = [...document.querySelectorAll("button")].find((element) => element.textContent === label)
  if (!found) throw new Error(`No ${label} button`)
  return found
}

test("shows the tool, its connections and its input", () => {
  show()
  const dialog = document.querySelector("[data-testid=app-confirm]")!
  expect(dialog.textContent).toContain(`${APP} wants to run ${REQUEST.tool}`)
  const connections = dialog.querySelector("[data-testid=app-confirm-connections]")!.textContent
  expect(connections).toContain("Work GitHub (github) as ada")
  expect(connections).toContain("Connection c1")
  expect(JSON.parse(dialog.querySelector("[data-testid=app-confirm-input]")!.textContent!)).toEqual(REQUEST.input)
  expect(dialog.querySelector("[data-testid=app-confirm-input-cut]")).toBeNull()
})

test("an input too long to show at once says it is cut, and shows the rest when asked", () => {
  const input = { text: "x".repeat(MAX_INPUT_CHARS * 2) }
  const whole = JSON.stringify(input, null, 2)
  show({ ...REQUEST, input })
  const shown = () => document.querySelector("[data-testid=app-confirm-input]")!.textContent
  expect(shown()).toBe(whole.slice(0, MAX_INPUT_CHARS))
  expect(document.querySelector("[data-testid=app-confirm-input-cut]")!.textContent).toContain(cutNotice(whole.length))
  act(() => button(SHOW_ALL).click())
  expect(shown()).toBe(whole)
  expect(document.querySelector("[data-testid=app-confirm-input-cut]")).toBeNull()
})

test.each<[string, Confirmation | null]>([
  [ALLOW_ONCE, "once"],
  [ALWAYS_ALLOW, "remember"],
  [DECLINE, null],
])("%s answers %p", (label, expected) => {
  const answers = show()
  act(() => button(label).click())
  expect(answers).toEqual([expected])
})
