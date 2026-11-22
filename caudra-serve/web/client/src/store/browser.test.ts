import { expect, test } from "bun:test"

import type { BrowserNews } from "@/events/stream"
import { SELF_NODE } from "@/lib/node"
import { createAppStore } from "@/store"
import { TEST_PAGE } from "@/test/page"

const PROJECT = "/repo"

function news(title: string): BrowserNews {
  return {
    node: SELF_NODE,
    project: PROJECT,
    running: true,
    tabs: [{ id: "t1", url: "https://example.com/", title, owner: "user", loading: false }],
    install: { state: "idle" },
  } as BrowserNews
}

function store() {
  return createAppStore({
    page: TEST_PAGE,
    fetch: () => new Promise<Response>(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
}

test("hearing the browser news it already has leaves the store's news as it was", () => {
  const app = store()
  app.getState().hearBrowser(news("Example"))
  const before = app.getState().browserNews

  app.getState().hearBrowser(news("Example"))

  expect(app.getState().browserNews).toBe(before)
})

test("news of a retitled page keeps the install it repeats", () => {
  const app = store()
  app.getState().hearBrowser(news("Example"))
  const [before] = Object.values(app.getState().browserNews)

  app.getState().hearBrowser(news("Retitled"))

  const [after] = Object.values(app.getState().browserNews)
  expect(after!.tabs[0]!.title).toBe("Retitled")
  expect(after!.install).toBe(before!.install)
})
