import { afterEach, expect, mock, spyOn, test } from "bun:test"
import { act, type ReactNode } from "react"

import { TimelineItem } from "#web/chat/timeline-row"
import { AppSidebar } from "#web/components/app-sidebar"
import { ShellContext, type Shell } from "#web/components/shell"
import { SidebarProvider } from "#web/components/ui/sidebar"
import { NodeEnvPage } from "#web/env/node-env-page"
import Home from "#web/home/home"
import SessionStarter from "#web/sessions/session-starter"
import { SettingsPage } from "#web/settings/settings-page"
import { flush, mount, pickFromMenu, testId, testIds, unmount } from "#web/test/spaces"
import { HOME_TAB } from "@/center/model"
import { emptySession, reduce } from "@/chat/reducer"
import { deriveRows } from "@/chat/timeline"
import { fixedTranscript, TranscriptContext } from "@/chat/transcript"
import { ENV_READ_OPERATION, ENV_WRITE_OPERATION, envPath, type EnvReply } from "@/env/api"
import type { SessionStatus } from "@/events/stream"
import { SELF_NODE } from "@/lib/node"
import type { Project } from "@/projects/api"
import type { ListedSession } from "@/sessions/api"
import { capabilitiesPath, READ_OPERATION, schemaPath, settingsPath, WRITE_OPERATION, type SettingsReply, type SettingsSchema } from "@/settings/api"
import type { SpaceId, SpacesView } from "@/spaces/api"
import type { AppStore } from "@/store"
import { CLIENT, spacesHub, TEST_SPACES } from "@/test/spaces"

const APP = "/work/app"
const WAITING = "s-waiting"
const WORKING = "s-working"
const DONE = "s-done"
const REVISION = "7"
const EXPIRES_AT = Date.UTC(2100, 0, 1)
const ONLY_GENERAL: SpacesView = { ...TEST_SPACES, used: false, spaces: TEST_SPACES.spaces.slice(0, 2) }

/** Without `space_secrets`, as the server answers while no other space has a secret. */
const ENV: Omit<EnvReply, "space_secrets"> = {
  revision: REVISION, set: [], pass: [], host: [], remembered: [{ name: "DEPLOY_TOKEN" }], lent: [],
  session_secrets: [{ name: "PREVIEW_TOKEN", session_id: WORKING, title: "Ship it", expires_at_ms: EXPIRES_AT, expired: false }],
}
const THEME = "ui.theme"
const SCHEMA: SettingsSchema = {
  version: 1,
  sections: [{ id: "ui", title: "Interface", tables: [{ path: ["ui"], docs: "", fields: [{
    key: THEME, name: "theme", kind: "text", default: "dark", default_text: null, min: null, max: null, choices: [], env: null, env_overrides: true, description: "The colours.", secret: false, scope: "both", applies: "now",
  }] }] }],
}
const SETTINGS: SettingsReply = {
  revision: REVISION, project: null,
  settings: { [THEME]: { stored: null, effective: { state: "value", value: "dark" }, source: "default", locked_by: null, revision: REVISION, applies: "now", env_invalid: false } },
}
const ANSWERS: Record<string, unknown> = {
  [capabilitiesPath(SELF_NODE)]: { version: 1, operations: [ENV_READ_OPERATION, ENV_WRITE_OPERATION, READ_OPERATION, WRITE_OPERATION] },
  [envPath(SELF_NODE)]: ENV,
  [`${envPath(SELF_NODE)}/secrets/move`]: { revision: REVISION },
  [schemaPath(SELF_NODE)]: SCHEMA,
  [settingsPath(SELF_NODE)]: SETTINGS,
}

const row = (id: string, name: string) => ({ id, cwd: APP, title: name, name }) satisfies ListedSession
const ROWS = [row(WAITING, "Pick a region"), row(WORKING, "Ship it"), row(DONE, "Fix the build")]
const status = (session: string, state: SessionStatus["state"], space?: SpaceId): SessionStatus => ({ session, state, holder: "server", subagents: [], more: 0, ...(space && { space }) })
const PROJECT: Project = {
  id: "app", root: APP, name: "App", sessions: [],
  worktrees: [{ id: "app", root: APP, branch: "main", main: true, sessions: ROWS.map(({ id, title, cwd }, index) => ({ id, title, cwd, updated_at: index })) }],
}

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
  statuses: { [WAITING]: status(WAITING, { blocked: "question" }, space), [WORKING]: status(WORKING, "working", space) },
  workingOrder: [WORKING],
  projectTree: [{ ...PROJECT, ...(space && { spaces: [space] }) }],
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
const press = (id: string) => act(async () => testId(id)!.click())

async function open(screen: ReactNode, space?: SpaceId) {
  spyOn(globalThis, "fetch").mockImplementation((() => new Promise(() => undefined)) as unknown as typeof globalThis.fetch)
  const spaces = spacesHub()
  const hub = { ...spaces, fetch: async (path: string, init?: RequestInit) => (path in ANSWERS ? Response.json(ANSWERS[path]) : spaces.fetch(path, init)) }
  const { store } = await mount(hub, screen)
  await act(async () => store.setState(listed(space)))
  await flush()
  return store
}

async function htmlWith(store: AppStore, spaces: SpacesView | null) {
  await act(async () => store.setState({ spaces }))
  await flush()
  return document.body.innerHTML
}

test.each<[string, ReactNode, string, (() => Promise<unknown>)?]>([
  ["The session list", SIDEBAR, "session-row"],
  ["The switcher", SIDEBAR, "scope-projects", () => press("scope-switcher")],
  ["Home", <Home id={HOME_TAB} shown />, "home-working"],
  ["The starter of a chat", <SessionStarter placement={{ group: "main" }} complete={() => undefined} />, "place-chip"],
  ["The environment", <NodeEnvPage node={SELF_NODE} />, "env-secret-scope"],
  ["The settings", <SettingsPage node={SELF_NODE} section="ui" instances={[]} />, "node-settings"],
  ["A chat", CHAT, "notice"],
])("%s has the same HTML while General is the only space as while there are none", async (_, screen, shows, prepare) => {
  const store = await open(screen)
  await prepare?.()

  const without = await htmlWith(store, null)

  expect(testId(shows)).not.toBeNull()
  expect(await htmlWith(store, ONLY_GENERAL)).toBe(without)
})

test.each<[string, ReactNode, string, string, number, (() => Promise<unknown>)?]>([
  ["The session list", SIDEBAR, "session-place", "Client · App", ROWS.length],
  ["The switcher", SIDEBAR, "switcher-space", "Client", 1, () => press("scope-switcher")],
  ["Home", <Home id={HOME_TAB} shown />, "home-session", "Client · App", ROWS.length],
  ["The starter of a chat", <SessionStarter placement={{ group: "main" }} complete={() => undefined} />, "place-chip", "Client · App", 1],
  ["The environment", <NodeEnvPage node={SELF_NODE} />, "env-secret-scope", "All sessions in General", 1],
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

test("a session's secret moves to the sessions of its space, and the page says to which", async () => {
  await open(<NodeEnvPage node={SELF_NODE} />, CLIENT)

  await pickFromMenu(testIds("env-secret-menu")[1]!, "Move to all sessions in Client")

  expect(document.body.textContent).toContain("PREVIEW_TOKEN now reaches every session in Client.")
})
