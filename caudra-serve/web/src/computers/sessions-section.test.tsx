import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { linkedNode, listing, LINKED } from "@/chat/machine/fixtures"
import { computerPath, computersPath, type Computer } from "@/computers/api"
import { computerNodePath, NODE_PROTOCOL } from "@/computers/node-api"
import { forwardCommand, INCOMPLETE_DETAIL, MCP_SERVERS_DETAIL, READ_ONLY_COPY } from "@/computers/sessions"
import { WORKDIR } from "@/headless/asks"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { createAppStore, StoreContext } from "@/store"
import { TooltipProvider } from "#web/components/ui/tooltip"
import { appRouter } from "#web/router"
import { SessionsSection } from "./sessions-section"

const NAME = "dev"
const ID = "pc_dev"
const HUB = "node_hub"
const SESSION = "ses_a"
const ARCHIVE = [1, 2, 3]
const PROMPT = "List the files"
const ANSWER = "There are two files."
const AGAIN = "Now there are three."
const ASK = "ask_1"
const COMMAND = "cat notes.txt"
const SHELL_SCOPE = `${COMMAND} # caudra-workdir[5]=/work # caudra-frame[5]`
const REFUSED = "This hub may not reach the computer"
const CHOICE = { model: "local/small", account: "work", max_output: 8192, output_cap: 4096, maximum: { tokens: 1000, cost_micros: 1000 } }
const QUOTA = { maximum: { tokens: 1000, cost_micros: 1_000_000 }, attempts: 5, concurrent: 1 }
const ACCESS = { initiation: "guest", retention: "hub", models: [{ model: CHOICE.model, account: CHOICE.account, output_cap: 4096 }], daily: QUOTA, parent: QUOTA }
const CONNECTED = { state: "connected", enrollment: 4, boot: 7, archive_sha256: ARCHIVE }
const BUILDS = { version: "1.0.0", revision: "a".repeat(40), asset: "caudra.tar.gz", archives: [ARCHIVE], url: "https://example.test/caudra.tar.gz", download: { state: "idle" } }
const ENTRY = { enrollment: 4, session: SESSION, title: "Files", model: CHOICE.model, created_at: 1, updated_at: Date.UTC(2026, 11, 1) / 1000, turns: 1, pinned: false, incomplete: false }
const TURN = { turn: { host: HUB, id: ID, session: SESSION }, started_ms: 1, status: { state: "running" }, events: [], next: 0, revision: 1, asks: [] }

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

type Body = Record<string, unknown> & { action: string; request?: Record<string, unknown> & { action: string } }

const settled = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })
const testId = (id: string) => document.querySelector<HTMLElement>(`[data-testid="${id}"]`)
const press = async (id: string) => {
  await act(async () => testId(id)!.click())
  await settled()
}
const type = (id: string, value: string) =>
  act(async () => {
    const field = testId(id) as HTMLTextAreaElement
    Object.getOwnPropertyDescriptor(Object.getPrototypeOf(field), "value")!.set!.call(field, value)
    field.dispatchEvent(new Event("input", { bubbles: true }))
  })

function computer(state: Computer["state"], boot = 7): Computer {
  return {
    name: NAME, id: ID, image: "dev-ubuntu", image_id: "dev-ubuntu", image_digest: null, state, cpus: 2, memory_mib: 4096, disk_gib: 16, next_start: null, revision: 0,
    network: "none", project: null, created_by: "user", created_ms: 1, used_ms: 0, capabilities: { desktop: false, a11y: false, user: "ubuntu" },
    lifecycle: { kind: "independent", template: null, pinned: null, system: null, boot, revision: 11, pending: null, deadline_ms: null },
  }
}

/** The Sessions tab of a computer of `node` in `state`, whose hub answers `answer` to each action, a refusal for a
 * string. An action without an answer never answers. */
async function mount(state: Computer["state"], answer: (action: string, body: Body) => object | string | undefined, node: NodeId = SELF_NODE) {
  const sent: Body[] = []
  const lifecycle: string[] = []
  let current = computer(state)
  const store = createAppStore({
    fetch: async (requested, init) => {
      const path = String(requested)
      if (path === computerNodePath()) {
        const body = JSON.parse(String(init?.body)) as Body
        expect(body.protocol).toBe(NODE_PROTOCOL)
        sent.push(body)
        const reply = answer(body.request ? `${body.action}/${body.request.action}` : body.action, body)
        if (reply === undefined) return new Promise<Response>(() => undefined)
        return typeof reply === "string" ? Response.json({ error: reply, reason: "unavailable" }, { status: 503 }) : Response.json({ hub: HUB, ...reply })
      }
      if (init?.method === "POST" && path.startsWith(computerPath(NAME, node))) {
        const stop = path.includes("/stop")
        lifecycle.push(stop ? "stop" : "start")
        current = computer(stop ? "stopped" : "running", stop ? 7 : 8)
        return Response.json(current)
      }
      if (path === computersPath(node) || path === computersPath()) return Response.json([current])
      return new Promise<Response>(() => undefined)
    },
    storage: { getItem: () => "device-token", setItem: () => {}, removeItem: () => {} },
    openSocket: () => new Promise(() => {}),
    route: { read: () => null, write: () => {} },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => {},
  })
  store.setState({ connection: "online", nodeListing: listing(...(node === SELF_NODE ? [] : [linkedNode()])), info: { node_id: HUB } as never })
  const router = appRouter(createMemoryHistory({ initialEntries: ["/"] }))
  await router.load()
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(
    <RouterContextProvider router={router}>
      <StoreContext.Provider value={store}>
        <TooltipProvider><SessionsSection node={node} computer={current} /></TooltipProvider>
      </StoreContext.Provider>
    </RouterContextProvider>,
  ))
  await settled()
  await settled()
  return { sent, lifecycle, actions: () => sent.map((body) => (body.request ? `${body.action}/${body.request.action}` : body.action)) }
}

const NO_SESSIONS = { view: { state: "list", sessions: [], answering: [] } }

test("turning Caudra on in a running computer restarts it around the enrollment, with the verified build", async () => {
  const { sent, lifecycle } = await mount("running", (action) => {
    if (action === "status") return { state: "disabled" }
    if (action === "builds") return { state: "builds", view: BUILDS }
    if (action === "enable") return { state: "registered", enrollment: 4 }
    return NO_SESSIONS
  })
  await press("computer-node-turn-on")
  await settled()
  expect(sent.find((body) => body.action === "enable")).toEqual({ protocol: NODE_PROTOCOL, action: "enable", id: ID, name: NAME, boot: 7, revision: 11, archive_sha256: ARCHIVE })
  expect(lifecycle).toEqual(["stop", "start"])
})

test("a refused enrollment starts the computer again and says why", async () => {
  const { lifecycle } = await mount("running", (action) => {
    if (action === "status") return { state: "disabled" }
    if (action === "builds") return { state: "builds", view: BUILDS }
    if (action === "enable") return REFUSED
    return NO_SESSIONS
  })
  await press("computer-node-turn-on")
  await settled()
  expect(lifecycle).toEqual(["stop", "start"])
  expect(testId("computer-node-refused")!.textContent).toContain(REFUSED)
})

test("a machine without the build offers the download and downloads nothing before consent", async () => {
  const { sent } = await mount("stopped", (action) => {
    if (action === "status") return { state: "disabled" }
    if (action === "builds") return { state: "builds", view: { ...BUILDS, archives: [] } }
    return NO_SESSIONS
  })
  expect(testId("computer-node-turn-on")!.hasAttribute("disabled")).toBe(true)
  expect(testId("computer-build-missing")!.textContent).toContain(BUILDS.url)
  expect(sent.filter((body) => body.download === true)).toEqual([])
  await press("computer-build-download")
  expect(sent.filter((body) => body.download === true)).toEqual([{ protocol: NODE_PROTOCOL, action: "builds", host: null, download: true }])
})

test("model access starts empty and allows only the chosen model", async () => {
  const review = { revision: 0 }
  const { sent } = await mount("running", (action) => {
    if (action === "status") return CONNECTED
    if (action === "builds") return { state: "builds", view: BUILDS }
    if (action === "models") return { state: "models", choices: [CHOICE] }
    if (action.startsWith("funding")) return { state: "funding", view: { review, access: null, default_initiation: "guest", default_retention: "hub" } }
    return NO_SESSIONS
  })
  expect(testId("computer-session-new")).toBeNull()
  await press("computer-models-change")
  expect(testId("computer-models-save")!.hasAttribute("disabled")).toBe(true)
  await act(async () => testId("computer-model")!.querySelector<HTMLElement>('[role="checkbox"]')!.click())
  await press("computer-models-save")
  const set = sent.find((body) => body.request?.action === "set")!.request!
  expect(set.review).toEqual(review)
  expect(set.access).toMatchObject({ initiation: "guest", retention: "hub", models: [{ model: CHOICE.model, account: CHOICE.account, output_cap: CHOICE.output_cap }] })
  expect(testId("computer-models-dialog")).toBeNull()
})

test("a new session streams its answer and sends the owner's reply to what it asks", async () => {
  let allowed = false
  const { sent } = await mount("running", (action, body) => {
    if (action === "status") return CONNECTED
    if (action === "builds") return { state: "builds", view: BUILDS }
    if (action.startsWith("funding")) return { state: "funding", view: { review: {}, access: ACCESS, default_initiation: "guest", default_retention: "hub" } }
    if (action === "session/start") return { state: "session", view: TURN }
    if (action === "session/watch") {
      if (body.request!.seen === 1) return { state: "session", view: { ...TURN, revision: 2, asks: [{ id: ASK, tool: "shell", scopes: [SHELL_SCOPE], input: JSON.stringify({ command: COMMAND }), cut: false }] } }
      return undefined
    }
    if (action === "session/answer") {
      allowed = true
      return { state: "session", view: TURN }
    }
    return NO_SESSIONS
  })
  await press("computer-session-new")
  await type("computer-session-prompt", PROMPT)
  await press("computer-session-start")
  await settled()
  const start = sent.find((body) => body.request?.action === "start")!.request!
  expect(start).toMatchObject({ target: { host: HUB, id: ID, enrollment: 4, boot: 7 }, directory: ".", retention: "hub", access: "read_only", prompt: PROMPT })
  expect(testId("computer-session-messages")!.textContent).toContain(PROMPT)
  const approval = testId("computer-approval")!.textContent!
  expect(approval.split(COMMAND)).toHaveLength(2)
  expect(approval).toContain(`${WORKDIR}: /work`)
  expect(approval).not.toContain("caudra-")
  await press("computer-approval-allow")
  expect(sent.find((body) => body.request?.action === "answer")!.request).toMatchObject({ approval: { id: ASK, answer: "allow" } })
  expect(allowed).toBe(true)
})

test("picked MCP servers go with every prompt of their session", async () => {
  const ended = { state: "ended", end: { type: "end_turn" }, failure: null }
  const { sent } = await mount("running", (action) => {
    if (action === "status") return CONNECTED
    if (action === "builds") return { state: "builds", view: BUILDS }
    if (action === "servers") return { state: "servers", names: ["rea", "other"] }
    if (action.startsWith("funding")) return { state: "funding", view: { review: {}, access: ACCESS, default_initiation: "guest", default_retention: "hub" } }
    if (action === "session/start" || action === "session/continue") return { state: "session", view: TURN }
    if (action === "session/watch") return { state: "session", view: { ...TURN, status: ended, revision: 2 } }
    return NO_SESSIONS
  })
  await press("computer-session-new")
  expect(testId("computer-session-servers")!.textContent).toContain(MCP_SERVERS_DETAIL)
  await press("computer-session-server")
  await type("computer-session-prompt", PROMPT)
  await press("computer-session-start")
  await settled()
  await type("computer-session-prompt", PROMPT)
  await press("computer-session-send")
  await settled()
  const asked = sent.filter((body) => body.request?.action === "start" || body.request?.action === "continue")
  expect(asked.map((body) => body.request!.servers)).toEqual([["rea"], ["rea"]])
})

test("a computer that offers no MCP servers shows no choice of them, and its prompts name none", async () => {
  const { sent } = await mount("running", (action) => {
    if (action === "status") return CONNECTED
    if (action === "builds") return { state: "builds", view: BUILDS }
    if (action === "servers") return REFUSED
    if (action.startsWith("funding")) return { state: "funding", view: { review: {}, access: ACCESS, default_initiation: "guest", default_retention: "hub" } }
    if (action === "session/start") return { state: "session", view: TURN }
    return NO_SESSIONS
  })
  await press("computer-session-new")
  expect(testId("computer-session-servers")).toBeNull()
  await type("computer-session-prompt", PROMPT)
  await press("computer-session-start")
  expect(sent.find((body) => body.request?.action === "start")!.request).not.toHaveProperty("servers")
})

test("a session that answers again after its turn ended here is followed, and watched only while it runs", async () => {
  const ended = { state: "ended", end: { type: "end_turn" }, failure: null }
  const said = (text: string) => [{ type: "text", text }]
  let answering: string[] = []
  const { sent } = await mount("running", (action, body) => {
    if (action === "status") return CONNECTED
    if (action === "builds") return { state: "builds", view: BUILDS }
    if (action.startsWith("funding")) return { state: "funding", view: { review: {}, access: ACCESS, default_initiation: "guest", default_retention: "hub" } }
    if (action === "session/start") return { state: "session", view: TURN }
    if (action === "session/watch") {
      if (answering.length === 0) return { state: "session", view: { ...TURN, status: ended, events: said(ANSWER), next: 1, revision: 2 } }
      return body.request!.started_ms === 1 ? { state: "session", view: { ...TURN, started_ms: 2, events: said(AGAIN), next: 1 } } : undefined
    }
    if (action === "archive/list") return { view: { state: "list", sessions: [], answering } }
    return undefined
  })
  const watched = () => sent.filter((body) => body.request?.action === "watch").map(({ request }) => [request!.started_ms, request!.seen, request!.after])
  await press("computer-session-new")
  await type("computer-session-prompt", PROMPT)
  await press("computer-session-start")
  await settled()
  expect(watched()).toEqual([[1, 1, 0]])
  answering = [SESSION]
  await press("computer-sessions-back")
  await settled()
  await act(async () => testId("computer-session-row")!.querySelector("button")!.click())
  await settled()
  await settled()
  expect(watched()).toEqual([[1, 1, 0], [1, 2, 1], [2, 1, 1]])
  expect([...document.querySelectorAll('[data-testid="computer-session-live"]')].map((live) => live.textContent)).toEqual([ANSWER, AGAIN])
  expect(testId("computer-session-stop")).not.toBeNull()
})

test("the hub's copy stays readable while the computer is stopped, and says what it may lack", async () => {
  await mount("stopped", (action) => {
    if (action === "status") return { state: "registered", enrollment: 4, archive_sha256: ARCHIVE }
    if (action === "builds") return { state: "builds", view: BUILDS }
    if (action === "archive/list") return { view: { state: "list", sessions: [{ ...ENTRY, incomplete: true }], answering: [] } }
    if (action === "archive/read") {
      const items = [
        { id: "1", parent_id: null, supersedes: null, group_id: "g", subagent: null, partial: false, content: { user: { text: PROMPT } } },
        { id: "2", parent_id: "1", supersedes: null, group_id: "g", subagent: null, partial: false, content: { assistant: { text: ANSWER, summary: false } } },
      ]
      return { view: { state: "transcript", title: "Files", model: CHOICE.model, created_at: 1, updated_at: 1, incomplete: true, revision: 1, items, next: null } }
    }
    return undefined
  })
  expect(testId("computer-session-row")!.querySelector("time")!.dateTime).toBe("2026-12-01T00:00:00.000Z")
  await act(async () => testId("computer-session-row")!.querySelector("button")!.click())
  await settled()
  expect(testId("computer-session-messages")!.textContent).toContain(ANSWER)
  expect(testId("computer-session-incomplete")!.textContent).toBe(INCOMPLETE_DETAIL)
  expect(testId("computer-session")!.textContent).toContain(READ_ONLY_COPY)
  expect(testId("computer-session-send")).toBeNull()
})

test("a linked machine that does not forward the computer shows the command that does", async () => {
  await mount("running", (action) => (action === "remote/status" ? { state: "disabled" } : action === "archive/list" ? NO_SESSIONS : REFUSED), LINKED)
  expect(testId("computer-node-failed")!.textContent).toContain(REFUSED)
  expect(testId("computer-forward-command")!.textContent).toBe(forwardCommand(HUB, ID))
  expect(testId("computer-node-turn-on")!.hasAttribute("disabled")).toBe(true)
})

test("a hub that cannot tell the status of a linked machine's computer shows the command too", async () => {
  await mount("running", (action) => (action === "archive/list" ? NO_SESSIONS : REFUSED), LINKED)
  expect(testId("computer-node-failed")!.textContent).toContain(REFUSED)
  expect(testId("computer-forward-command")!.textContent).toBe(forwardCommand(HUB, ID))
})

test("a hub that cannot tell its own build does not blame the linked machine", async () => {
  await mount("running", (action, body) => {
    if (action === "remote/status") return { state: "disabled" }
    if (action === "builds") return body.host === null ? REFUSED : { state: "builds", view: BUILDS }
    return NO_SESSIONS
  }, LINKED)
  expect(testId("computer-builds-failed")!.textContent).toContain(REFUSED)
  expect(testId("computer-forward-command")).toBeNull()
  expect(testId("computer-node-turn-on")!.hasAttribute("disabled")).toBe(true)
})

test("a linked machine that forwards only other computers refuses the enrollment, and the command shows below", async () => {
  const { lifecycle } = await mount("running", (action) => {
    if (action === "remote/status") return { state: "disabled" }
    if (action === "builds") return { state: "builds", view: BUILDS }
    return action === "remote/review" ? REFUSED : NO_SESSIONS
  }, LINKED)
  expect(testId("computer-forward-command")).toBeNull()
  await press("computer-node-turn-on")
  await settled()
  expect(lifecycle).toEqual(["stop", "start"])
  expect(testId("computer-node-refused")!.textContent).toContain(REFUSED)
  expect(testId("computer-forward-command")!.textContent).toBe(forwardCommand(HUB, ID))
})

test("a linked machine that no longer forwards a registered computer shows the command and no restart", async () => {
  await mount("running", (action) => {
    if (action === "remote/status") return { state: "disconnected", enrollment: 4, archive_sha256: ARCHIVE }
    return action === "archive/list" ? NO_SESSIONS : REFUSED
  }, LINKED)
  expect(testId("computer-forward-command")!.textContent).toBe(forwardCommand(HUB, ID))
  expect(testId("computer-node")!.textContent).not.toContain("starting")
  expect(testId("computer-node-restart")).toBeNull()
})
