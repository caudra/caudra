import { afterEach, expect, jest, mock, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import type { ClientMessage, ListeningPort } from "@/browser/schema"
import { browserProjectKey } from "@/center/model"
import { SELF_NODE } from "@/lib/node"
import type { Project } from "@/projects/api"
import { createAppStore, StoreContext } from "@/store"
import type { RecentPage } from "@/store/browser"
import { BrowserHome, NO_SERVERS, RECENT_PAGES } from "./home"
import { DEV_SERVERS, groupPorts, OTHER_DEV_SERVERS, PORTS_POLL_MS, THIS_PROJECT } from "./ports"

const BLOCKED = "Someone else holds this tab."
const ROOT = "/work/app"
const WORKTREE = "/work/app-feature"
const PROJECT: Project = {
  id: "app",
  root: ROOT,
  name: "app",
  worktrees: [
    { id: "main", root: ROOT, branch: "main", main: true, sessions: [] },
    { id: "feature", root: WORKTREE, branch: "feature", main: false, sessions: [] }
  ],
  sessions: []
}

function port(number: number, fields: Partial<ListeningPort> = {}): ListeningPort {
  return {
    port: number,
    url: `http://localhost:${number}/`,
    status: 200,
    html: true,
    title: null,
    server: null,
    pid: number,
    command: "node server.js",
    framework: null,
    likelyDevServer: true,
    cwd: null,
    ...fields
  }
}

const IN_WORKTREE = port(5173, { cwd: `${WORKTREE}/web`, title: "App", framework: "Vite" })
const ELSEWHERE = port(3000, { cwd: "/work/other", title: "Other" })
const NO_CWD = port(8080, { cwd: null, title: "Docs" })
const API = port(9000, { html: false, likelyDevServer: false, cwd: "/work/other" })

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  jest.useRealTimers()
})

async function mountHome(scan: () => Promise<ListeningPort[]>, blocked: string | null = null, recents: RecentPage[] = []) {
  const store = createAppStore({
    fetch: (async () => Response.json([])) as unknown as typeof globalThis.fetch,
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined
  })
  store.setState({ projectTree: [PROJECT], browserRecents: { [browserProjectKey(SELF_NODE, PROJECT.id)]: recents } })
  const send = mock((_message: ClientMessage) => undefined)
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  await act(async () =>
    root.render(
      <StoreContext.Provider value={store}>
        <BrowserHome node={SELF_NODE} project={PROJECT.id} scan={scan} send={send} blocked={blocked} />
      </StoreContext.Provider>
    )
  )
  return { container, send, root }
}

const section = (container: HTMLElement, title: string) => container.querySelector<HTMLElement>(`section[aria-label="${title}"]`)
const portsIn = (scope: HTMLElement | null) =>
  [...(scope?.querySelectorAll<HTMLElement>('[data-testid="browser-port"]') ?? [])].map((row) => Number(row.dataset.port))

test("a port served from a worktree belongs to the project, and ports without a directory or HTML do not", () => {
  expect(groupPorts([IN_WORKTREE, ELSEWHERE, NO_CWD, API], [ROOT, WORKTREE])).toEqual({
    project: [IN_WORKTREE],
    devServers: [ELSEWHERE, NO_CWD],
    other: [API]
  })
})

test("the project's servers come first and a row opens its address in the page", async () => {
  const { container, send } = await mountHome(async () => [ELSEWHERE, IN_WORKTREE, API])
  expect(portsIn(section(container, THIS_PROJECT))).toEqual([IN_WORKTREE.port])
  expect(portsIn(section(container, OTHER_DEV_SERVERS))).toEqual([ELSEWHERE.port])
  expect(portsIn(container.querySelector('[data-testid="browser-other-ports"]'))).toEqual([API.port])

  await act(async () => container.querySelector<HTMLElement>(`[data-port="${IN_WORKTREE.port}"] button`)!.click())

  expect(send).toHaveBeenCalledWith({ type: "navigate", url: IN_WORKTREE.url })
})

test("while the agent holds the tab, a row says so instead of opening", async () => {
  const { container, send } = await mountHome(async () => [ELSEWHERE], BLOCKED)
  const button = container.querySelector<HTMLElement>(`[data-port="${ELSEWHERE.port}"] button`)!
  expect(section(container, DEV_SERVERS)).not.toBeNull()
  expect(button.getAttribute("aria-disabled")).toBe("true")
  expect(button.title).toBe(BLOCKED)

  await act(async () => button.click())

  expect(send).not.toHaveBeenCalled()
})

test("with no dev server, the page says how to start one and still lists other ports", async () => {
  const { container } = await mountHome(async () => [API])
  expect(container.textContent).toContain(NO_SERVERS)
  expect(portsIn(container.querySelector('[data-testid="browser-other-ports"]'))).toEqual([API.port])
})

test("the next scan waits for the last answer and stops once the page leaves", async () => {
  jest.useFakeTimers()
  const answers: ((ports: ListeningPort[]) => void)[] = []
  const scan = mock(() => new Promise<ListeningPort[]>((resolve) => answers.push(resolve)))
  const { root } = await mountHome(scan)
  expect(scan).toHaveBeenCalledTimes(1)

  act(() => jest.advanceTimersByTime(PORTS_POLL_MS * 2))
  expect(scan).toHaveBeenCalledTimes(1)

  await act(async () => answers[0]!([]))
  act(() => jest.advanceTimersByTime(PORTS_POLL_MS))
  expect(scan).toHaveBeenCalledTimes(2)

  act(() => root.unmount())
  mounted.splice(0)
  await act(async () => answers[1]!([]))
  act(() => jest.advanceTimersByTime(PORTS_POLL_MS * 2))
  expect(scan).toHaveBeenCalledTimes(2)
})

test("a recent page opens again from the list, which stays away while empty", async () => {
  const recent = { url: "http://localhost:4321/blog", title: "Blog" }
  const empty = await mountHome(async () => [])
  expect(section(empty.container, RECENT_PAGES)).toBeNull()

  const { container, send } = await mountHome(async () => [], null, [recent])
  await act(async () => section(container, RECENT_PAGES)!.querySelector<HTMLElement>("button")!.click())

  expect(send).toHaveBeenCalledWith({ type: "navigate", url: recent.url })
})
