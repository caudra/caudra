import { expect, test } from "bun:test"

import { emptySession } from "@/chat/reducer"
import { createAppStore, SHOWN_TERMINAL, type AppStore, type TokenStorage } from "@/store"
import { terminalPath, terminalsPath, type TerminalInfo } from "@/terminal/api"
import { newTerminalDirectory } from "@/lib/session-directory"

const TERMINALS_PATH = terminalsPath()

const DIR = "/work/app"
const PICKED = "/work/picked"
const PICKED_SESSIONS = "/api/n/self/projects/picked/sessions"
const SHOWN = 2
const GONE = 9
const SESSION = "s1"
const COLS = 120
const ROWS = 40
const NOT_FOUND = 404
const NO_CONTENT = 204

const terminal = (id: number, exited = false): TerminalInfo => ({ id, cwd: DIR, command: null, exited })

function memoryStorage(): TokenStorage {
  const items = new Map<string, string>()
  return {
    getItem: (key) => items.get(key) ?? null,
    setItem: (key, value) => void items.set(key, value),
    removeItem: (key) => void items.delete(key),
  }
}

/** A store over a server that runs `running`, recording every request. */
function rig(running: TerminalInfo[], tabStorage = memoryStorage()) {
  const requests: { method: string; path: string; body: unknown }[] = []
  const store: AppStore = createAppStore({
    fetch: (async (path: string, init?: RequestInit) => {
      const method = init?.method ?? "GET"
      requests.push({ method, path, body: init?.body === undefined ? null : JSON.parse(String(init.body)) })
      if (path === TERMINALS_PATH) {
        return Response.json(running)
      }
      const known = running.some((info) => path.startsWith(terminalPath(info.id)))
      return new Response(null, { status: known ? NO_CONTENT : NOT_FOUND })
    }) as typeof globalThis.fetch,
    storage: memoryStorage(),
    tabStorage,
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  return { store, requests, tabStorage }
}

test("a reload shows the terminal the tab showed, while the server still runs it", async () => {
  const tabStorage = memoryStorage()
  tabStorage.setItem(SHOWN_TERMINAL, String(SHOWN))
  const { store } = rig([terminal(1), terminal(SHOWN)], tabStorage)

  await store.getState().refreshTerminals()

  expect(store.getState().view).toEqual({ kind: "terminal", id: SHOWN })
})

test("a reload shows the chat when the terminal the tab showed is gone", async () => {
  const tabStorage = memoryStorage()
  tabStorage.setItem(SHOWN_TERMINAL, String(GONE))
  const { store } = rig([terminal(1)], tabStorage)

  await store.getState().refreshTerminals()

  expect(store.getState().view).toEqual({ kind: "chat" })
})

test("closing the shown terminal deletes it and shows the chat", async () => {
  const { store, requests, tabStorage } = rig([terminal(SHOWN)])
  await store.getState().refreshTerminals()
  store.getState().showTerminal(SHOWN)

  await store.getState().closeTerminal(SHOWN)

  expect(requests.at(-1)).toEqual({ method: "DELETE", path: terminalPath(SHOWN), body: null })
  expect(store.getState().terminals).toEqual([])
  expect(store.getState().view).toEqual({ kind: "chat" })
  expect(tabStorage.getItem(SHOWN_TERMINAL)).toBeNull()
})

test("closing a terminal the server already let go of still drops its tab", async () => {
  const { store } = rig([])
  store.setState({ terminals: [terminal(GONE)] })

  await store.getState().closeTerminal(GONE)

  expect(store.getState().terminals).toEqual([])
  expect(store.getState().terminalError).toBeNull()
})

test("a new terminal asks the server for a shell in the directory", async () => {
  const { store, requests } = rig([])

  await store.getState().openTerminal(DIR)

  expect(requests).toEqual([{ method: "POST", path: TERMINALS_PATH, body: { cwd: DIR } }])
})

test("a resize tells the server the new size", async () => {
  const { store, requests } = rig([terminal(SHOWN)])

  store.getState().resizeTerminal(SHOWN, COLS, ROWS)
  await new Promise((resolve) => setTimeout(resolve, 0))

  expect(requests).toEqual([{ method: "PUT", path: terminalPath(SHOWN), body: { cols: COLS, rows: ROWS } }])
})

test("a new terminal starts in the picked project or worktree, else where the open session runs", () => {
  const { store } = rig([])
  const directory = () => newTerminalDirectory(store.getState())
  const nowhere = directory()
  store.setState({ activeSessionId: SESSION, sessions: { [SESSION]: emptySession(SESSION, DIR) } })
  const session = directory()
  store.setState({ group: { root: PICKED, sessions: PICKED_SESSIONS } })

  expect([nowhere, session, directory()]).toEqual([null, DIR, PICKED])
})
