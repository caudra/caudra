import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import type { Confirmation, ConfirmRequest } from "@/apps/api"
import { LARGE_NODES } from "@/chat/json-tree-rows"
import { ALLOW_ONCE, ALWAYS_ALLOW, ConfirmDialog, DECLINE } from "./confirm-dialog"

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

async function show(request: ConfirmRequest = REQUEST): Promise<(Confirmation | null)[]> {
  const answers: (Confirmation | null)[] = []
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  roots.push(root)
  await act(async () => {
    root.render(<ConfirmDialog app={APP} request={request} answer={(answer) => answers.push(answer)} />)
    await import("#web/chat/tools/bodies/json-viewer")
  })
  return answers
}

function button(label: string): HTMLButtonElement {
  const found = [...document.querySelectorAll("button")].find((element) => element.textContent === label)
  if (!found) throw new Error(`No ${label} button`)
  return found
}

test("shows the tool, its connections and its input as a JSON tree", async () => {
  await show()
  const dialog = document.querySelector("[data-testid=app-confirm]")!
  expect(dialog.textContent).toContain(`${APP} wants to run ${REQUEST.tool}`)
  const connections = dialog.querySelector("[data-testid=app-confirm-connections]")!.textContent
  expect(connections).toContain("Work GitHub (github) as ada")
  expect(connections).toContain("Connection c1")
  expect(dialog.querySelector('[data-testid=app-confirm-input] [role="tree"] [data-path="/id"]')?.textContent).toContain("7")
})

test("opens a large input, so the user sees what the tool gets", async () => {
  const notes = Array.from({ length: LARGE_NODES }, (_, index) => `note ${index}`)
  await show({ ...REQUEST, input: { notes } })
  const input = document.querySelector("[data-testid=app-confirm-input] [role=tree]")!
  expect(input.querySelector('[data-path="/notes/0"]')?.textContent).toContain(notes[0])
})

test.each<[string, Confirmation | null]>([
  [ALLOW_ONCE, "once"],
  [ALWAYS_ALLOW, "remember"],
  [DECLINE, null],
])("%s answers %p", async (label, expected) => {
  const answers = await show()
  act(() => button(label).click())
  expect(answers).toEqual([expected])
})
