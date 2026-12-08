import { afterAll, afterEach, beforeAll, beforeEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { appRouter } from "#web/router"
import { linkOf, parseGraphLink, EMPTY_GRAPH_STATE } from "@/graph/link"
import { testNodeId } from "@/test/ids"
import { createAppStore, StoreContext, type AppStore } from "@/store"
import { workbenchClient } from "@/workbench/client"
import { ADD_TO_TARGET, listTarget, targetFile } from "#web/test/send-target"
import GraphView from "./graph-view"
import {
  ADD_SELECTION, AGAINST_LINK, GRAPH_PANES_LABEL, GRAPHS_OFF_STEPS, GRAPHS_OFF_TITLE, OPEN_AS_TEXT, PANE_NAMES, REVIEW_WORKING_TREE, ROWS_LABEL, SEARCH_LABEL,
  VERDICT_NAMES, viewSummary,
} from "./graph-words"

const golden: Record<string, unknown> = await Bun.file(new URL("../../client/src/graph/fixtures/golden.json", import.meta.url)).json()
const SESSION = "s"
const TAB = "file:tree:people.cgraph"
const PATH = "people.cgraph"
const NODE = testNodeId("node")
const VIEWPORT_PX = 600
const OFF_STATUS = 409
const ADA = "o_ada"
const ACME = "o_acme"
const DEE = "o_dee"
/** A quote and a source a hostile file could hold: markup in its text and a script address. */
const HOSTILE_QUOTE = '<img src=x onerror="alert(1)">Ada'
const HOSTILE_URL = "javascript:alert(1)"
const SAFE_URL = "https://example.com/team"
const clientHeight = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "clientHeight")!

type Replies = Record<string, unknown>
type Sent = { route: string; body: Record<string, unknown> }

globalThis.IS_REACT_ACT_ENVIRONMENT = true
let store: AppStore
let router: ReturnType<typeof appRouter>
const mounted: Root[] = []

beforeAll(() => { Object.defineProperty(HTMLElement.prototype, "clientHeight", { configurable: true, get: () => VIEWPORT_PX }) })
afterAll(() => { Object.defineProperty(HTMLElement.prototype, "clientHeight", clientHeight) })

beforeEach(async () => {
  store = createAppStore({
    fetch: () => new Promise(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
})

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

/** The golden reply of each route, `rows` by the kind asked, overridden by `replies`. */
function reply(route: string, body: Record<string, unknown>, replies: Replies): unknown {
  if (route in replies) return replies[route]
  if (route === "rows") return golden[body.kind === "links" ? "rows" : "objectRows"]
  return golden[route]
}

/** The graph view of `PATH` on a server that answers `replies`, or refuses every read with
 * `refusal`, and the reads it sent. */
async function shown({ replies = {}, refusal, search = "", openSource = () => undefined }: { replies?: Replies; refusal?: unknown; search?: string; openSource?: () => void } = {}) {
  listTarget(store, SESSION)
  router = appRouter(createMemoryHistory({ initialEntries: [`/sessions/${SESSION}${search}`] }))
  await router.load()
  const sent: Sent[] = []
  const client = workbenchClient("tree", {
    node: NODE, token: () => "device",
    fetch: async (path, init) => {
      const route = new URL(path, "https://hub.example").pathname.split("/graph/")[1] ?? ""
      const body = init?.body ? JSON.parse(String(init.body)) as Record<string, unknown> : {}
      sent.push({ route, body })
      if (refusal) return Response.json(refusal, { status: OFF_STATUS })
      return Response.json(reply(route, body, replies))
    },
  })
  const host = document.createElement("div")
  document.body.append(host)
  const root = createRoot(host)
  mounted.push(root)
  await act(async () => root.render(
    <RouterContextProvider router={router}>
      <StoreContext.Provider value={store}><GraphView tab={TAB} path={PATH} client={client} version="v1" focused openSource={openSource} source={targetFile(PATH)} /></StoreContext.Provider>
    </RouterContextProvider>,
  ))
  await settle()
  return { host, sent }
}

async function settle() {
  for (let round = 0; round < 5; round++) await act(async () => { await Promise.resolve() })
}

function button(host: ParentNode, text: string): HTMLButtonElement {
  const found = [...host.querySelectorAll("button")].find(candidate => candidate.textContent === text || candidate.getAttribute("aria-label") === text)
  if (!found) throw new Error(`no button ${text}`)
  return found
}

function pane(host: HTMLElement, name: string): HTMLElement {
  const trigger = [...host.querySelectorAll<HTMLElement>("[role=tab]")].find(tab => tab.textContent === name)
  if (!trigger) throw new Error(`no tab ${name}`)
  return trigger
}

async function type(input: HTMLInputElement, text: string) {
  await act(async () => {
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!
    setter.call(input, text)
    input.dispatchEvent(new Event("input", { bubbles: true }))
  })
  await settle()
}

async function press(target: Element, key: string, shiftKey = false) {
  await act(async () => { target.dispatchEvent(new KeyboardEvent("keydown", { key, shiftKey, bubbles: true })) })
  await settle()
}

const searchBox = (host: HTMLElement) => host.querySelector<HTMLInputElement>(`input[aria-label="${SEARCH_LABEL}"]`)!
const linkState = () => parseGraphLink((router.latestLocation.search as { graph?: unknown }).graph)

test("a server with graphs off says how to turn them on and opens the file as text", async () => {
  let opened = 0
  const { host } = await shown({ refusal: golden.off, openSource: () => { opened++ } })
  expect(host.textContent).toContain(GRAPHS_OFF_TITLE)
  expect(host.textContent).toContain(GRAPHS_OFF_STEPS)
  await act(async () => button(host, OPEN_AS_TEXT).click())
  expect(opened).toBe(1)
})

test("Enter on a hit selects it, focuses it and shows its evidence", async () => {
  const { host, sent } = await shown()
  await type(searchBox(host), "ada")
  expect(host.querySelector("[role=option]")?.textContent).toContain("Ada")
  await press(searchBox(host), "Enter")

  expect(pane(host, PANE_NAMES.focus).getAttribute("aria-selected")).toBe("true")
  expect(sent.find(read => read.route === "focus")?.body).toMatchObject({ roots: [ADA], hops: 1 })
  expect(host.querySelector("[data-testid=graph-focus]")?.textContent).toContain("Acme")
  const evidence = host.querySelector("[data-testid=graph-evidence]")!.textContent
  expect(evidence).toContain("Ada is an engineer")
  expect(evidence).toContain("Checked with Ada.")
  expect(evidence).toContain("Team page")
  expect([...host.querySelectorAll("[data-testid=graph-evidence] dt")].map(term => term.textContent)).toContain("role")
  expect(evidence).not.toContain("p:local/role")
  expect(linkState()).toMatchObject({ tab: TAB, pane: "focus", selected: [ADA], focus: ADA })
})

test("Shift+Enter on a hit adds it to the selection and stays on the pane", async () => {
  const search = golden.search as { items: { node: object }[] }
  const acme = { ...search, items: [{ ...search.items[0]!, node: { id: ACME, label: "Acme", types: [], status: null } }] }
  const kept = linkOf(TAB, { ...EMPTY_GRAPH_STATE, selected: [ADA] })
  const { host } = await shown({ replies: { search: acme }, search: `?graph=${encodeURIComponent(JSON.stringify(kept))}` })
  await type(searchBox(host), "acme")
  await press(searchBox(host), "Enter", true)
  expect(linkState()).toMatchObject({ pane: "table", selected: [ADA, ACME] })
  expect(linkState()?.focus).toBeUndefined()
})

test("search, time controls, outline, panes, rows and evidence follow in reading order, and nothing jumps the Tab order", async () => {
  const kept = linkOf(TAB, { ...EMPTY_GRAPH_STATE, selected: [ADA] })
  const { host } = await shown({ search: `?graph=${encodeURIComponent(JSON.stringify(kept))}` })
  expect([...host.querySelectorAll<HTMLElement>("[tabindex]")].filter(element => element.tabIndex > 0)).toEqual([])
  const stops = [
    searchBox(host),
    host.querySelector("[data-testid=graph-time] input"),
    host.querySelector("summary"),
    host.querySelector(`[role=tablist][aria-label="${GRAPH_PANES_LABEL}"]`),
    host.querySelector(`[role=listbox][aria-label="${ROWS_LABEL}"]`),
    host.querySelector("[data-testid=graph-evidence]"),
  ]
  expect(stops).not.toContain(null)
  for (const [index, stop] of stops.slice(1).entries()) {
    expect(stops[index]!.compareDocumentPosition(stop!) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
  }
})

test("every read passes the view the time controls set", async () => {
  const { host, sent } = await shown()
  const valid = host.querySelector<HTMLInputElement>("[data-testid=graph-time] input[type=date]")!
  await type(valid, "2025-03-01")
  expect(sent.filter(read => read.route === "outline").at(-1)?.body.view).toEqual({ valid_at: "2025-03-01" })
  expect(sent.filter(read => read.route === "rows").at(-1)?.body.view).toEqual({ valid_at: "2025-03-01" })
  expect(linkState()?.valid).toBe("2025-03-01")
})

test("one button names the view and folds the time controls, and Escape folds them back onto it", async () => {
  const { host } = await shown()
  const toggle = button(host, viewSummary({}))
  const controls = host.querySelector<HTMLElement>(`#${CSS.escape(toggle.getAttribute("aria-controls")!)}`)!
  expect(toggle.getAttribute("aria-expanded")).toBe("false")
  expect(controls.tagName).toBe("FIELDSET")
  await act(async () => toggle.click())
  expect(toggle.getAttribute("aria-expanded")).toBe("true")
  await type(controls.querySelector<HTMLInputElement>("input[type=date]")!, "2025-03-01")
  expect(toggle.textContent).toBe(viewSummary({ valid: "2025-03-01" }))
  await press(controls.querySelector("input[type=date]")!, "Escape")
  expect(toggle.getAttribute("aria-expanded")).toBe("false")
  expect(document.activeElement).toBe(toggle)
})

test("the table is a listbox the arrows move through, and Enter focuses the row", async () => {
  const { host } = await shown()
  const rows = host.querySelector<HTMLElement>(`[role=listbox][aria-label="${ROWS_LABEL}"]`)!
  expect([...rows.querySelectorAll("[role=option]")].map(option => option.textContent)).toEqual([expect.stringContaining("Acme"), expect.stringContaining("Ada")])
  expect(rows.tabIndex).toBe(0)
  await press(rows, "ArrowDown")
  expect(rows.getAttribute("aria-activedescendant")).toEndWith("-1")
  await press(rows, "Enter")
  expect(linkState()).toMatchObject({ pane: "focus", focus: ADA, selected: [ADA] })
})

test("text from the file shows as text, and only a web address becomes a link", async () => {
  const [link, claim, note] = (golden.evidence as { items: Record<string, unknown>[] }).items
  const hostile = { ...claim, claim: { ...claim!.claim as object, selector: { exact: HOSTILE_QUOTE } }, source: { kind: "source", id: "s_bad", title: "Bad", url: HOSTILE_URL } }
  const safe = { ...link, source: { kind: "source", id: "s_web", title: "Team page", url: SAFE_URL, published_at: "2025-01-02" } }
  const { host } = await shown({ replies: { evidence: { ...golden.evidence as object, items: [safe, hostile, note] } }, search: `?graph=${encodeURIComponent(JSON.stringify(linkOf(TAB, { ...EMPTY_GRAPH_STATE, selected: [ADA] })))}` })
  const evidence = host.querySelector("[data-testid=graph-evidence]")!
  expect(evidence.querySelector("img")).toBeNull()
  expect(evidence.textContent).toContain(HOSTILE_QUOTE)
  const anchors = [...evidence.querySelectorAll("a")]
  expect(anchors.map(anchor => [anchor.getAttribute("href"), anchor.getAttribute("rel"), anchor.getAttribute("target")])).toEqual([[SAFE_URL, "noopener noreferrer", "_blank"]])
})

test("a reload shows the pane, selection and view the address kept for this tab", async () => {
  const kept = linkOf(TAB, { ...EMPTY_GRAPH_STATE, pane: "paths", selected: [ADA], from: ADA, to: ACME, known: "2025-02-01" })
  const { host, sent } = await shown({ search: `?graph=${encodeURIComponent(JSON.stringify(kept))}` })
  expect(pane(host, PANE_NAMES.paths).getAttribute("aria-selected")).toBe("true")
  expect(sent.find(read => read.route === "routes")?.body).toMatchObject({ from: ADA, to: ACME, view: { known_at: "2025-02-01" } })
})

test("a step taken against its link points back and says so", async () => {
  const routes = golden.routes as { page: { items: { steps: object[]; nodes: object[] }[] } }
  const backwards = { ...routes, page: { ...routes.page, items: [{ ...routes.page.items[0]!, steps: [{ start: ACME, link: "l_ada_acme", link_type: "lt:local/works_at", way: "in", end: ADA }] }] } }
  const kept = linkOf(TAB, { ...EMPTY_GRAPH_STATE, pane: "paths", from: ACME, to: ADA })
  const { host } = await shown({ replies: { routes: backwards }, search: `?graph=${encodeURIComponent(JSON.stringify(kept))}` })
  const path = host.querySelector("[data-testid=graph-paths] ol button")!
  expect(path.textContent).toContain("Acme ←works at— ")
  expect(path.textContent).toContain(AGAINST_LINK)
  expect(path.textContent).not.toContain("→")
})

test("Add to session shows the text the model reads, then puts it in the session's message box as a chip", async () => {
  const kept = linkOf(TAB, { ...EMPTY_GRAPH_STATE, selected: [ADA] })
  const { host, sent } = await shown({ search: `?graph=${encodeURIComponent(JSON.stringify(kept))}` })
  await act(async () => button(host, ADD_SELECTION).click())
  await settle()
  const dialog = document.querySelector("[data-testid=graph-send]")!
  expect(sent.find(read => read.route === "attachment")?.body).toMatchObject({ ids: [ADA], view: {} })
  const text = (golden.attachment as { text: string }).text
  expect(dialog.querySelector("[data-testid=graph-send-text]")?.textContent).toEndWith(text)
  await act(async () => button(dialog, ADD_TO_TARGET).click())
  await settle()
  const attachments = store.getState().drafts[SESSION]?.attachments ?? []
  expect(attachments).toMatchObject([{ kind: "resource", block: { type: "resource", resource: { text }, _meta: { caudra: { graph: { objects: [ADA] } } } } }])
})

test("the changes pane lists each change with both sides and its field diffs", async () => {
  const kept = linkOf(TAB, { ...EMPTY_GRAPH_STATE, pane: "changes" })
  const { host, sent } = await shown({ search: `?graph=${encodeURIComponent(JSON.stringify(kept))}` })
  expect(sent.find(read => read.route === "diff")?.body).toMatchObject({ path: PATH, old: "1111111111111111111111111111111111111111" })
  const change = host.querySelector("[data-testid=graph-changes] article")!
  expect(change.getAttribute("aria-label")).toBe("Changed object o_cy")
  expect(change.querySelector("p")?.textContent).toBe("Cy → Cyrus")
  expect([...change.querySelectorAll("dt, dd")].map(cell => cell.textContent)).toEqual(["label", "Cy → Cyrus"])
})

test("the review pane lists what waits and writes a review only when a button is pressed", async () => {
  const queue = golden.queue as { page: { items: Record<string, unknown>[] } }
  const suggested = { ...queue, page: { ...queue.page, items: [{ ...queue.page.items[0], suggestion: { review: "r_1", answer: "different", verdict: "accept", confidence: 0.9, model: null, about: ACME } }] } }
  const kept = linkOf(TAB, { ...EMPTY_GRAPH_STATE, pane: "review" })
  const { host, sent } = await shown({ replies: { queue: suggested }, search: `?graph=${encodeURIComponent(JSON.stringify(kept))}` })
  const entry = host.querySelector("[data-testid=graph-review] article")!
  expect(entry.getAttribute("aria-label")).toBe(`object ${DEE}`)
  expect(entry.textContent).toContain("Dee")
  expect(entry.textContent).toContain("different (o_acme), so accept, 90% sure")
  expect(sent.some(read => read.route === "review")).toBe(false)

  const queued = sent.filter(read => read.route === "queue").length
  await act(async () => button(entry, VERDICT_NAMES.reject).click())
  await settle()

  const working = (golden.revisions as { working: { sha256: string } }).working.sha256
  expect(sent.find(read => read.route === "review")?.body).toEqual({ path: PATH, base: working, decisions: [{ target: DEE, verdict: "reject" }] })
  expect(sent.filter(read => read.route === "queue").length).toBeGreaterThan(queued)
})

test("a revision's version is read only in the review pane", async () => {
  const kept = linkOf(TAB, { ...EMPTY_GRAPH_STATE, pane: "review", revision: "2222222222222222222222222222222222222222" })
  const { host } = await shown({ search: `?graph=${encodeURIComponent(JSON.stringify(kept))}` })
  const review = host.querySelector("[data-testid=graph-review]")!
  expect(review.textContent).toContain(REVIEW_WORKING_TREE)
  expect(button(review, VERDICT_NAMES.accept).disabled).toBe(true)
})
