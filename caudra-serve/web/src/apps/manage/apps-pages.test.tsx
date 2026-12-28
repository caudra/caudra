import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act, type MouseEvent as ReactMouseEvent, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { EditorView } from "@codemirror/view"

import { APPS_PATH, appPath, type AppSource, type SourceFile } from "@/apps/api"
import { ACTIVE_REVISION, APP, DAILY, detail, OLDER_REVISION, run, RUN_ID, summary } from "@/apps/fixture"
import { sourceContext } from "@/apps/source"
import { HEALTH, UNKNOWN_OUTCOME_ADVICE } from "@/apps/text"
import { TRY_AGAIN } from "@/spaces/text"
import { createAppStore, StoreContext } from "@/store"
import { CiteSelection } from "#web/chat/cite"
import { TooltipProvider } from "#web/components/ui/tooltip"
import { ADD_TO_TARGET, listTarget } from "#web/test/send-target"
import { buttonNamed } from "#web/test/spaces"
import { toastsFromNow } from "#web/test/toasts"
import { OPEN_CHAT } from "#web/sessions/use-send-to"
import { appRouter } from "#web/router"
import { AppDetailPage } from "./app-detail"
import { DISMISS } from "./parts"
import { AppsPage, NO_APPS } from "./apps-page"
import { triggerSwitchLabel } from "./triggers"
import { EFFECTS_UNRECORDED, RunTrace, UNKNOWN_OUTCOME } from "./runs"
import { CHANGE_KINDS, changesSummary, NO_TEXT_DIFF } from "./revision-diff"
import { noFile, noRevision, NOT_TEXT, SHOW_ACTIVE, showFile } from "./source"

const CONFLICT = 409
const CONTEXT = "+ http https://wider.example.com"
const APPROVAL = "approval-1"
const NEWER_REVISION = "9a8b7c6d5e4f3a2b1c0d"
const NO_CONTENT = 204
const SERVER_ERROR = 500
const ENTRY = "app.ts"
const NOTES = "tests/notes.json"
const LOGO = "ui/logo.png"
const BIG = "ui/big.tsx"
const BIG_BYTES = 600_000
const MISSING_FILE = "ui/gone.tsx"
const OLD_SOURCE = "export const app = {}\n"
const NEW_SOURCE = "export const app = { name: \"standup\" }\n"
const CRLF_LINES = ["export const a = 1", "export const b = 2", "export const c = 3"]
const LF_LINES = ["export const a = 1", "export const b = 2"]
const SHOWN_SESSION = "s1"
const OTHER_SESSION = "s2"
/** Turns the lazy editor's import may take before it shows. */
const EDITOR_TRIES = 20

function sourceFile(path: string, text: string | null): SourceFile {
  return { path, bytes: text?.length ?? 4, id: text ?? path, text, omitted: text === null ? "binary" : null }
}

function tooLarge(id: string): SourceFile {
  return { path: BIG, bytes: BIG_BYTES, id, text: null, omitted: "too_large" }
}

const SOURCES: Record<string, AppSource> = {
  [ACTIVE_REVISION]: { revision: ACTIVE_REVISION, files: [sourceFile(ENTRY, NEW_SOURCE), sourceFile(NOTES, "[]"), tooLarge(NEW_SOURCE), sourceFile(LOGO, null)] },
  [OLDER_REVISION]: { revision: OLDER_REVISION, files: [sourceFile(ENTRY, OLD_SOURCE), sourceFile(NOTES, "[]"), tooLarge(OLD_SOURCE)] },
}

/** The detail page's server with each revision's source in `sources`. */
const sourceServer = (sources = SOURCES): Answer => (path, method) => {
  const revision = Object.keys(sources).find((known) => path === `${appPath(APP)}/revisions/${known}/source`)
  return revision ? Response.json(sources[revision]) : detailServer()(path, method)
}

interface Sent {
  path: string
  method: string
  body: unknown
}

type Answer = (path: string, method: string) => Response | undefined

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

const settled = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })
const testId = (id: string, within: ParentNode = document) => within.querySelector<HTMLElement>(`[data-testid="${id}"]`)

/** Mounts `page` at `address` on a server whose answers `answer` gives, never answering what it leaves out. */
async function mount(page: ReactNode, address: string, answer: Answer) {
  const sent: Sent[] = []
  const store = createAppStore({
    fetch: async (requested, init) => {
      const path = String(requested)
      const method = init?.method ?? "GET"
      if (method !== "GET") sent.push({ path, method, body: init?.body ? (JSON.parse(String(init.body)) as unknown) : null })
      return answer(path, method) ?? new Promise<Response>(() => undefined)
    },
    storage: { getItem: () => "device-token", setItem: () => {}, removeItem: () => {} },
    openSocket: () => new Promise(() => {}),
    route: { read: () => null, write: () => {} },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => {},
  })
  const router = appRouter(createMemoryHistory({ initialEntries: [address] }))
  await router.load()
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(
    <RouterContextProvider router={router}>
      <StoreContext.Provider value={store}>
        <TooltipProvider>{page}</TooltipProvider>
      </StoreContext.Provider>
    </RouterContextProvider>,
  ))
  await settled()
  return { sent, store, router }
}

const listing = (apps: unknown[]): Answer => (path) => (path === APPS_PATH ? Response.json({ apps }) : undefined)
const failing: Answer = (path) => (path === APPS_PATH ? new Response("down", { status: SERVER_ERROR }) : undefined)

/** The detail page's server: the app, its runs, and `more` for anything else. */
const detailServer = (more: Answer = () => undefined): Answer => (path, method) => {
  if (path === APPS_PATH) return Response.json({ apps: [summary()] })
  if (path === appPath(APP) && method === "GET") return Response.json(detail())
  if (path === `${appPath(APP)}/runs`) return Response.json({ runs: [run()], next: null })
  return more(path, method)
}

async function openTab(name: string) {
  const tab = [...document.querySelectorAll<HTMLElement>('[role="tab"]')].find((element) => element.textContent === name)!
  await act(async () => {
    tab.dispatchEvent(new MouseEvent("mousedown", { bubbles: true, button: 0 }))
  })
  await settled()
}

test("with no apps, says how to get one", async () => {
  await mount(<AppsPage />, "/hub/apps", listing([]))
  expect(testId("apps-empty")?.textContent).toContain(NO_APPS)
})

test("apps that could not be read are read again when asked", async () => {
  let answer = failing
  await mount(<AppsPage />, "/hub/apps", (path, method) => answer(path, method))
  const shown = () => [testId("apps-failed") !== null, document.querySelectorAll('[data-testid="app-row"]').length]
  expect(shown()).toEqual([true, 0])

  answer = listing([summary()])
  await act(async () => buttonNamed(TRY_AGAIN)?.click())
  await settled()
  expect(shown()).toEqual([false, 1])
})

test("lists each app with its health, its last run and its paused triggers", async () => {
  const failing = summary({
    health: "failing",
    reasons: [{ kind: "run_failed", run: RUN_ID, tool: "post", status: "failed", error: "script", finished_at: 1 }],
    last_run: { run: RUN_ID, tool: "post", status: "failed", principal: "trigger", started_at: 1, finished_at: 2 },
    paused_triggers: 2,
  })
  await mount(<AppsPage />, "/hub/apps", listing([failing, summary({ name: "triage", ui: true })]))
  const rows = document.querySelectorAll<HTMLElement>('[data-testid="app-row"]')
  expect([...rows].map((row) => row.dataset.app)).toEqual([APP, "triage"])
  expect(testId("app-health", rows[0])?.textContent).toBe(HEALTH.failing.label)
  expect(testId("app-last-run", rows[0])?.textContent).toContain("post · Failed")
  expect(testId("app-paused", rows[0])?.textContent).toBe("2 triggers paused")
  expect(testId("app-open", rows[0])).toBeNull()
  expect(testId("app-open", rows[1])).not.toBeNull()
})

test("a trigger's switch pauses it", async () => {
  const { sent } = await mount(<AppDetailPage name={APP} />, `/hub/apps/${APP}`, detailServer((path) => (path.endsWith("/pause") ? Response.json({ paused: 1 }) : undefined)))
  await openTab("Triggers")
  const daily = document.querySelector<HTMLElement>(`[data-testid="trigger"][data-trigger="${DAILY}"]`)!
  expect(daily.textContent).toContain("Weekdays at 09:00, UTC")
  const toggle = daily.querySelector<HTMLButtonElement>(`[aria-label="${triggerSwitchLabel(DAILY)}"]`)!
  await act(async () => toggle.click())
  await settled()
  expect(sent).toEqual([{ path: `${appPath(APP)}/triggers/${DAILY}/pause`, method: "POST", body: null }])
})

test("a rollback that reaches more shows what it grants and runs once approved", async () => {
  const { sent } = await mount(
    <AppDetailPage name={APP} />,
    `/hub/apps/${APP}`,
    detailServer((path) => {
      if (path !== `${appPath(APP)}/rollback`) return undefined
      return sent.at(-1)?.body && (sent.at(-1)!.body as { approval?: string }).approval === APPROVAL
        ? Response.json({ revision: OLDER_REVISION, previous: ACTIVE_REVISION })
        : Response.json({ reason: "confirm", revision: OLDER_REVISION, active: ACTIVE_REVISION, context: CONTEXT, connections: [], approval: APPROVAL }, { status: CONFLICT })
    })
  )
  await openTab("Revisions")
  const older = document.querySelector<HTMLElement>(`[data-testid="revision"][data-revision="${OLDER_REVISION}"]`)!
  await act(async () => testId("rollback", older)!.click())
  await act(async () => testId("rollback-confirm")!.click())
  await settled()
  expect(testId("rollback-context")?.textContent).toBe(CONTEXT)
  await act(async () => testId("rollback-approve")!.click())
  await settled()
  expect(sent.map((request) => request.body)).toEqual([
    { revision: OLDER_REVISION, expected: ACTIVE_REVISION },
    { revision: OLDER_REVISION, expected: ACTIVE_REVISION, approval: APPROVAL },
  ])
  expect(testId("rollback-widens")).toBeNull()
})

test("a run whose outcome is unknown says so and warns it is never retried", async () => {
  await mount(<RunTrace run={run({ status: "failed", outcome: { error: { kind: "unknown_outcome", message: "timed out" }, logs: [] } })} />, "/hub/apps", () => undefined)
  const notice = testId("run-unknown-outcome")!
  expect(notice.textContent).toContain(UNKNOWN_OUTCOME)
  expect(notice.textContent).toContain(UNKNOWN_OUTCOME_ADVICE)
})

test("a run that never finished can be dismissed from the overview", async () => {
  const stalled = detail({ health: "unknown", reasons: [{ kind: "run_stalled", run: RUN_ID, tool: "post", started_at: 1 }] })
  const { sent } = await mount(<AppDetailPage name={APP} />, `/hub/apps/${APP}`, (path, method) => {
    if (path === appPath(APP) && method === "GET") return Response.json(stalled)
    if (path.endsWith("/dismiss")) return new Response(null, { status: NO_CONTENT })
    return detailServer()(path, method)
  })
  expect(testId("app-dismiss")?.textContent).toBe(DISMISS)
  await act(async () => testId("app-dismiss")!.click())
  await act(async () => testId("app-dismiss-confirm")!.click())
  await settled()
  expect(sent).toEqual([{ path: `${appPath(APP)}/runs/${RUN_ID}/dismiss`, method: "POST", body: null }])
})

test("an app page reads the app again when only its health moves", async () => {
  let current = detail()
  const { store } = await mount(<AppDetailPage name={APP} />, `/hub/apps/${APP}`, (path, method) => {
    if (path === appPath(APP) && method === "GET") return Response.json(current)
    return detailServer()(path, method)
  })
  await act(async () => store.getState().hearAppChange({ app: APP, revision: ACTIVE_REVISION, state_clock: 1, activity_clock: 1, health_clock: 1 }))
  await settled()
  current = detail({ health: "needs_setup", reasons: [{ kind: "decisions_unavailable", cause: "not_configured" }] })
  await act(async () => store.getState().hearAppChange({ app: APP, revision: ACTIVE_REVISION, state_clock: 1, activity_clock: 1, health_clock: 2 }))
  await settled()
  expect(testId("app-reasons")?.querySelector("[data-reason]")?.getAttribute("data-reason")).toBe("decisions_unavailable")
})

test("uninstall removes the revision the dialog opened on, even after the app moved", async () => {
  let revision = ACTIVE_REVISION
  const { sent, store } = await mount(<AppDetailPage name={APP} />, `/hub/apps/${APP}`, (path, method) => {
    if (path === appPath(APP) && method === "GET") return Response.json(detail({ revision }))
    if (method === "DELETE") return new Response(null, { status: NO_CONTENT })
    return detailServer()(path, method)
  })
  await act(async () => testId("app-uninstall")!.click())
  revision = NEWER_REVISION
  await act(async () => store.getState().hearAppChange({ app: APP, revision, state_clock: 1, activity_clock: 1 }))
  await settled()
  await act(async () => testId("app-uninstall-confirm")!.click())
  await settled()
  expect(sent).toEqual([{ path: `${appPath(APP)}?revision=${ACTIVE_REVISION}`, method: "DELETE", body: null }])
})

test("a run that never finished says what it sent is not known", async () => {
  await mount(<RunTrace run={run({ status: "started", finished_at: null, outcome: null, effects: null })} />, "/hub/apps", () => undefined)
  expect(testId("run-no-effects")?.textContent).toBe(EFFECTS_UNRECORDED)
})

test("a press anywhere on an app's card outside its buttons opens its page", async () => {
  const { router } = await mount(<AppsPage />, "/hub/apps", listing([summary({ ui: true })]))
  await act(async () => testId("app-open")!.click())
  expect(router.state.location.pathname).toBe("/hub/apps")
  await act(async () => testId("app-activity")!.click())
  await settled()
  expect(router.state.location.pathname).toBe(`/hub/apps/${APP}`)
})

test("the Source tab shows the active revision's files and keeps the chosen file in the address", async () => {
  const { router } = await mount(<AppDetailPage name={APP} />, `/hub/apps/${APP}?tab=source`, sourceServer())
  await settled()
  const files = [...document.querySelectorAll<HTMLElement>('[data-testid="source-file"]')].map((file) => file.dataset.path)
  expect(files).toEqual([NOTES, BIG, LOGO, ENTRY])
  expect(testId("app-source")?.dataset.revision).toBe(ACTIVE_REVISION)
  expect(testId("source-path")?.textContent).toBe(ENTRY)
  await act(async () => document.querySelector<HTMLElement>(`[data-testid="source-file"][data-path="${LOGO}"]`)!.click())
  await settled()
  expect(router.state.location.search).toMatchObject({ tab: "source", file: LOGO })
  expect(testId("source-omitted")?.textContent).toBe(NOT_TEXT)
})

test("a revision's changes list each file it changed against the revision before it, counting only what they compared", async () => {
  await mount(<AppDetailPage name={APP} />, `/hub/apps/${APP}?tab=revisions`, sourceServer())
  const active = document.querySelector<HTMLElement>(`[data-testid="revision"][data-revision="${ACTIVE_REVISION}"]`)!
  await act(async () => testId("revision-changes-toggle", active)!.click())
  await settled()
  await settled()
  const changes = [...active.querySelectorAll<HTMLElement>('[data-testid="revision-change"]')]
  expect(changes.map((change) => [change.dataset.path, change.dataset.kind])).toEqual([[ENTRY, "changed"], [BIG, "changed"], [LOGO, "added"]])
  expect(changes[0]!.textContent).toContain(`${CHANGE_KINDS.changed}+1−1`)
  expect(changes[1]!.textContent).toContain(NO_TEXT_DIFF)
  expect(testId("revision-diff-summary", active)?.textContent).toBe(changesSummary(3, 1, 1, 2))
})

test.each([
  [`revision=${NEWER_REVISION}`, noRevision(NEWER_REVISION), SHOW_ACTIVE, ENTRY],
  [`file=${MISSING_FILE}`, noFile(MISSING_FILE, ACTIVE_REVISION), showFile(ENTRY), ENTRY],
])("an address naming what the app lacks (%s) says so and links to the default", async (search, notice, action, shown) => {
  const { router } = await mount(<AppDetailPage name={APP} />, `/hub/apps/${APP}?tab=source&${search}`, sourceServer())
  await settled()
  expect(testId("source-path")).toBeNull()
  expect(testId("source-missing")?.textContent).toBe(notice)

  await act(async () => [...document.querySelectorAll("button")].find((button) => button.textContent === action)!.click())
  await settled()

  expect(router.state.location.search).toEqual({ tab: "source" })
  expect(testId("source-path")?.textContent).toBe(shown)
})

/** Waits for the lazy editor, and answers its view. */
async function editorView(): Promise<EditorView> {
  for (let tries = 0; tries < EDITOR_TRIES && !document.querySelector(".cm-editor"); tries++) await settled()
  return EditorView.findFromDOM(document.querySelector<HTMLElement>(".cm-editor")!)!
}

test("a file shown again from another revision splits its lines by its own line breaks", async () => {
  const sources = {
    [OLDER_REVISION]: { revision: OLDER_REVISION, files: [sourceFile(ENTRY, CRLF_LINES.join("\r\n"))] },
    [ACTIVE_REVISION]: { revision: ACTIVE_REVISION, files: [sourceFile(ENTRY, LF_LINES.join("\n"))] },
  }
  const { router } = await mount(<AppDetailPage name={APP} />, `/hub/apps/${APP}?tab=source&revision=${OLDER_REVISION}`, sourceServer(sources))
  expect((await editorView()).state.doc.lines).toBe(CRLF_LINES.length)

  await act(async () => router.navigate({ to: ".", search: { tab: "source" } }))
  await settled()

  expect((await editorView()).state.doc.lines).toBe(LF_LINES.length)
})

test("lines added from the Source tab join the session the app adds to, never another chat's, and Open chat leaves the page for it", async () => {
  const { router, store } = await mount(
    <>
      <AppDetailPage name={APP} />
      <CiteSelection sessionId={SHOWN_SESSION} />
      <CiteSelection sessionId={OTHER_SESSION} />
    </>,
    `/sessions/${SHOWN_SESSION}`,
    sourceServer()
  )
  listTarget(store, SHOWN_SESSION)
  await act(async () => router.navigate({ href: `/hub/apps/${APP}?tab=source` }))
  const view = await editorView()
  await act(async () => {
    view.dispatch({ selection: { anchor: 0, head: view.state.doc.line(1).to } })
    document.getSelection()!.selectAllChildren(view.contentDOM.querySelector(".cm-line")!)
    document.dispatchEvent(new Event("selectionchange"))
    await new Promise<void>((done) => requestAnimationFrame(() => done()))
  })
  const offers = [...document.querySelectorAll<HTMLElement>("[data-cite-offer]")]
  expect(offers.map((offer) => offer.textContent)).toEqual([ADD_TO_TARGET])

  const toasts = toastsFromNow()
  await act(async () => offers[0]!.querySelector("button")!.click())

  const quoted = (session: string) => (store.getState().drafts[session]?.attachments ?? []).map((item) => item.name)
  expect(quoted(SHOWN_SESSION)).toEqual([sourceContext(APP, ACTIVE_REVISION, ENTRY, { text: NEW_SOURCE.trimEnd(), from: 1, to: 1 }).label])
  expect(quoted(OTHER_SESSION)).toEqual([])
  expect(router.state.location.pathname, "the page stays in front").toBe(`/hub/apps/${APP}`)
  const action = toasts().flatMap((entry) => ("action" in entry && entry.action && typeof entry.action === "object" && "onClick" in entry.action ? [entry.action] : []))[0]!
  expect(action.label).toBe(OPEN_CHAT)
  await act(async () => action.onClick({ currentTarget: document.createElement("button") } as unknown as ReactMouseEvent<HTMLButtonElement>))
  expect(router.state.location.pathname).toBe(`/sessions/${SHOWN_SESSION}`)
})
