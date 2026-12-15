import { afterEach, expect, mock, spyOn, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import type { ChatPlacement } from "@/center/model"
import type { Draft } from "@/composer/draft"
import { SELF_NODE, type NodeId } from "@/lib/node"
import type { Project } from "@/projects/api"
import SessionStarter, { CHOOSE_PLACE } from "#web/sessions/session-starter"
import { createAppStore, StoreContext } from "@/store"

const STARTED = "s-started"
const PROMPT = "Fix the failing build"
const APP: Project = { id: "app", root: "/work/app", name: "app", worktrees: null, sessions: [] }
const PLACEMENT: ChatPlacement = { group: "main" }

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  mock.restore()
})

function mountStarter({ cwd, sends, projectTree = [APP], setup }: { cwd?: string; sends?: boolean; projectTree?: Project[] | null; setup?: () => Response } = {}) {
  spyOn(globalThis, "fetch").mockImplementation((() => new Promise<Response>(() => undefined)) as unknown as typeof globalThis.fetch)
  const store = createAppStore({
    fetch: (async (path: string) => path === "/api/setup" && setup ? setup() : Response.json([])) as unknown as typeof globalThis.fetch,
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  const newSession = mock(async (_cwd: string, _model?: string, _node?: NodeId, _placement?: ChatPlacement) => {
    store.setState({ activeSessionId: STARTED })
    return STARTED
  })
  const submitDraft = mock((_session: string, _draft: Draft, _delivery: string) => true)
  const setDraft = mock((_session: string, _draft: Draft) => undefined)
  const complete = mock((_session: string) => undefined)
  store.setState({ nodeListing: { kind: "listed", nodes: [] }, projectTree, newSession, submitDraft, setDraft, refreshProjects: async () => undefined })
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  act(() =>
    root.render(
      <StoreContext.Provider value={store}>
        <SessionStarter place={cwd === undefined ? undefined : { cwd }} placement={PLACEMENT} sends={sends} complete={complete} />
      </StoreContext.Provider>
    )
  )
  return { store, container, newSession, submitDraft, setDraft, complete }
}

const chip = (container: HTMLElement) => container.querySelector('[data-testid="place-chip"]')!

function write(container: HTMLElement, text: string) {
  const field = container.querySelector<HTMLTextAreaElement>('[data-testid="starter-prompt"]')!
  const setValue = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!
  act(() => {
    setValue.call(field, text)
    field.dispatchEvent(new Event("input", { bubbles: true }))
  })
}

async function start(container: HTMLElement) {
  await act(async () => container.querySelector<HTMLFormElement>('[data-testid="new-session-flow"] > form')!.requestSubmit())
}

test("a session starts where the tab offers, as placed, and gets what was written as its first prompt", async () => {
  const { container, newSession, submitDraft, complete } = mountStarter({ cwd: APP.root })
  write(container, `${PROMPT}\n`)

  await start(container)

  expect(newSession.mock.calls).toEqual([[APP.root, undefined, SELF_NODE, PLACEMENT]])
  expect(submitDraft.mock.calls).toEqual([[STARTED, { text: PROMPT, attachments: [] }, "queue"]])
  expect(complete.mock.calls).toEqual([[STARTED]])
})

test("with nothing written the session starts without a prompt", async () => {
  const { container, submitDraft, setDraft, complete } = mountStarter({ cwd: APP.root })

  await start(container)

  expect(submitDraft).not.toHaveBeenCalled()
  expect(setDraft).not.toHaveBeenCalled()
  expect(complete.mock.calls).toEqual([[STARTED]])
})

test("a starter that does not send leaves what was written in the chat's composer", async () => {
  const { container, submitDraft, setDraft } = mountStarter({ cwd: APP.root, sends: false })
  write(container, PROMPT)

  await start(container)

  expect(submitDraft).not.toHaveBeenCalled()
  expect(setDraft.mock.calls).toEqual([[STARTED, { text: PROMPT, attachments: [] }]])
})

test("with no place known it asks for one, and cannot start until one is picked", () => {
  const { container } = mountStarter({ projectTree: [] })

  expect(chip(container).textContent).toBe(CHOOSE_PLACE)
  expect(chip(container).getAttribute("aria-expanded")).toBe("true")
  expect(container.querySelector<HTMLButtonElement>('[data-testid="new-session"]')!.disabled).toBe(true)
})

test("while the places are not yet listed the picker stays closed and its chip busy, and the place they offer shows once listed", () => {
  const { store, container } = mountStarter({ projectTree: null })
  expect([chip(container).getAttribute("aria-expanded"), chip(container).getAttribute("aria-busy")]).toEqual(["false", "true"])

  act(() => store.setState({ projectTree: [APP] }))

  expect([chip(container).getAttribute("aria-expanded"), chip(container).getAttribute("aria-busy"), chip(container).getAttribute("title")]).toEqual(["false", "false", APP.root])
})

test("the picker that opened for want of a place stays open when a place arrives later", () => {
  const { store, container } = mountStarter({ projectTree: [] })

  act(() => store.setState({ projectTree: [APP] }))

  expect([chip(container).getAttribute("aria-expanded"), chip(container).getAttribute("title")]).toEqual(["true", APP.root])
})

test("a missing provider account blocks submit; a failed check on focus unblocks it", async () => {
  let fails = false
  const { container, newSession } = mountStarter({ cwd: APP.root, setup: () => fails ? new Response(null, { status: 503 }) : Response.json({
    model: { ready: false, provider: "anthropic", model: "claude", reason: "No provider account" },
  }) })
  await act(async () => {})
  const button = container.querySelector<HTMLButtonElement>('[data-testid="new-session"]')!
  const notice = container.querySelector('[data-testid="provider-notice"]')!
  expect(notice.textContent).toContain("anthropic")
  expect(notice.querySelector("button")?.textContent).toBe("Connect")
  expect(button.disabled).toBe(true)
  await start(container)
  expect(newSession).not.toHaveBeenCalled()
  fails = true
  await act(async () => { window.dispatchEvent(new Event("focus")) })
  expect(button.disabled).toBe(false)
  expect(container.querySelector('[data-testid="provider-notice"]')).toBeNull()
})
