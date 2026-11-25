import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { ChatPane } from "#web/chat/chat-pane"
import { notSentText } from "@/chat/machine/prompts"
import { StoreContext } from "@/store"
import { EVERY_SESSION, type GateScope } from "@/store/send-gate"
import { notices, opened, SESSION, until } from "#web/test/owner-agent"

const PROMPT = "session/prompt"
const TEXT = "Total the second quarter."
const SHEET = "/proj/budget.xlsx"
const UNSAVED = "budget.xlsx changed on disk since it was opened"
const NOTICE = '[data-testid="notice"]'
const WORKING = '[data-testid="status-activity"][data-activity="working"]'
const roots: Root[] = []
globalThis.IS_REACT_ACT_ENVIRONMENT = true

afterEach(() => {
  for (const root of roots.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

test.each<[string, GateScope]>([
  ["its session", SESSION],
  ["every session", EVERY_SESSION],
])("a prompt whose edits for %s did not save says why in the chat, with the prompt back in the box and nothing sent", async (_, scope) => {
  const [store, agent] = await opened()
  store.getState().flushBeforeSend(scope, SHEET, () => Promise.reject(new Error(UNSAVED)))
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  roots.push(root)
  act(() =>
    root.render(
      <StoreContext.Provider value={store}>
        <ChatPane sessionId={SESSION} />
      </StoreContext.Provider>
    )
  )
  const input = container.querySelector("textarea")!
  act(() => store.getState().setDraft(SESSION, { text: TEXT, attachments: [] }))
  await act(async () => {
    input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }))
    await until(() => notices(store).length > 0)
  })

  expect(container.querySelector(NOTICE)?.textContent).toBe(notSentText(UNSAVED))
  expect(input.value).toBe(TEXT)
  expect(container.querySelector(WORKING)).toBeNull()
  expect(agent.requests(PROMPT)).toEqual([])
})
