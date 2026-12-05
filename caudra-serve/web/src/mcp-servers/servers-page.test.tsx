import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { TooltipProvider } from "#web/components/ui/tooltip"
import { MCP_UNSUPPORTED, McpServersPage } from "#web/mcp-servers/servers-page"
import { nodeIdSchema } from "@/lib/node"
import { authPath, finishPath, MCP_AUTH_OPERATION, MCP_READ_OPERATION, MCP_WRITE_OPERATION, mcpPath, serverPath, type McpReply } from "@/mcp-servers/api"
import { DEFAULT_TIMEOUT_MS } from "@/mcp-servers/form"
import { cleanupSkipped, FROM_HUB, lentRefused, READ_ONLY_MCP, replacedByHub, savedText, signedInText, signedOutText, signInStayed, STALE_FORM, TRUST_LABELS, turnedText, URL_HIDDEN_BY_HUB } from "@/mcp-servers/text"
import { appRouter } from "#web/router"
import { capabilitiesPath } from "@/settings/api"
import { createAppStore, StoreContext } from "@/store"

const GPU = nodeIdSchema.parse("g".repeat(43))
const REVISION = "rev-1"
const STALE_STATUS = 412
const CODE_CANARY = "code-canary-7781"
const OPERATIONS = [MCP_READ_OPERATION, MCP_WRITE_OPERATION, MCP_AUTH_OPERATION]
const REACHED = { sessions: 2, server_sets: 1 }
const AUTHORIZE = "https://auth.example.com/authorize?state=s1"
const REDIRECT = "https://caudra.ai/mcp/oauth/callback"
const REPLY: McpReply = {
  revision: REVISION,
  applies: "now",
  sessions: 2,
  server_sets: 1,
  servers: [
    { name: "docs", enabled: true, timeout: DEFAULT_TIMEOUT_MS, transport: "stdio", command: ["npx", "-y", "…"], environment: [{ name: "TOKEN" }], headers: [], live: { connected: 2 } },
    { name: "issues", enabled: true, timeout: DEFAULT_TIMEOUT_MS, transport: "http", url: "https://issues.example.com/mcp", environment: [], headers: [], oauth: { client_id: "caudra" }, sign_in: { signed_in: false }, live: { needs_auth: 2 } },
  ],
  projects: [{ root: "/work/app", servers: [{ name: "lint", enabled: true, transport: "stdio", command: ["lint-mcp"], environment: [], headers: [], trust: "untrusted", replaced_by_hub: true }] }],
  projects_omitted: 0,
  lent: { hub: "hub-id", servers: [{ name: "manuals", url: "https://manuals.example.com/mcp", timeout: DEFAULT_TIMEOUT_MS, live: {} }, { name: "vault", timeout: DEFAULT_TIMEOUT_MS, live: {} }], refused: [{ name: "wiki", code: "name_taken" }] },
}

interface Sent {
  path: string
  method: string
  ifMatch: string | null
  body: unknown
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

const settled = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })
const testId = (id: string, within: ParentNode = document) => within.querySelector<HTMLElement>(`[data-testid="${id}"]`)
const card = (name: string) => document.querySelector<HTMLElement>(`[data-testid="mcp-server"][data-server="${name}"]`)!

async function mount(answer: (sent: Sent) => Response | undefined = () => undefined, operations = OPERATIONS, listed: () => McpReply = () => REPLY) {
  const sent: Sent[] = []
  const store = createAppStore({
    fetch: async (requested, init) => {
      const request = { path: String(requested), method: init?.method ?? "GET", ifMatch: new Headers(init?.headers).get("If-Match"), body: init?.body ? JSON.parse(String(init.body)) as unknown : null }
      sent.push(request)
      if (request.path === capabilitiesPath(GPU)) return Response.json({ version: 1, operations })
      if (request.path === mcpPath(GPU)) return Response.json(listed())
      return answer(request) ?? new Promise<Response>(() => undefined)
    },
    storage: { getItem: () => "device-token", setItem: () => {}, removeItem: () => {} },
    openSocket: () => new Promise(() => {}),
    route: { read: () => null, write: () => {} },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => {},
  })
  const router = appRouter(createMemoryHistory({ initialEntries: [`/nodes/${GPU}/mcp`] }))
  await router.load()
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(
    <RouterContextProvider router={router}>
      <StoreContext.Provider value={store}>
        <TooltipProvider><McpServersPage node={GPU} /></TooltipProvider>
      </StoreContext.Provider>
    </RouterContextProvider>,
  ))
  await settled()
  return { sent, writes: () => sent.filter(({ method }) => method !== "GET") }
}

async function click(element: HTMLElement | null) {
  await act(async () => element!.click())
  await settled()
}

async function type(id: string, text: string) {
  const field = testId(id) as HTMLInputElement
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(field, text)
    field.dispatchEvent(new Event("input", { bubbles: true }))
  })
}

async function menuAction(within: HTMLElement, id: string) {
  await act(async () => void testId("mcp-menu", within)!.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true })))
  await click(testId(id))
}

test("the node's own, lent and project servers show as written, the lent and project ones locked", async () => {
  await mount()

  expect(card("docs").textContent).toContain("npx -y …")
  expect(card("docs").textContent).toContain("Sets TOKEN")
  const lent = testId("mcp-lent")!
  expect(lent.textContent).toContain(FROM_HUB)
  expect(testId("mcp-menu", lent)).toBeNull()
  expect(testId("mcp-lent-refused")?.textContent).toBe(lentRefused("wiki", "name_taken"))
  expect(testId("mcp-url-hidden", lent)?.textContent).toBe(URL_HIDDEN_BY_HUB)
  const project = testId("mcp-project-server")!
  expect(testId("mcp-trust", project)?.textContent).toBe(TRUST_LABELS.untrusted.label)
  expect(testId("mcp-replaced-by-hub", project)?.textContent).toBe(replacedByHub("lint"))
  expect(testId("mcp-menu", project)).toBeNull()
})

test("a node that does not serve its MCP servers says so and reads nothing", async () => {
  const { sent } = await mount(undefined, ["settings.read"])

  expect(testId("mcp-unsupported")?.textContent).toBe(MCP_UNSUPPORTED)
  expect(sent.map(({ path }) => path)).toEqual([capabilitiesPath(GPU)])
})

test("a node that lets this page only read offers no change and no sign-in", async () => {
  await mount(undefined, [MCP_READ_OPERATION])

  expect(testId("mcp-read-only")?.textContent).toBe(READ_ONLY_MCP)
  expect(testId("mcp-add")).toBeNull()
  expect(testId("mcp-switch", card("docs"))).toBeNull()
  expect(testId("mcp-menu", card("docs"))).toBeNull()
  expect(testId("mcp-sign-in", card("issues"))).toBeNull()
})

test("the switch on a card turns the server off at the revision read, and says which sessions it reached", async () => {
  const { writes } = await mount(({ path }) => (path === serverPath(GPU, "docs") ? Response.json({ revision: "rev-2", applies: "now", ...REACHED }) : undefined))

  await click(testId("mcp-switch", card("docs")))

  expect(writes()).toEqual([{ path: serverPath(GPU, "docs"), method: "PATCH", ifMatch: `"${REVISION}"`, body: { enabled: false } }])
  expect(testId("mcp-notice")?.textContent).toBe(turnedText("docs", false, REACHED))
  expect(testId("mcp-read-only")).toBeNull()
})

test("an edit keeps the command as null and the saved variable, and says which sessions it reached", async () => {
  const { writes } = await mount(({ path }) => (path === serverPath(GPU, "docs") ? Response.json({ revision: "rev-2", added: false, applies: "now", ...REACHED }) : undefined))

  await menuAction(card("docs"), "mcp-edit")
  await type("mcp-timeout", "60")
  await click(testId("mcp-form-save"))

  expect(writes()).toEqual([{ path: serverPath(GPU, "docs"), method: "PUT", ifMatch: `"${REVISION}"`, body: { timeout: 60_000, command: null, environment: { TOKEN: null } } }])
  expect(testId("mcp-notice")?.textContent).toBe(savedText("docs", REACHED))
  expect(testId("mcp-form")).toBeNull()
})

test("a save at a stale revision keeps the form and offers Reload", async () => {
  await mount(({ method }) => (method === "PUT" ? Response.json({ error: "stale", kind: "stale" }, { status: STALE_STATUS }) : undefined))

  await menuAction(card("docs"), "mcp-edit")
  await click(testId("mcp-form-save"))

  expect(testId("mcp-form-stale")?.textContent).toContain(STALE_FORM)
  expect((testId("mcp-form-save") as HTMLButtonElement).disabled).toBe(true)
})

const withoutDocs = (revision: string): McpReply => ({ ...REPLY, revision, servers: REPLY.servers.filter((server) => server.name !== "docs") })

async function removeDocs() {
  await menuAction(card("docs"), "mcp-remove")
  await click(testId("mcp-remove-confirm"))
}

test("a removal that kept the sign-in offers to finish it, against a fresh read of the list", async () => {
  let removed = false
  let cleaned = false
  const { writes } = await mount(({ method }) => {
    if (method !== "DELETE") return undefined
    if (!removed) {
      removed = true
      return Response.json({ error: "stays", kind: "partly_removed" }, { status: 500 })
    }
    cleaned = true
    return Response.json({ revision: "rev-3", signed_out: true, applies: "now", sessions: 0, server_sets: 0 })
  }, OPERATIONS, () => (removed ? withoutDocs("rev-2") : REPLY))

  await removeDocs()
  expect(testId("mcp-cleanup")?.textContent).toContain(signInStayed("docs"))
  await click(testId("mcp-retry-cleanup"))

  expect(cleaned).toBe(true)
  expect(writes().map(({ method, ifMatch }) => [method, ifMatch])).toEqual([["DELETE", `"${REVISION}"`], ["DELETE", '"rev-2"']])
  expect(testId("mcp-cleanup")).toBeNull()
  expect(testId("mcp-notice")?.textContent).toBe(signedOutText("docs", { sessions: 0, server_sets: 0 }))
})

test("the cleanup leaves a server added again under the name signed in", async () => {
  const { writes } = await mount(({ method }) => (method === "DELETE" ? Response.json({ error: "busy", kind: "retry" }, { status: 503 }) : undefined))

  await removeDocs()
  await click(testId("mcp-retry-cleanup"))

  expect(writes()).toHaveLength(1)
  expect(testId("mcp-cleanup")).toBeNull()
  expect(testId("mcp-notice")?.textContent).toBe(cleanupSkipped("docs"))
})

test("a stale save of a server that is gone closes its form and frees Add", async () => {
  let stale = false
  await mount(({ method }) => {
    if (method !== "PUT") return undefined
    stale = true
    return Response.json({ error: "stale", kind: "stale" }, { status: STALE_STATUS })
  }, OPERATIONS, () => (stale ? withoutDocs("rev-2") : REPLY))

  await menuAction(card("docs"), "mcp-edit")
  await click(testId("mcp-form-save"))

  expect(testId("mcp-form")).toBeNull()
  expect((testId("mcp-add") as HTMLButtonElement).disabled).toBe(false)
})

test("Reload saves against the revision a read made after it", async () => {
  let puts = 0
  const { writes } = await mount(({ method }) => {
    if (method !== "PUT") return undefined
    puts += 1
    return puts === 1 ? Response.json({ error: "stale", kind: "stale" }, { status: STALE_STATUS }) : Response.json({ revision: "rev-3", added: false, applies: "now", ...REACHED })
  }, OPERATIONS, () => (puts === 0 ? REPLY : { ...REPLY, revision: "rev-2" }))

  await menuAction(card("docs"), "mcp-edit")
  await click(testId("mcp-form-save"))
  await click(testId("mcp-form-reload"))
  await click(testId("mcp-form-save"))

  expect(writes().map(({ ifMatch }) => ifMatch)).toEqual([`"${REVISION}"`, '"rev-2"'])
  expect(testId("mcp-form")).toBeNull()
})

test.each([
  ["an expired sign-in offers a new one", { kind: "expired" }, 410, true],
  ["an address the node could not read waits for another paste", { kind: "redirect" }, 422, false],
])("%s", async (_, refusal, status, ended) => {
  let begun = 0
  await mount(({ path }) => {
    if (path === authPath(GPU, "issues")) return Response.json({ flow: `f${++begun}`, authorize_url: AUTHORIZE, redirect_uri: REDIRECT }, { status: 201 })
    if (path === finishPath(GPU, "issues", "f1")) return Response.json({ error: "no", ...refusal }, { status })
    return undefined
  })

  await click(testId("mcp-sign-in", card("issues")))
  await type("mcp-sign-in-pasted", `${REDIRECT}?code=${CODE_CANARY}&state=s1`)
  await click(testId("mcp-sign-in-finish"))

  expect(testId("mcp-sign-in-failed")).not.toBeNull()
  expect(testId("mcp-sign-in-pasted") === null).toBe(ended)
  if (!ended) return
  await click(testId("mcp-sign-in-again"))
  expect(begun).toBe(2)
  expect(testId("mcp-sign-in-pasted")).not.toBeNull()
})

test("a sign-in opens the server's page and finishes with the pasted address, which stays out of the page after", async () => {
  const { writes } = await mount(({ path }) => {
    if (path === authPath(GPU, "issues")) return Response.json({ flow: "f1", authorize_url: AUTHORIZE, redirect_uri: REDIRECT }, { status: 201 })
    if (path === finishPath(GPU, "issues", "f1")) return Response.json({ sign_in: { signed_in: true }, ...REACHED })
    return undefined
  })

  await click(testId("mcp-sign-in", card("issues")))
  expect(testId("mcp-sign-in-open")?.getAttribute("href")).toBe(AUTHORIZE)
  await type("mcp-sign-in-pasted", `${REDIRECT}?code=${CODE_CANARY}&state=s1`)
  await click(testId("mcp-sign-in-finish"))

  expect(writes()).toEqual([
    { path: authPath(GPU, "issues"), method: "POST", ifMatch: null, body: null },
    { path: finishPath(GPU, "issues", "f1"), method: "POST", ifMatch: null, body: { redirect_url: `${REDIRECT}?code=${CODE_CANARY}&state=s1` } },
  ])
  expect(testId("mcp-sign-in-dialog")).toBeNull()
  expect(testId("mcp-notice")?.textContent).toBe(signedInText("issues", REACHED))
  expect(document.body.innerHTML).not.toContain(CODE_CANARY)
})
