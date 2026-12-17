import { afterEach, expect, mock, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { CHANGES_FEATURE, turnChangesSchema, type TurnChanges as Changes } from "@/acp/changes"
import { changedFilesLabel, MAY_MISS_EDITS } from "#web/changes/tree"
import { TranscriptContext } from "@/chat/transcript"
import { TURN_DETAILS } from "@/chat/turn/facts"
import { TurnFooter } from "#web/chat/turn/footer"
import { createAppStore, StoreContext } from "@/store"
import { sourceOf } from "@/test/transcript"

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
afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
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
  const changeDiff = mock(async () => ({ source: SESSION, path: "src/main.ts", kind: "modified" as const, edits: [{ type: "tooLarge" as const }], truncated: true }))
  store.setState({ serverFeatures: [CHANGES_FEATURE], turnChanges: { [SESSION]: { turns: { [MESSAGE]: turn }, complete: true } }, changeDiff })
  const container = document.body.appendChild(document.createElement("div"))
  const root = createRoot(container)
  mounted.push(root)
  const source = sourceOf([MESSAGE, "other"].map((id) => ({ type: "message", key: `user:${id}`, role: "user", text: id })))
  act(() => root.render(
    <StoreContext value={store}>
      <TranscriptContext value={source}>
        <TurnFooter sessionId={SESSION} messageId={MESSAGE} />
        <TurnFooter sessionId={SESSION} messageId="other" />
      </TranscriptContext>
    </StoreContext>
  ))
  return { container, changeDiff }
}

test.each<[Changes["unreportedBy"], string]>([
  [undefined, MAY_MISS_EDITS],
  [[{ tool: "shell", count: 2 }, { tool: "task", count: 1 }], NAMED],
  [[{ tool: "server.update", count: 1 }], "Only edits that tools report are listed. 1 call to the server.update tool ran this turn without reporting file edits. Any edits they made are not listed."]
])("turn info includes the incomplete history explanation: %j", async (unreportedBy, explanation) => {
  const { container } = mount(turnChangesSchema.parse({ ...CHANGES, unreportedBy }))
  const trigger = container.querySelector<HTMLButtonElement>('[data-testid="turn-facts"]')!
  expect(container.textContent).toBe("")
  expect(container.querySelectorAll("button")).toHaveLength(1)
  expect(trigger.getAttribute("aria-label")).toBe(TURN_DETAILS)

  await act(async () => trigger.click())

  expect(trigger.getAttribute("aria-expanded")).toBe("true")
  const details = document.querySelector('[data-testid="turn-facts-details"]')!
  expect(details.textContent).toContain(explanation)
  expect(details.textContent).toContain(changedFilesLabel(1, 2, 1))

  await act(async () => document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true })))

  expect(document.querySelector('[role="dialog"]')).toBeNull()
  expect(trigger.getAttribute("aria-expanded")).toBe("false")
})

test.each<[Changes["unreportedBy"]]>([[undefined], [[]], [[{ tool: "shell", count: 2 }]]])("a turn without files draws no notice: %j", (unreportedBy) => {
  const { container } = mount({ ...CHANGES, files: [], unreportedBy })
  expect(container.textContent).toBe("")
  expect(container.querySelector('[data-testid="turn-changes"]')).toBeNull()
  expect(container.querySelector("button")).toBeNull()
})

test("turn details load only the opened file's own diff and retain omission notices", async () => {
  const { container, changeDiff } = mount({ ...CHANGES, mayMissEdits: false, omittedFiles: 2 })
  await act(async () => container.querySelector("button")!.click())
  const details = document.querySelector('[data-testid="turn-facts-details"]')!
  expect(details.textContent).not.toContain(MAY_MISS_EDITS)
  expect(details.textContent).toContain(changedFilesLabel(3, 2, 1))
  expect(details.textContent).toContain("2 more files are not listed.")
  expect(changeDiff).not.toHaveBeenCalled()
  const file = [...details.querySelectorAll("button")].find((button) => button.textContent.includes("main.ts"))!
  await act(async () => file.click())
  expect(changeDiff).toHaveBeenCalledWith(SESSION, MESSAGE, "src/main.ts")
  expect(details.textContent).toContain("Open in Files")
  expect(details.textContent).toContain("This edit is too large to show here.")
  expect(details.textContent).toContain("An edit's result was cut short when it ran.")
})

test("an explicit empty count suppresses the legacy warning beside listed files", async () => {
  const { container } = mount({ ...CHANGES, unreportedBy: [] })
  await act(async () => container.querySelector("button")!.click())
  expect(document.body.textContent).not.toContain(MAY_MISS_EDITS)
})
