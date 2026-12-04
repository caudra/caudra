import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { TooltipProvider } from "#web/components/ui/tooltip"
import { MCP_UNSUPPORTED, McpServersPage } from "#web/mcp-servers/servers-page"
import { nodeIdSchema } from "@/lib/node"
import { authPath, finishPath, MCP_AUTH_OPERATION, MCP_READ_OPERATION, MCP_WRITE_OPERATION, mcpPath, serverPath, type McpReply } from "@/mcp-servers/api"
import { DEFAULT_TIMEOUT_MS } from "@/mcp-servers/form"
import { FROM_HUB, lentRefused, replacedByHub, savedText, signedInText, STALE_FORM, TRUST_LABELS } from "@/mcp-servers/text"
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
  lent: { hub: "hub-id", servers: [{ name: "manuals", url: "https://manuals.example.com/mcp", timeout: DEFAULT_TIMEOUT_MS, live: {} }], refused: [{ name: "wiki", code: "name_taken" }] },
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

async function mount(answer: (sent: Sent) => Response | undefined = () => undefined, operations = OPERATIONS) {
  const sent: Sent[] = []
  const store = createAppStore({
    fetch: async (requested, init) => {
      const request = { path: String(requested), method: init?.method ?? "GET", ifMatch: new Headers(init?.headers).get("If-Match"), body: init?.body ? JSON.parse(String(init.body)) as unknown : null }
      sent.push(request)
      if (request.path === capabilitiesPath(GPU)) return Response.json({ version: 1, operations })
      if (request.path === mcpPath(GPU)) return Response.json(REPLY)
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

  expect(testId("mcp-add")).toBeNull()
  expect(testId("mcp-menu", card("docs"))).toBeNull()
  expect(testId("mcp-sign-in", card("issues"))).toBeNull()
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
