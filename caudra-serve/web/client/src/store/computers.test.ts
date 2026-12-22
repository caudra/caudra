import { expect, test } from "bun:test"

import { activeTab, tabId } from "@/center/model"
import { computerPath, computersPath, UNAVAILABLE, type Computer, type RuntimeStatus } from "@/computers/api"
import { nodeIdSchema, SELF_NODE } from "@/lib/node"
import { TEST_PAGE } from "@/test/page"
import { createAppStore, nodeComputers, terminalTab, type TokenStorage } from "@/store"
import { NO_ADMIN, NOT_A_DRAFT, type ComputerTarget } from "@/store/computers"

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
const OTHER_NODE = nodeIdSchema.parse("node_38phrs88j1p40fz73ewyzqpehv")
const OTHER_LIST = computersPath(OTHER_NODE)
const OTHER_RUNTIME = `${OTHER_LIST}/runtime`
const STOP = `${computerPath(NAME)}/stop`
const REMOVE = `${computerPath(NAME)}?stop=true`
const BROKEN = "the kernel directory is unreadable"

const storage: TokenStorage = { getItem: () => null, setItem: () => {}, removeItem: () => {} }
const FAILURE = "pc_failed"
const DISMISS = `${computersPath()}/runtime/failed/${FAILURE}`
const INSTALLED: RuntimeStatus = { installed: true, install: { state: "idle" }, failed: [] }
const DOWNLOADING: RuntimeStatus = {
  installed: false,
  download: "https://example.test/kernel",
  install: { state: "downloading", progress: { phase: "downloading", done_bytes: 0, total_bytes: null, bytes_per_second: null, seconds_left: null } },
  failed: [],
}
const NOT_AUTHORIZED = "registry error: Not authorized"

function computer(name: string, state: Computer["state"] = RUNNING): Computer {
  return {
    name, id: `cmp_${name}`, image: "dev-ubuntu", image_id: "dev-ubuntu", image_digest: null, state, cpus: 2, memory_mib: 4096, disk_gib: 16, next_start: null, revision: 0, network: "public",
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

/** A store whose requests each wait until the test answers them, oldest first for each `METHOD path`. */
function deferredStore() {
  const waiting = new Map<string, ((response: Response) => void)[]>()
  const { app, sent } = store((path, method) => new Promise<Response>((resolve) => waiting.set(`${method} ${path}`, [...(waiting.get(`${method} ${path}`) ?? []), resolve])))
  const answer = async (request: string, response: Response) => {
    const next = waiting.get(request)?.shift()
    if (next === undefined) throw new Error(`nothing waits on ${request}`)
    next(response)
    await settle()
  }
  return { app, sent, answer }
}

const settle = () => new Promise((resolve) => setTimeout(resolve, 0))
const reads = (sent: Sent[]) => sent.filter(({ path, method }) => method === "GET" && path === LIST).length

test("a clock the node told lists its computers and its kernel once while watched, and again only once it moves", async () => {
  const { app, sent } = store((path) => (path === LIST ? Response.json([computer(NAME)]) : path === RUNTIME ? Response.json(INSTALLED) : undefined))
  app.getState().hearComputers(SELF_NODE, 1)
  await settle()
  expect(reads(sent)).toBe(0)

  const unwatch = app.getState().watchComputers(SELF_NODE)
  app.getState().hearComputers(SELF_NODE, 1)
  await settle()
  expect(reads(sent)).toBe(1)
  expect(nodeComputers(app.getState(), SELF_NODE)).toMatchObject({ listing: [computer(NAME)], runtime: INSTALLED, error: null })
  app.getState().watchComputers(SELF_NODE)()
  await settle()
  expect(reads(sent)).toBe(1)

  app.getState().hearComputers(SELF_NODE, 2)
  await settle()
  expect(reads(sent)).toBe(2)

  unwatch()
  app.getState().hearComputers(SELF_NODE, 3)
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

test.each(["start", "stop", "remove"] as const)("a %s of the computer the person reviewed names its ID and boot, never the one listed under its name since", async (action) => {
  const own = (id: string, boot: number): Computer => ({ ...computer(NAME), id, lifecycle: { kind: "independent", template: null, pinned: null, system: null, boot, revision: 1, pending: null, deadline_ms: null } })
  const reviewed = own(`cmp_${NAME}`, 1)
  const { app, sent } = store((path) => (path === LIST ? Response.json([own("cmp_replaced", 4)]) : path === RUNTIME ? Response.json(INSTALLED) : undefined))
  await app.getState().refreshComputers(SELF_NODE)
  const { startComputer, stopComputer, removeComputer } = app.getState()
  const run = (target: ComputerTarget) => (action === "start" ? startComputer(SELF_NODE, target) : action === "stop" ? stopComputer(SELF_NODE, target) : removeComputer(SELF_NODE, target, true))
  void run(reviewed)
  void run(NAME)
  await settle()
  const at = action === "remove" ? `${computerPath(NAME)}?stop=true&` : `${computerPath(NAME)}/${action}?`
  expect(sent.filter(({ method }) => method !== "GET").map(({ path }) => path)).toEqual([`${at}id=cmp_${NAME}&boot=1`, `${at}id=cmp_replaced&boot=4`])
})

test("a create sends only the sizes given, and a refusal answers its reason", async () => {
  const { app, sent } = store((path, method) => (path === LIST && method === "POST" ? Response.json({ error: NAME_TAKEN, reason: "name_taken" }, { status: 409 }) : undefined))
  const outcome = await app.getState().createComputer(SELF_NODE, { name: NAME, image: "dev-ubuntu", cpus: 4 })
  expect(outcome).toEqual({ error: NAME_TAKEN, reason: "name_taken" })
  expect(sent.find(({ method }) => method === "POST")?.body).toEqual({ name: NAME, image: "dev-ubuntu", cpus: 4 })
  expect(nodeComputers(app.getState(), SELF_NODE).listing).toBeNull()
})

test.each([
  ["try again lists the computer as the node answered", "retry"],
  ["remove dismisses only the failure", "remove"],
] as const)("for a create that failed, %s", async (_, action) => {
  let held: RuntimeStatus = { ...INSTALLED, failed: [{ id: FAILURE, name: NAME, image: "dev-ubuntu", error: NOT_AUTHORIZED, downloaded: false }] }
  let listed: Computer[] = []
  const { app, sent } = store((path, method) => {
    if (path === LIST) return Response.json(listed)
    if (path === RUNTIME) return Response.json(held)
    held = INSTALLED
    if (path === `${computerPath(NAME)}/retry`) {
      listed = [computer(NAME, "creating")]
      return Response.json(computer(NAME, "creating"), { status: 202 })
    }
    if (path === DISMISS && method === "DELETE") return new Response(null, { status: 204 })
    return undefined
  })
  await app.getState().refreshComputers(SELF_NODE)
  expect(nodeComputers(app.getState(), SELF_NODE).runtime?.failed).toHaveLength(1)

  expect(await (action === "retry" ? app.getState().retryComputer(SELF_NODE, NAME) : app.getState().dismissFailedCreate(SELF_NODE, FAILURE))).toBeNull()

  expect(nodeComputers(app.getState(), SELF_NODE).runtime?.failed).toEqual([])
  expect(nodeComputers(app.getState(), SELF_NODE).listing).toEqual(action === "retry" ? [computer(NAME, "creating")] : [])
  expect(sent.filter(({ method }) => method !== "GET").map(({ path, method }) => `${method} ${path}`)).toEqual([action === "retry" ? `POST ${computerPath(NAME)}/retry` : `DELETE ${DISMISS}`])
})

test("a cancelled create leaves the listing", async () => {
  const { app } = store((path) => {
    if (path === LIST) return Response.json([computer(NAME, "creating")])
    if (path === RUNTIME) return Response.json(INSTALLED)
    if (path === `${computerPath(NAME)}/cancel`) return new Response(null, { status: 204 })
    return undefined
  })
  await app.getState().refreshComputers(SELF_NODE)

  expect(await app.getState().cancelComputerCreate(SELF_NODE, NAME)).toBeNull()

  expect(nodeComputers(app.getState(), SELF_NODE).listing).toEqual([])
})

test("an archive that is not an image answers the node's words", async () => {
  const notAnImage = "not an image archive: /tmp/notes.tar"
  const { app, sent } = store((path) => (path === `${LIST}/images/inspect` ? Response.json({ error: notAnImage, reason: "archive" }, { status: 400 }) : undefined))
  expect(await app.getState().inspectComputerArchive(SELF_NODE, "/tmp/notes.tar")).toEqual({ error: notAnImage, reason: "archive" })
  expect(sent.find(({ method }) => method === "POST")?.body).toEqual({ archive: "/tmp/notes.tar" })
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
  const terminal = { id: TERMINAL_ID, cwd: HOME, command: null, exited: false, computer: NAME }
  expect(await app.getState().openComputerTerminal(SELF_NODE, NAME)).toEqual(terminal)
  expect(app.getState().terminals).toEqual([terminal])
  expect(activeTab(app.getState().center)).toBe(tabId(terminalTab(TERMINAL_ID, SELF_NODE)))
})

test.each([
  ["stop", "the listing", "the action"],
  ["stop", "the action", "the listing"],
  ["remove", "the listing", "the action"],
  ["remove", "the action", "the listing"],
] as const)("a %s keeps its answer over a listing begun before it, when %s answers before %s", async (action, first) => {
  const { app, sent, answer } = deferredStore()
  app.getState().watchComputers(SELF_NODE)
  await answer(`GET ${RUNTIME}`, Response.json(INSTALLED))
  await answer(`GET ${LIST}`, Response.json([computer(NAME)]))
  app.getState().hearComputers(SELF_NODE, 1)
  await answer(`GET ${RUNTIME}`, Response.json(INSTALLED))
  const acted = action === "stop" ? app.getState().stopComputer(SELF_NODE, NAME) : app.getState().removeComputer(SELF_NODE, NAME, true)
  const after = action === "stop" ? [computer(NAME, STOPPED)] : []
  const answerAction = () => (action === "stop" ? answer(`POST ${STOP}`, Response.json(computer(NAME, STOPPED))) : answer(`DELETE ${REMOVE}`, new Response(null, { status: 204 })))
  const answerListing = () => answer(`GET ${LIST}`, Response.json([computer(NAME)]))

  if (first === "the listing") await answerListing()
  await answerAction()
  if (first === "the action") await answerListing()
  expect(await acted).toBeNull()
  expect(nodeComputers(app.getState(), SELF_NODE).listing).toEqual(after)

  await answer(`GET ${RUNTIME}`, Response.json(INSTALLED))
  await answer(`GET ${LIST}`, Response.json(after))
  expect(reads(sent)).toBe(3)
  expect(nodeComputers(app.getState(), SELF_NODE).listing).toEqual(after)
})

test("a refused action reads the computers again, as it may have changed them partway", async () => {
  const { app, sent } = store((path) => {
    if (path === STOP) return Response.json({ error: BROKEN, reason: "failed" }, { status: 500 })
    if (path === LIST) return Response.json([computer(NAME)])
    if (path === RUNTIME) return Response.json(INSTALLED)
    return undefined
  })
  expect(await app.getState().stopComputer(SELF_NODE, NAME)).toEqual({ error: BROKEN, reason: "failed" })
  await settle()
  expect(reads(sent)).toBe(1)
})

test("an install answered after the kernel read installed leaves it installed", async () => {
  const { app, answer } = deferredStore()
  const installing = app.getState().installComputerRuntime(SELF_NODE)
  app.getState().watchComputers(SELF_NODE)
  await answer(`GET ${RUNTIME}`, Response.json(INSTALLED))
  await answer(`POST ${INSTALL}`, Response.json(DOWNLOADING, { status: 202 }))
  expect(await installing).toBeNull()
  expect(nodeComputers(app.getState(), SELF_NODE).runtime).toEqual(INSTALLED)
})

test("a kernel that does not read shows why, and the next watch reads it again", async () => {
  let broken = true
  const { app, sent } = store((path) => {
    if (path === LIST) return Response.json([])
    if (path === RUNTIME) return broken ? Response.json({ error: BROKEN, reason: "failed" }, { status: 500 }) : Response.json(INSTALLED)
    return undefined
  })
  app.getState().hearComputers(SELF_NODE, 1)
  app.getState().watchComputers(SELF_NODE)()
  await settle()
  expect(nodeComputers(app.getState(), SELF_NODE)).toMatchObject({ runtime: null, runtimeError: { error: BROKEN, reason: "failed" } })

  broken = false
  app.getState().watchComputers(SELF_NODE)
  await settle()
  expect(reads(sent)).toBe(2)
  expect(nodeComputers(app.getState(), SELF_NODE)).toMatchObject({ runtime: INSTALLED, runtimeError: null })
})

test("a clock heard again on a new event stream reads the computers again", async () => {
  const { app, sent } = store((path) => (path === LIST ? Response.json([]) : path === RUNTIME ? Response.json(INSTALLED) : undefined))
  app.getState().hearComputers(SELF_NODE, 1)
  app.getState().watchComputers(SELF_NODE)
  await settle()
  app.getState().hearComputers(SELF_NODE, 1)
  await settle()
  expect(reads(sent)).toBe(1)

  app.getState().forgetComputerClocks()
  app.getState().hearComputers(SELF_NODE, 1)
  await settle()
  expect(reads(sent)).toBe(2)
})

test("a change heard drops the answer to a listing begun before it", async () => {
  const { app, answer } = deferredStore()
  app.getState().watchComputers(SELF_NODE)
  app.getState().hearComputers(SELF_NODE, 1)
  await answer(`GET ${RUNTIME}`, Response.json(INSTALLED))
  await answer(`GET ${LIST}`, Response.json([computer(NAME)]))
  expect(nodeComputers(app.getState(), SELF_NODE).listing).toBeNull()

  await answer(`GET ${RUNTIME}`, Response.json(INSTALLED))
  await answer(`GET ${LIST}`, Response.json([]))
  expect(nodeComputers(app.getState(), SELF_NODE).listing).toEqual([])
})

test("each node keeps its own answers and changes", async () => {
  const { app, answer } = deferredStore()
  app.getState().watchComputers(SELF_NODE)
  app.getState().watchComputers(OTHER_NODE)
  app.getState().hearComputers(OTHER_NODE, 1)
  await answer(`GET ${RUNTIME}`, Response.json(INSTALLED))
  await answer(`GET ${LIST}`, Response.json([computer(NAME)]))
  await answer(`GET ${OTHER_RUNTIME}`, Response.json(DOWNLOADING))
  await answer(`GET ${OTHER_LIST}`, Response.json([computer(OTHER)]))

  expect(nodeComputers(app.getState(), SELF_NODE)).toMatchObject({ listing: [computer(NAME)], runtime: INSTALLED })
  expect(nodeComputers(app.getState(), OTHER_NODE)).toMatchObject({ listing: null, runtime: null })
})

test("a bare 404 on the computers is a server that runs none, and on one computer that computer", async () => {
  const { app } = store((path) => (path === LIST || path === STOP ? new Response("Not Found", { status: 404 }) : undefined))
  void app.getState().refreshComputers(SELF_NODE)
  await settle()
  expect(nodeComputers(app.getState(), SELF_NODE).error?.reason).toBe(UNAVAILABLE)
  expect((await app.getState().stopComputer(SELF_NODE, NAME))?.reason).toBeNull()
})

const TEMPLATES = `${LIST}/_templates`
const DRAFT = "web-dev"
const READY_TEMPLATES = { protocol: 1, supported: true, templates: [{ id: `cmp_${DRAFT}`, name: DRAFT, current: null, revision: 2, created_ms: 1, systems: [], source: "local" as const, mirrors: [] }] }

function draft(state: Computer["state"] = RUNNING): Computer {
  return { ...computer(DRAFT, state), lifecycle: { kind: "draft", template: `cmp_${DRAFT}`, pinned: null, system: null, boot: 5, revision: 1, pending: null, deadline_ms: null } }
}

test("templates are read with the computers only while watched, once per watch", async () => {
  const { app, sent } = store((path) => (path === LIST ? Response.json([draft()]) : path === RUNTIME ? Response.json(INSTALLED) : path === TEMPLATES ? Response.json(READY_TEMPLATES) : undefined))
  await app.getState().refreshComputers(SELF_NODE)
  expect(sent.some(({ path }) => path === TEMPLATES)).toBe(false)

  const unwatch = app.getState().watchTemplates(SELF_NODE)
  await settle()
  expect(sent.filter(({ path }) => path === TEMPLATES)).toHaveLength(1)
  expect(nodeComputers(app.getState(), SELF_NODE).templates).toEqual({ state: "ready", templates: READY_TEMPLATES.templates, launches: false, initialHome: false, admin: false })
  unwatch()
  await app.getState().refreshComputers(SELF_NODE)
  expect(sent.filter(({ path }) => path === TEMPLATES)).toHaveLength(1)
})

test("an admin terminal opens only in a running draft of a node that answered templates, fenced by its boot", async () => {
  let templates: Response = new Response(null, { status: 404 })
  const { app, sent } = store((path) => {
    if (path === LIST) return Response.json([draft(), computer(NAME)])
    if (path === RUNTIME) return Response.json(INSTALLED)
    if (path === TEMPLATES) return templates
    if (path.endsWith("/terminals")) return Response.json({ id: TERMINAL_ID, cwd: "/root", command: null, exited: false, computer: DRAFT }, { status: 201 })
    return undefined
  })
  const unwatch = app.getState().watchTemplates(SELF_NODE)
  await settle()
  expect(nodeComputers(app.getState(), SELF_NODE).templates).toEqual({ state: "outdated" })
  expect(await app.getState().openAdminTerminal(SELF_NODE, DRAFT)).toEqual({ error: NO_ADMIN, reason: null })

  templates = Response.json(READY_TEMPLATES)
  await app.getState().refreshComputers(SELF_NODE)
  expect(await app.getState().openAdminTerminal(SELF_NODE, NAME)).toEqual({ error: NOT_A_DRAFT, reason: null })
  expect(await app.getState().openAdminTerminal(SELF_NODE, DRAFT)).toMatchObject({ id: TERMINAL_ID })
  expect(sent.filter(({ path }) => path.endsWith("/terminals")).map(({ body }) => body)).toEqual([{ admin: true, id: `cmp_${DRAFT}`, boot: 5 }])
  unwatch()
})

test("stopping a draft names its boot, and a template change reads the computers and templates again", async () => {
  const { app, sent } = store((path) => {
    if (path === LIST) return Response.json([draft()])
    if (path === RUNTIME) return Response.json(INSTALLED)
    if (path === TEMPLATES) return Response.json(READY_TEMPLATES)
    if (path.includes("/stop")) return Response.json(draft(STOPPED))
    return undefined
  })
  const unwatch = app.getState().watchTemplates(SELF_NODE)
  await settle()
  expect(await app.getState().stopComputer(SELF_NODE, DRAFT)).toBeNull()
  expect(sent.find(({ method }) => method === "POST")?.path).toBe(`${computerPath(DRAFT)}/stop?id=cmp_${DRAFT}&boot=5`)
  const before = sent.filter(({ path, method }) => path === TEMPLATES && method === "GET").length
  await app.getState().changeTemplates(SELF_NODE, { action: "seal", template: `cmp_${DRAFT}`, revision: 2 })
  await settle()
  expect(sent.filter(({ path, method }) => path === TEMPLATES && method === "GET").length).toBe(before + 1)
  unwatch()
})
