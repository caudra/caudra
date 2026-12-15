import { expect, test } from "bun:test"

import { activeTab, tabId } from "@/center/model"
import { computerPath, computersPath, type Computer, type RuntimeStatus } from "@/computers/api"
import { SELF_NODE } from "@/lib/node"
import { TEST_PAGE } from "@/test/page"
import { createAppStore, nodeComputers, terminalTab, type TokenStorage } from "@/store"

const NAME = "dev"
const OTHER = "web-test"
const RUNNING = "running"
const STOPPED = "stopped"
const NAME_TAKEN = "a computer named dev already exists"
const LIST = computersPath()
const RUNTIME = `${LIST}/runtime`
const INSTALL = `${RUNTIME}/install`
const TERMINAL_ID = 7
const HOME = "/home/ubuntu"

const storage: TokenStorage = { getItem: () => null, setItem: () => {}, removeItem: () => {} }
const INSTALLED: RuntimeStatus = { installed: true, install: { state: "idle" } }
const DOWNLOADING: RuntimeStatus = { installed: false, download: "https://example.test/kernel", install: { state: "downloading" } }

function computer(name: string, state: Computer["state"] = RUNNING): Computer {
  return {
    name, id: `cmp_${name}`, image: "dev-ubuntu", image_id: "dev-ubuntu", image_digest: null, state, cpus: 2, memory_mib: 4096, disk_gib: 16, network: "public",
    project: null, created_by: "user", created_ms: 1, used_ms: 2, capabilities: { desktop: false, a11y: false, user: "ubuntu" },
  }
}

interface Sent {
  path: string
  method: string
  body: unknown
}

/** A store whose server answers with `answer`, leaving what it does not answer pending, and the requests it was sent. */
function store(answer: (path: string, method: string) => Response | Promise<Response> | undefined) {
  const sent: Sent[] = []
  const app = createAppStore({
    page: TEST_PAGE,
    fetch: (input, init) => {
      const path = String(input)
      const method = init?.method ?? "GET"
      sent.push({ path, method, body: init?.body ? (JSON.parse(String(init.body)) as unknown) : null })
      return Promise.resolve(answer(path, method) ?? new Promise<Response>(() => undefined))
    },
    storage,
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  return { app, sent }
}

const settle = () => new Promise((resolve) => setTimeout(resolve, 0))
const reads = (sent: Sent[]) => sent.filter(({ path, method }) => method === "GET" && path === LIST).length

test("a clock the node told lists its computers and its kernel once, and again only once it moves", async () => {
  const { app, sent } = store((path) => (path === LIST ? Response.json([computer(NAME)]) : path === RUNTIME ? Response.json(INSTALLED) : undefined))
  app.getState().hearComputers(SELF_NODE, 1)
  app.getState().hearComputers(SELF_NODE, 1)
  await settle()
  expect(reads(sent)).toBe(1)
  expect(nodeComputers(app.getState(), SELF_NODE)).toMatchObject({ listing: [computer(NAME)], runtime: INSTALLED, error: null })

  app.getState().hearComputers(SELF_NODE, 2)
  await settle()
  expect(reads(sent)).toBe(2)
})

test("a refresh asked while one reads lists once more after it", async () => {
  const answers: ((computers: Computer[]) => void)[] = []
  const { app, sent } = store((path) => {
    if (path === RUNTIME) return Response.json(INSTALLED)
    if (path === LIST) return new Promise((resolve) => answers.push((computers) => resolve(Response.json(computers))))
    return undefined
  })
  void app.getState().refreshComputers(SELF_NODE)
  void app.getState().refreshComputers(SELF_NODE)
  void app.getState().refreshComputers(SELF_NODE)
  await settle()
  answers[0]!([])
  await settle()
  answers[1]!([computer(NAME)])
  await settle()
  expect(reads(sent)).toBe(2)
  expect(nodeComputers(app.getState(), SELF_NODE).listing).toEqual([computer(NAME)])
})

test("a refused listing keeps the refusal's words and reason", async () => {
  const { app } = store((path) => (path === LIST ? Response.json({ error: "this server runs no computers", reason: "unavailable" }, { status: 404 }) : undefined))
  void app.getState().refreshComputers(SELF_NODE)
  await settle()
  expect(nodeComputers(app.getState(), SELF_NODE).error).toEqual({ error: "this server runs no computers", reason: "unavailable" })
})

test("start, stop and remove place what the node answered in the listing", async () => {
  const { app, sent } = store((path, method) => {
    if (path === LIST) return Response.json([computer(NAME), computer(OTHER)])
    if (path === RUNTIME) return Response.json(INSTALLED)
    if (path === `${computerPath(NAME)}/stop`) return Response.json(computer(NAME, STOPPED))
    if (path === `${computerPath(OTHER)}?stop=true` && method === "DELETE") return new Response(null, { status: 204 })
    return undefined
  })
  await app.getState().refreshComputers(SELF_NODE)

  expect(await app.getState().stopComputer(SELF_NODE, NAME)).toBeNull()
  expect(await app.getState().removeComputer(SELF_NODE, OTHER, true)).toBeNull()

  expect(nodeComputers(app.getState(), SELF_NODE).listing).toEqual([computer(NAME, STOPPED)])
  expect(sent.filter(({ method }) => method !== "GET").map(({ path, method }) => `${method} ${path}`)).toEqual([`POST ${computerPath(NAME)}/stop`, `DELETE ${computerPath(OTHER)}?stop=true`])
})

test("a create sends only the sizes given, and a refusal answers its reason", async () => {
  const { app, sent } = store((path, method) => (path === LIST && method === "POST" ? Response.json({ error: NAME_TAKEN, reason: "name_taken" }, { status: 409 }) : undefined))
  const outcome = await app.getState().createComputer(SELF_NODE, { name: NAME, image: "dev-ubuntu", cpus: 4 })
  expect(outcome).toEqual({ error: NAME_TAKEN, reason: "name_taken" })
  expect(sent.find(({ method }) => method === "POST")?.body).toEqual({ name: NAME, image: "dev-ubuntu", cpus: 4 })
  expect(nodeComputers(app.getState(), SELF_NODE).listing).toBeNull()
})

test("an install sends the user's consent and shows the download under way", async () => {
  const { app, sent } = store((path) => (path === INSTALL ? Response.json(DOWNLOADING, { status: 202 }) : undefined))
  expect(await app.getState().installComputerRuntime(SELF_NODE)).toBeNull()
  expect(sent.find(({ path }) => path === INSTALL)?.body).toEqual({ consent: true })
  expect(nodeComputers(app.getState(), SELF_NODE).runtime).toEqual(DOWNLOADING)
})

test("a terminal opened in a computer shows in a focused tab named for the computer", async () => {
  const { app } = store((path) =>
    path === `${computerPath(NAME)}/terminals` ? Response.json({ id: TERMINAL_ID, cwd: HOME, command: null, exited: false, computer: NAME }, { status: 201 }) : undefined
  )
  expect(await app.getState().openComputerTerminal(SELF_NODE, NAME)).toBeNull()
  expect(app.getState().terminals).toEqual([{ id: TERMINAL_ID, cwd: HOME, command: null, exited: false, computer: NAME }])
  expect(activeTab(app.getState().center)).toBe(tabId(terminalTab(TERMINAL_ID, SELF_NODE)))
})
