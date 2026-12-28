import { afterEach, expect, mock, spyOn, test } from "bun:test"
import { act, type ReactNode } from "react"

import { TimelineItem } from "#web/chat/timeline-row"
import { AppSidebar } from "#web/components/app-sidebar"
import { ShellContext, type Shell } from "#web/components/shell"
import { SidebarProvider } from "#web/components/ui/sidebar"
import Home from "#web/home/home"
import { RailCard } from "#web/sessions/rail-card"
import { SessionPickerBody } from "#web/sessions/send-to-session"
import SessionStarter from "#web/sessions/session-starter"
import { useSendTo } from "#web/sessions/use-send-to"
import { SecretsPage } from "#web/spaces/secrets-page"
import { cutAfter, flush, htmlWith, mount, pickFromMenu, testId, testIds, unmount } from "#web/test/spaces"
import { CreateWebhook } from "#web/webhooks/webhooks-panel"
import { HOME_TAB } from "@/center/model"
import { emptySession, reduce } from "@/chat/reducer"
import { deriveRows } from "@/chat/timeline"
import { fixedTranscript, TranscriptContext } from "@/chat/transcript"
import { ENV_READ_OPERATION, ENV_WRITE_OPERATION, envPath, type EnvReply } from "@/env/api"
import { SELF_NODE } from "@/lib/node"
import type { Project } from "@/projects/api"
import type { ListedSession } from "@/sessions/api"
import { capabilitiesPath } from "@/settings/api"
import type { SpaceId, SpacesView } from "@/spaces/api"
import type { AppStore } from "@/store"
import { CLIENT, ONLY_GENERAL, spacesHub, TEST_SPACES, testItem, testStatus } from "@/test/spaces"

const APP = "/work/app"
const APP_ID = "prj_app"
const WAITING = "s-waiting"
const WORKING = "s-working"
const DONE = "s-done"
const REVISION = "7"
const SAVED = "DEPLOY_TOKEN"
const EXPIRES_AT = Date.UTC(2100, 0, 1)

/** Without `space_secrets`, as the server answers while no other space has a secret. */
const ENV: Omit<EnvReply, "space_secrets"> = {
  revision: REVISION, set: [], pass: [], host: [], remembered: [{ name: SAVED }], lent: [],
  session_secrets: [{ name: "PREVIEW_TOKEN", session_id: WORKING, title: "Ship it", expires_at_ms: EXPIRES_AT, expired: false }],
}
const ANSWERS: Record<string, unknown> = {
  [capabilitiesPath(SELF_NODE)]: { version: 1, operations: [ENV_READ_OPERATION, ENV_WRITE_OPERATION] },
  [envPath(SELF_NODE)]: ENV,
}

const row = (id: string, name: string) => ({ id, cwd: APP, title: name, name }) satisfies ListedSession
const ROWS = [row(WAITING, "Pick a region"), row(WORKING, "Ship it"), row(DONE, "Fix the build")]
const projectIn = (space?: SpaceId): Project => ({
  id: "app", root: APP, name: "App", sessions: [], ...(space && { spaces: [space], project_id: APP_ID }),
  worktrees: [{ id: "app", root: APP, branch: "main", main: true, sessions: ROWS.map(({ id, title, cwd }, index) => ({ id, title, cwd, updated_at: index, ...(space && { space }) })) }],
})

afterEach(() => {
  unmount()
  mock.restore()
  localStorage.clear()
})

/** Three sessions of a project, one of which waits and one works, in `space` where one is named. */
const listed = (space?: SpaceId): Partial<ReturnType<AppStore["getState"]>> => ({
  connection: "online",
  chatConnection: "open",
  listed: ROWS.map((session) => ({ ...session, ...(space && { space }) })),
  known: Object.fromEntries(ROWS.map((session) => [session.id, { ...session, ...(space && { space }) }])),
  statuses: { [WAITING]: testStatus(WAITING, { blocked: "question" }, space), [WORKING]: testStatus(WORKING, "working", space) },
  workingOrder: [WORKING],
  projectTree: [projectIn(space)],
  recentFiles: [{ node: SELF_NODE, worktree: "app", path: "docs/plan.md", at: 1 }],
})

/** A chat whose call and turn both failed. */
const FAILED = reduce(emptySession(DONE, APP), [
  { type: "prompt-sent", promptId: "p1", text: "Fix the build" },
  { type: "turn-started", promptId: "p1" },
  { type: "update", update: { sessionUpdate: "tool_call", toolCallId: "c1", title: "cargo build", status: "failed", _meta: { caudra: { toolName: "shell", output: { Plain: { text: "no such file" } } } } } },
  { type: "turn-ended", promptId: "p1", stopReason: null, error: "The provider closed the stream" },
])
const CHAT = <TranscriptContext value={fixedTranscript(FAILED)}>{deriveRows(null, FAILED).rows.map((row) => <TimelineItem key={row.key} row={row} />)}</TranscriptContext>
const SIDEBAR = <SidebarProvider open><ShellContext.Provider value={{} as Shell}><AppSidebar collapsible="none" /></ShellContext.Provider></SidebarProvider>
const Picker = () => <SessionPickerBody sendTo={useSendTo({ kind: "app", app: "tracker" })} pick={() => undefined} start={() => undefined} />
const press = (id: string) => act(async () => testId(id)!.click())

async function open(screen: ReactNode, space?: SpaceId) {
  spyOn(globalThis, "fetch").mockImplementation((() => new Promise(() => undefined)) as unknown as typeof globalThis.fetch)
  const items = [testItem("secret", SAVED, SAVED), testItem("project", APP_ID, "App", { ...(space && { home: space }) })]
  const { store } = await mount(spacesHub({ answers: ANSWERS, items: { revision: 1, items }, write: () => Response.json({ revision: REVISION }) }), screen)
  await act(async () => {
    store.setState(listed(space))
    await store.getState().refreshSpaceItems()
  })
  await flush()
  return store
}

test.each<[string, ReactNode, string, (() => Promise<unknown>) | null]>([
  ["The session list", SIDEBAR, "session-row", null],
  ["The list of projects", SIDEBAR, "scope-projects", () => press("scope-switcher")],
  ["Home", <Home id={HOME_TAB} shown />, "home-working", null],
  ["The starter of a chat", <SessionStarter placement={{ group: "main" }} complete={() => undefined} />, "place-chip", null],
  ["The page of the secrets", <SecretsPage />, "env-secret-scope", null],
  ["The form of a token", <CreateWebhook />, "webhook-form", () => press("new-webhook")],
  ["A chat", CHAT, "notice", null],
])("%s has the same HTML while General is the only space as while there are none", async (_, screen, shows, prepare) => {
  const store = await open(screen)
  await prepare?.()

  const without = await htmlWith(store, null)

  expect(testId(shows)).not.toBeNull()
  const undivided = await htmlWith(store, ONLY_GENERAL)
  // What the user spent shows as soon as the spaces are read, and names none.
  expect(undivided.replace(testId("page-spend")?.outerHTML ?? "", "")).toBe(without)
})

test.each<[string, ReactNode, string, string, number, (() => Promise<unknown>) | null]>([
  ["The session list", SIDEBAR, "session-place", "Client · App", 1, null],
  ["What needs the user and what works", SIDEBAR, "session-space", "Client", 2, null],
  ["The switcher", SIDEBAR, "space-choice", "Client", 1, () => press("space-switcher")],
  ["The list of projects", SIDEBAR, "project-space", "Client", 1, () => press("scope-switcher")],
  ["Home", <Home id={HOME_TAB} shown />, "home-session", "Client · App", ROWS.length, null],
  ["The starter of a chat", <SessionStarter placement={{ group: "main" }} complete={() => undefined} />, "starter-space", "Client", 1, null],
  ["The page of the secrets", <SecretsPage />, "item-place", "General", 1, null],
])("%s names spaces once there is one besides General", async (_, screen, element, words, count, prepare) => {
  const store = await open(screen, CLIENT)
  await prepare?.()
  const named = async (spaces: SpacesView | null) => {
    await htmlWith(store, spaces)
    return testIds(element).filter(({ textContent }) => textContent!.includes(words)).length
  }

  expect(await named(null)).toBe(0)
  expect(await named(TEST_SPACES)).toBe(count)
})

test.each<[string, ReactNode, number]>([
  ["The session list", SIDEBAR, 1],
  ["The card of a session", <RailCard session={ROWS[0]!} pill={null} onReveal={() => undefined} />, 1],
  ["Home", <Home id={HOME_TAB} shown />, ROWS.length],
  ["The picker of a session", <Picker />, ROWS.length],
])("%s cuts a long space name apart from the folder", async (_, screen, count) => {
  await open(screen, CLIENT)

  expect(cutAfter("Client")).toEqual(Array(count).fill("App · main"))
})

test("a session's secret moves to the sessions of its space, and the page says to which", async () => {
  await open(<SecretsPage />, CLIENT)

  await pickFromMenu(testIds("env-secret-menu")[1]!, "Move to all sessions in Client")

  expect(document.body.textContent).toContain("PREVIEW_TOKEN now reaches every session in Client.")
})
