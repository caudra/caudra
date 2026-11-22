import { afterEach, expect, test } from "bun:test"
import { act, Profiler } from "react"
import { createRoot, type Root } from "react-dom/client"

import {
  BTW_CATCHUP_FEATURE,
  CANCEL_FEATURE,
  QUEUE_CHANGED,
  QUEUE_GET,
  QUEUE_LANES_FEATURE,
  QUEUE_LIST,
  type OwnerQueue,
  type OwnerQueueItem,
} from "@/acp/controls"
import { Composer } from "#web/composer/composer"
import { BTW_ASK } from "@/acp/btw"
import { textAttachment } from "@/composer/draft"
import { EDIT_GONE, EDIT_SEND } from "@/composer/lanes"
import { StoreContext, type AppStore } from "@/store"
import { listing, opened, REVISION, SESSION, until, type OwnerAgent } from "#web/test/owner-agent"

const PROMPT = "session/prompt"
const QUEUE_EDIT = "_caudra/queue/edit"
const QUEUE_COMMAND = "/queue"
const QUEUED_TEXT = "then rename baz"
const CATCH_UP = "/catchup tool output"
const ATTACHED = "attached notes"
const STASHED = "half-written note"
const TAKEN_OVER_ID = 9
const roots: Root[] = []
globalThis.IS_REACT_ACT_ENVIRONMENT = true

afterEach(() => {
  for (const root of roots.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function entry(id: number, lane: OwnerQueueItem["lane"] = "queue"): OwnerQueueItem {
  return { id, messageId: `m${id}`, lane, controller: null, summary: QUEUED_TEXT, editing: false }
}

function listingOf(revision: number, items: OwnerQueueItem[]): OwnerQueue {
  return { revision, delivery: "separate", items }
}

async function composer(features: string[], listed: OwnerQueue | null = null): Promise<[HTMLElement, OwnerAgent, AppStore]> {
  const agent = listing(features)
  agent.answers[PROMPT] = { stopReason: "end_turn" }
  if (listed) agent.answers[QUEUE_LIST] = listed
  const [store] = await opened(agent)
  if (listed) await store.getState().refreshQueue(SESSION)
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  roots.push(root)
  act(() =>
    root.render(
      <StoreContext.Provider value={store}>
        <Composer session={store.getState().sessions[SESSION]} ready />
      </StoreContext.Provider>
    )
  )
  return [container, agent, store]
}

function type(store: AppStore, text: string) {
  act(() => store.getState().setDraft(SESSION, { text, attachments: [] }))
}

function enter(input: HTMLElement, modifiers: Partial<KeyboardEventInit> = {}) {
  act(() => void input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true, ...modifiers })))
}

function changed(agent: OwnerAgent, queue: OwnerQueue) {
  return act(async () => agent.push({ method: QUEUE_CHANGED, params: { sessionId: SESSION, ...queue } }))
}

test("/catchup opens a side question with the focus instead of sending a chat prompt", async () => {
  const [container, agent, store] = await composer([BTW_CATCHUP_FEATURE])
  agent.answers[BTW_ASK] = { asideId: "aside", runId: 1 }
  type(store, "/catchup tool output")
  enter(container.querySelector("textarea")!)
  await until(() => agent.requests(BTW_ASK).length > 0)
  expect(agent.requests(BTW_ASK)).toEqual([{ sessionId: SESSION, question: "", catchUp: { focus: "tool output" } }])
  expect(agent.requests(PROMPT)).toEqual([])
  expect(store.getState().btwOpen).toBe(SESSION)
  expect(container.querySelector("textarea")!.value).toBe("")
})

test("Ctrl+Shift+Enter with no run going sends the prompt in a session without lanes", async () => {
  const [container, agent, store] = await composer([CANCEL_FEATURE])
  type(store, QUEUED_TEXT)

  enter(container.querySelector("textarea")!, { ctrlKey: true, shiftKey: true })
  await until(() => agent.requests(PROMPT).length === 1)

  expect(agent.requests(PROMPT)).toHaveLength(1)
})

test.each([
  ["a prompt", QUEUED_TEXT, 1, 0],
  ["a side question with an attachment", CATCH_UP, 0, 1],
])("a second Enter before the page redraws after %s sends nothing more", async (_, text, prompts, asides) => {
  const [container, agent, store] = await composer([CANCEL_FEATURE, BTW_CATCHUP_FEATURE])
  agent.answers[BTW_ASK] = { asideId: "aside", runId: 1 }
  act(() => store.getState().setDraft(SESSION, { text, attachments: [textAttachment(ATTACHED)] }))
  const input = container.querySelector("textarea")!

  const press = () => input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }))
  act(() => {
    press()
    press()
  })
  await until(() => agent.requests(PROMPT).length + agent.requests(BTW_ASK).length > 0)
  await act(async () => undefined)

  expect([agent.requests(PROMPT).length, agent.requests(BTW_ASK).length]).toEqual([prompts, asides])
})

test("after /queue, a queue that empties and fills again leaves the message box focused", async () => {
  const [container, agent, store] = await composer([QUEUE_LANES_FEATURE], listingOf(REVISION, [entry(1)]))
  const input = container.querySelector("textarea")!
  type(store, QUEUE_COMMAND)

  enter(input)
  const trayFocused = document.activeElement?.hasAttribute("data-queue-row")
  act(() => input.focus())
  await changed(agent, listingOf(REVISION + 1, []))
  const emptied = container.querySelector('[data-testid="queue-tray"]')
  await changed(agent, listingOf(REVISION + 2, [entry(2)]))

  expect([trayFocused, emptied, container.querySelector('[data-queue-row="2"]') !== null]).toEqual([true, null, true])
  expect(document.activeElement).toBe(input)
})

test("an edit whose prompt moved on to replace the run says so, and Save becomes an ordinary send", async () => {
  const [container, agent, store] = await composer([QUEUE_LANES_FEATURE], listingOf(REVISION, [entry(1)]))
  agent.answers[QUEUE_GET] = { prompt: [{ type: "text", text: QUEUED_TEXT }] }
  await act(() => store.getState().editQueued(SESSION, 1))

  await changed(agent, listingOf(REVISION + 1, [{ ...entry(1, "interrupt"), id: TAKEN_OVER_ID }]))
  const save = container.querySelector<HTMLButtonElement>('[data-testid="queue-edit-save"]')!
  const shown = [container.querySelector('[data-testid="queue-editing"]')?.textContent, save.textContent]
  act(() => save.click())
  await until(() => agent.requests(PROMPT).length === 1)

  expect(shown).toEqual([EDIT_GONE, EDIT_SEND])
  expect(agent.requests(QUEUE_EDIT)).toEqual([])
})

test("a second press on Send for an edit whose prompt moved on leaves the draft it brought back unsent", async () => {
  const [container, agent, store] = await composer([QUEUE_LANES_FEATURE], listingOf(REVISION, [entry(1)]))
  agent.answers[QUEUE_GET] = { prompt: [{ type: "text", text: QUEUED_TEXT }] }
  type(store, STASHED)
  await act(() => store.getState().editQueued(SESSION, 1))
  await changed(agent, listingOf(REVISION + 1, [{ ...entry(1, "interrupt"), id: TAKEN_OVER_ID }]))
  const save = container.querySelector<HTMLButtonElement>('[data-testid="queue-edit-save"]')!

  act(() => {
    save.click()
    save.click()
  })
  await until(() => agent.requests(PROMPT).length === 1)
  await act(async () => undefined)

  expect(agent.requests(PROMPT)).toHaveLength(1)
  expect(store.getState().drafts[SESSION]?.text).toBe(STASHED)
})

test("a listed session that changes leaves the composer as it was while no mention is typed", async () => {
  const agent = listing([])
  const [store] = await opened(agent)
  store.setState({ listed: [{ id: SESSION, cwd: "/repo", title: null, name: "fix the build" }] })
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  roots.push(root)
  let commits = 0
  act(() =>
    root.render(
      <StoreContext.Provider value={store}>
        <Profiler id="composer" onRender={() => commits++}>
          <Composer session={store.getState().sessions[SESSION]} ready />
        </Profiler>
      </StoreContext.Provider>
    )
  )
  const before = commits

  act(() => store.setState({ listed: [{ id: SESSION, cwd: "/repo", title: null, name: "fix the build again" }] }))

  expect(commits).toBe(before)
})
