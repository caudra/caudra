import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { APPS_PATH, appPath } from "@/apps/api"
import { ACTIVE_REVISION, APP, DAILY, detail, OLDER_REVISION, run, RUN_ID, summary } from "@/apps/fixture"
import { HEALTH, UNKNOWN_OUTCOME_ADVICE } from "@/apps/text"
import { createAppStore, StoreContext } from "@/store"
import { TooltipProvider } from "#web/components/ui/tooltip"
import { appRouter } from "#web/router"
import { AppDetailPage } from "./app-detail"
import { DISMISS } from "./parts"
import { AppsPage, APPS_OFF, NO_APPS } from "./apps-page"
import { triggerSwitchLabel } from "./triggers"
import { EFFECTS_UNRECORDED, RunTrace, UNKNOWN_OUTCOME } from "./runs"
import { CHANGE_KINDS } from "./revision-diff"
import { NOT_TEXT } from "./source"

const APPS_OFF_TEXT = "Apps are experimental and off on the running server."
const NOT_FOUND = 404
const CONFLICT = 409
const CONTEXT = "+ http https://wider.example.com"
const APPROVAL = "approval-1"
const NEWER_REVISION = "9a8b7c6d5e4f3a2b1c0d"
const NO_CONTENT = 204
const ENTRY = "app.ts"
const NOTES = "tests/notes.json"
const LOGO = "ui/logo.png"
const OLD_SOURCE = "export const app = {}\n"
const NEW_SOURCE = "export const app = { name: \"standup\" }\n"

function sourceFile(path: string, text: string | null) {
  return { path, bytes: text?.length ?? 4, sha256: text ?? path, text, omitted: text === null ? "binary" : null }
}

const SOURCES: Record<string, unknown> = {
  [ACTIVE_REVISION]: { revision: ACTIVE_REVISION, files: [sourceFile(ENTRY, NEW_SOURCE), sourceFile(NOTES, "[]"), sourceFile(LOGO, null)] },
  [OLDER_REVISION]: { revision: OLDER_REVISION, files: [sourceFile(ENTRY, OLD_SOURCE), sourceFile(NOTES, "[]")] },
}

/** The detail page's server with each revision's source. */
function sourceServer(path: string, method: string): Response | undefined {
  const revision = Object.keys(SOURCES).find((known) => path === `${appPath(APP)}/revisions/${known}/source`)
  return revision ? Response.json(SOURCES[revision]) : detailServer()(path, method)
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

test("says apps are off while the server runs none", async () => {
  await mount(<AppsPage />, "/hub/apps", (path) => (path === APPS_PATH ? new Response(APPS_OFF_TEXT, { status: NOT_FOUND }) : undefined))
  expect(testId("apps-off")?.textContent).toBe(APPS_OFF)
})

test("with no apps, says how to get one", async () => {
  await mount(<AppsPage />, "/hub/apps", listing([]))
  expect(testId("apps-empty")?.textContent).toContain(NO_APPS)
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
  const { router } = await mount(<AppDetailPage name={APP} />, `/hub/apps/${APP}?tab=source`, sourceServer)
  await settled()
  const files = [...document.querySelectorAll<HTMLElement>('[data-testid="source-file"]')].map((file) => file.dataset.path)
  expect(files).toEqual([NOTES, LOGO, ENTRY])
  expect(testId("app-source")?.dataset.revision).toBe(ACTIVE_REVISION)
  expect(testId("source-path")?.textContent).toBe(ENTRY)
  await act(async () => document.querySelector<HTMLElement>(`[data-testid="source-file"][data-path="${LOGO}"]`)!.click())
  await settled()
  expect(router.state.location.search).toMatchObject({ tab: "source", file: LOGO })
  expect(testId("source-omitted")?.textContent).toBe(NOT_TEXT)
})

test("a revision's changes list each file it changed against the revision before it", async () => {
  await mount(<AppDetailPage name={APP} />, `/hub/apps/${APP}?tab=revisions`, sourceServer)
  const active = document.querySelector<HTMLElement>(`[data-testid="revision"][data-revision="${ACTIVE_REVISION}"]`)!
  await act(async () => testId("revision-changes-toggle", active)!.click())
  await settled()
  await settled()
  const changes = [...active.querySelectorAll<HTMLElement>('[data-testid="revision-change"]')].map((change) => [change.dataset.path, change.dataset.kind])
  expect(changes).toEqual([[ENTRY, "changed"], [LOGO, "added"]])
  expect(testId("revision-change", active)?.textContent).toContain(`${CHANGE_KINDS.changed}+1−1`)
  expect(testId("revision-diff-summary", active)?.textContent).toBe("2 files changed (+1 −1)")
})
