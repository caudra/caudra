import { afterEach, beforeEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { CHANGES_FEATURE, turnChangesSchema, type TurnChanges as Changes } from "@/acp/changes"
import { TurnChanges } from "#web/changes/turn-changes"
import { ABOUT_CHANGES, changedFilesLabel, MAY_MISS_EDITS } from "#web/changes/tree"
import { createAppStore, StoreContext } from "@/store"
import { fakeIntersections, restoreIntersections } from "#web/test/intersection"

const SESSION = "s1"
const MESSAGE = "m1"
const CHANGES: Changes = {
  messageId: MESSAGE,
  files: [{ path: "src/main.ts", kind: "modified", additions: 2, deletions: 1 }],
  omittedFiles: 0,
  mayMissEdits: true
}
const NAMED = "Only edits that tools report are listed. 2 shell commands and 1 subagent ran this turn without reporting file edits. Any edits they made are not listed."
const mounted: Root[] = []

globalThis.IS_REACT_ACT_ENVIRONMENT = true
beforeEach(fakeIntersections)
afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  restoreIntersections()
})

function mount(turn: Changes) {
  const store = createAppStore({
    fetch: () => new Promise(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: queueMicrotask,
    newPromptId: () => "prompt",
    setTimeout: () => () => undefined
  })
  store.setState({ serverFeatures: [CHANGES_FEATURE], turnChanges: { [SESSION]: { turns: { [MESSAGE]: turn }, complete: true } } })
  const container = document.body.appendChild(document.createElement("div"))
  const root = createRoot(container)
  mounted.push(root)
  act(() => root.render(<StoreContext value={store}><TurnChanges sessionId={SESSION} messageId={MESSAGE} /></StoreContext>))
  return container
}

test.each<[Changes["unreportedBy"], string]>([
  [undefined, MAY_MISS_EDITS],
  [[{ tool: "shell", count: 2 }, { tool: "task", count: 1 }], NAMED],
  [[{ tool: "server.update", count: 1 }], "Only edits that tools report are listed. 1 call to the server.update tool ran this turn without reporting file edits. Any edits they made are not listed."]
])("the explanation opens on a button press: %j", async (unreportedBy, explanation) => {
  const container = mount(turnChangesSchema.parse({ ...CHANGES, unreportedBy }))
  const trigger = container.querySelector<HTMLButtonElement>(`button[aria-label="${ABOUT_CHANGES}"]`)!
  const files = [...container.querySelectorAll("button")].find((button) => button.textContent?.includes(changedFilesLabel(1, 2, 1)))!
  expect(trigger).not.toBeNull()
  expect(trigger.getAttribute("aria-expanded")).toBe("false")
  expect(document.body.textContent).not.toContain(explanation)
  expect(files.textContent).toContain("1 file changed (+2 −1)")

  await act(async () => trigger.click())

  expect(trigger.getAttribute("aria-expanded")).toBe("true")
  expect(document.querySelector('[role="dialog"]')?.textContent).toBe(explanation)
  expect(files.getAttribute("aria-expanded")).toBe("false")

  await act(async () => document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true })))

  expect(document.querySelector('[role="dialog"]')).toBeNull()
  expect(trigger.getAttribute("aria-expanded")).toBe("false")
})

test.each<[Changes["unreportedBy"]]>([[undefined], [[]], [[{ tool: "shell", count: 2 }]]])("a turn without files draws no notice: %j", (unreportedBy) => {
  const container = mount({ ...CHANGES, files: [], unreportedBy })
  expect(container.textContent).toBe("")
  expect(container.querySelector('[data-testid="turn-changes"]')).toBeNull()
  expect(container.querySelector("button")).toBeNull()
})

test("a complete list of edits needs no notice", () => {
  const container = mount({ ...CHANGES, mayMissEdits: false })
  expect(container.querySelector('[data-testid="turn-changes"]')).not.toBeNull()
  expect(container.querySelector(`button[aria-label="${ABOUT_CHANGES}"]`)).toBeNull()
})

test("an explicit empty count suppresses the legacy warning beside listed files", () => {
  const container = mount({ ...CHANGES, unreportedBy: [] })
  expect(container.querySelector('[data-testid="turn-changes"]')).not.toBeNull()
  expect(container.querySelector(`button[aria-label="${ABOUT_CHANGES}"]`)).toBeNull()
  expect(container.textContent).not.toContain(MAY_MISS_EDITS)
})
