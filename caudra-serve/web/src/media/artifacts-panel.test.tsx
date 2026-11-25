import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { appRouter } from "#web/router"
import { emptySession } from "@/chat/reducer"
import { NO_USAGE } from "@/chat/turns"
import type { ChatItem } from "@/chat/types"
import { previewText } from "@/media/sheet"
import type { SheetMedia } from "@/media/model"
import { createAppStore, StoreContext, type AppStore } from "@/store"
import ArtifactsPanel, { ARTIFACTS, ATTACH_TO_CHAT, SAVE_TO_PROJECT, SHOW_LATEST } from "./artifacts-panel"

const SESSION = "session-1"
const TURN = "turn:1"
const REPORT = "Build report"
const [FIRST, SECOND, THIRD] = ["a", "b", "c"].map((digit) => digit.repeat(64))
const SETTLE_TIMEOUT_MS = 2000
const BOOK: SheetMedia = {
  kind: "sheet",
  title: "budget.xlsx",
  source: { type: "media", sha256: FIRST, bytes: 1 },
  path: "/project/budget.xlsx",
  preview: { sheet: "Q1", range: "A1:B1", rows: [["Item", "Cost"]] }
}

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []
const realFetch = globalThis.fetch

afterEach(() => {
  globalThis.fetch = realFetch
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function tool(key: string, output: unknown): ChatItem {
  return { type: "tool", key, id: key, early: null, call: { structured: { output } } } as unknown as ChatItem
}

const ITEMS = [
  tool("1", { HtmlRender: { title: REPORT, media: { sha256: FIRST, bytes: 1 }, bytes: 1 } }),
  tool("2", { Image: { source: { type: "media", media_type: "image/png", sha256: SECOND, bytes: 1 }, text: "Chart" } }),
  tool("3", { HtmlRender: { title: REPORT, media: { sha256: THIRD, bytes: 1 }, bytes: 1 } })
]

async function mount(search: string, items = ITEMS) {
  globalThis.fetch = (() => new Promise(() => undefined)) as unknown as typeof fetch
  const store: AppStore = createAppStore({
    fetch: () => new Promise(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined
  })
  store.setState({
    connection: "online",
    sessions: {
      [SESSION]: {
        ...emptySession(SESSION, "/project"),
        entities: Object.fromEntries(items.map((item) => [item.key, item])),
        turns: {
          order: [TURN],
          byId: { [TURN]: { id: TURN, prompt: null, items: items.map((item) => item.key), state: "finished", startedAt: null, endedAt: null, usage: NO_USAGE } },
          owner: {},
          revs: {},
          minted: 0
        }
      }
    }
  })
  const router = appRouter(createMemoryHistory({ initialEntries: [`/sessions/${SESSION}?panel=preview${search}`] }))
  await router.load()
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () =>
    root.render(
      <RouterContextProvider router={router}>
        <StoreContext.Provider value={store}>
          <ArtifactsPanel />
        </StoreContext.Provider>
      </RouterContextProvider>
    )
  )
  return { router, store }
}

const version = () => document.querySelector<HTMLSelectElement>('select[aria-label="Version"]')
const buttonNamed = (name: string) => [...document.querySelectorAll("button")].find((button) => button.textContent?.includes(name))

async function click(name: string) {
  await act(async () => buttonNamed(name)!.click())
}

async function settled(check: () => boolean) {
  const deadline = Date.now() + SETTLE_TIMEOUT_MS
  while (!check()) {
    if (Date.now() > deadline) throw new Error("timed out")
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0))
    })
  }
}

test("the panel follows the artifact changed last at its latest version", async () => {
  await mount("")
  expect(version()?.value).toBe("1")
  expect([...version()!.options].map((option) => option.text)).toEqual(["Version 1", "Version 2 (latest)"])
  expect(buttonNamed(SAVE_TO_PROJECT)).toBeDefined()
  expect(buttonNamed(ATTACH_TO_CHAT)).toBeDefined()
  expect(buttonNamed(SHOW_LATEST)).toBeUndefined()
})

test("a chat card's hash pins its version until Show latest", async () => {
  const { router } = await mount(`&media=${FIRST}`)
  expect(version()?.value).toBe("0")
  await click(SHOW_LATEST)
  await settled(() => version()?.value === "1")
  expect(router.state.location.search).toMatchObject({ artifact: `page:${REPORT}` })
  expect(router.state.location.search).not.toHaveProperty("media")
})

test("the list names each artifact once and opens the one picked", async () => {
  const { router } = await mount("")
  await click(`${ARTIFACTS} (2)`)
  const rows = [...document.querySelectorAll('ul[aria-label="Artifacts"] button')].map((row) => row.textContent)
  expect(rows).toEqual([`${REPORT}Page · 2 versions`, "ChartImage"])
  await click("ChartImage")
  await settled(() => version() === null)
  expect(router.state.location.search).toMatchObject({ artifact: `media:${SECOND}` })
})

test("a workbook attaches the cells its call left, as text", async () => {
  const { store } = await mount("", [tool("1", { Sheet: { action: "set", path: BOOK.path, media: { sha256: FIRST, bytes: 1 }, sheets: ["Q1"], preview: BOOK.preview, text: "" } })])
  expect(buttonNamed(SAVE_TO_PROJECT)).toBeUndefined()
  await click(ATTACH_TO_CHAT)

  expect(store.getState().drafts[SESSION]?.attachments).toMatchObject([{ kind: "text", name: BOOK.title, text: previewText(BOOK) }])
})
