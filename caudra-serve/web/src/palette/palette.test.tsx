import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import Palette, { NO_RESULTS } from "@/palette/palette"
import { appRouter } from "@/router"
import { searchPath, type SessionMatch, type SessionSearch } from "@/sessions/api"
import { INDEXING } from "@/sessions/session-list"
import { createAppStore, StoreContext } from "@/store"

const WORDS = "woven-saffron"
const SETTLE_TIMEOUT_MS = 2000
const SEARCHED = `${searchPath()}?${new URLSearchParams({ q: WORDS })}`
const MATCH: SessionMatch = {
  id: "s1",
  title: "Research",
  cwd: "/work/app",
  time: "2026-11-03T10:00:00Z",
  snippet: [{ text: WORDS, matched: true }],
}

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const realFetch = globalThis.fetch
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) {
    act(() => root.unmount())
  }
  document.body.replaceChildren()
  globalThis.fetch = realFetch
})

/** Serves each search the next of `answers`, holding it until its turn
 * comes, and counts the searches asked for. */
function serving(answers: Promise<SessionSearch>[]) {
  const searched: string[] = []
  globalThis.fetch = (async (path: string) => {
    searched.push(path)
    return Response.json(await answers[searched.length - 1])
  }) as typeof globalThis.fetch
  return searched
}

async function mountPalette() {
  const store = createAppStore({
    fetch: async () => Response.json({}),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  store.setState({ listSessions: async () => ({ sessions: [], nextCursor: null }) })
  const router = appRouter(createMemoryHistory({ initialEntries: ["/"] }))
  await router.load()
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  await act(async () =>
    root.render(
      <RouterContextProvider router={router}>
        <StoreContext.Provider value={store}>
          <Palette close={() => undefined} actions={[]} />
        </StoreContext.Provider>
      </RouterContextProvider>
    )
  )
}

function type(text: string) {
  const input = document.querySelector<HTMLInputElement>('[aria-label="Search everything"]')!
  act(() => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, text)
    input.dispatchEvent(new Event("input", { bubbles: true }))
  })
}

const shown = () => document.body.textContent ?? ""

/** Lets the palette's timers and answers land, a turn at a time, until
 * `check` holds. */
async function settled(check: () => boolean) {
  const deadline = Date.now() + SETTLE_TIMEOUT_MS
  while (!check()) {
    if (Date.now() > deadline) throw new Error("timed out")
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0))
    })
  }
}

test("a search the index is still catching up for shows it indexing, and asks again until it has caught up", async () => {
  let complete!: (answer: SessionSearch) => void
  const searched = serving([
    Promise.resolve({ matches: [], indexing: true }),
    new Promise((resolve) => (complete = resolve)),
  ])
  await mountPalette()

  type(WORDS)
  await settled(() => searched.length === 2 && shown().includes(INDEXING))

  expect(shown()).not.toContain(NO_RESULTS)
  await act(async () => complete({ matches: [MATCH], indexing: false }))
  await settled(() => shown().includes(MATCH.title))
  expect(shown()).not.toContain(INDEXING)
  expect(searched).toEqual([SEARCHED, SEARCHED])
})

test("a search the index has caught up with says when nothing matched", async () => {
  const searched = serving([Promise.resolve({ matches: [], indexing: false })])
  await mountPalette()

  type(WORDS)
  await settled(() => shown().includes(NO_RESULTS))

  expect(searched).toEqual([SEARCHED])
})
