import { expect, test } from "bun:test"

import { tabId, type CenterTab } from "@/center/model"
import type { SessionStatus } from "@/events/stream"
import { nodeIdSchema, SELF_NODE } from "@/lib/node"
import { emptySession } from "@/chat/reducer"
import type { LinkedNode } from "@/nodes/api"
import type { Project, ProjectSession, Worktree } from "@/projects/api"
import type { SessionMatch } from "@/sessions/api"
import {
  appSessionUsers,
  CHECKED_OUT_THIS_APP,
  CHOSEN_BEFORE,
  defaultProject,
  fileMentions,
  foundCandidates,
  MADE_THIS,
  matchingCandidates,
  MAX_FINISHED,
  MAX_SUGGESTED,
  OPEN_NOW,
  outsideFiles,
  projectChoices,
  PUBLISHED_THIS_APP,
  RAN_THIS_APP,
  SAME_PROJECT,
  SAME_WORKTREE,
  sendTo,
  sourcePlace,
  noLongerAvailable,
  targetCandidates,
  type Candidate,
  type Signals,
} from "@/sessions/send-to"
import type { Source, WorktreeFile } from "@/sessions/source"
import type { SpaceId } from "@/spaces/api"
import { candidatePlace } from "@/spaces/place"
import { TEST_PAGE } from "@/test/page"
import { CLIENT, RELEASE, TEST_SPACES } from "@/test/spaces"
import { createAppStore, MAX_SEND_TARGETS, SEND_TARGETS_KEY, type AppState, type AppStore, type TokenStorage } from "@/store"
import type { AppSessionUser } from "@/apps/api"

const ROOT = "/work/app"
const OTHER_ROOT = "/work/other"
const PATH = "src/main.rs"
const NOW = 1_800_000_000_000
const OTHER_NODE = nodeIdSchema.parse("node_38phrs88j1p40fz73ewyzqpehv")

const session = (id: string, updated: number, cwd = ROOT): ProjectSession => ({ id, title: `Session ${id}`, cwd, updated_at: updated })
const CHOSEN = session("chosen", 1)
const ROUTED = session("routed", 2)
const OLDER = session("older", 3)
const VISITED = session("visited", 4)
const ELSEWHERE = session("elsewhere", 5, OTHER_ROOT)
const APP: Project = { id: "app", root: ROOT, name: "app", worktrees: null, sessions: [CHOSEN, ROUTED, OLDER, VISITED] }
const OTHER: Project = { id: "other", root: OTHER_ROOT, name: "other", worktrees: null, sessions: [ELSEWHERE] }
const FILE: WorktreeFile = { kind: "file", node: SELF_NODE, root: ROOT, path: PATH }
const BROWSER_TAB: CenterTab = { kind: "browser", node: SELF_NODE, project: APP.id, page: "page-1" }
const BROWSER_ID = tabId(BROWSER_TAB)
const BROWSER: Source = { kind: "browser", tab: BROWSER_ID, node: SELF_NODE, project: APP.id }
const APP_SOURCE: Source = { kind: "app", app: "tracker" }
const SIGNALS: Signals = { routed: ROUTED.id, visits: { [VISITED.id]: { count: 3, last: NOW } }, linked: [], now: NOW }
const UNKNOWN_SESSION = "unknown"

function memoryStorage(): TokenStorage & { items: Map<string, string> } {
  const items = new Map<string, string>()
  return {
    items,
    getItem: (key) => items.get(key) ?? null,
    setItem: (key, value) => void items.set(key, value),
    removeItem: (key) => void items.delete(key),
  }
}

function store(projects: Project[] = [APP, OTHER], storage: TokenStorage = memoryStorage()): AppStore {
  const created = createAppStore({
    page: TEST_PAGE,
    fetch: () => new Promise<Response>(() => undefined),
    storage,
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  created.setState({ projectTree: projects })
  return created
}

const status = (id: string, state: SessionStatus["state"]): SessionStatus => ({ session: id, state, holder: "server", subagents: [], more: 0 })
const ids = (candidates: Candidate[]) => candidates.map((candidate) => candidate.id)
const groups = (candidates: Candidate[]) => Object.fromEntries(candidates.map((candidate) => [candidate.id, candidate.group]))
const reasons = (candidates: Candidate[], id: string) => candidates.find((candidate) => candidate.id === id)?.reasons
const ranked = (state: AppState, source: Source, signals: Signals) => targetCandidates(state, source, signals).candidates
const remember = (app: AppStore, source: Source, id: string, node = SELF_NODE) => app.getState().rememberTarget(source, { id, title: `Session ${id}`, node, cwd: ROOT })

test("the session chosen before leads, then the open one, then those that suit the file by visits and then change", () => {
  const app = store()
  remember(app, FILE, CHOSEN.id)

  const candidates = ranked(app.getState(), FILE, SIGNALS)

  expect(ids(candidates)).toEqual([CHOSEN.id, ROUTED.id, VISITED.id, OLDER.id, ELSEWHERE.id])
  expect(groups(candidates)).toEqual({ chosen: "suggested", routed: "suggested", visited: "suggested", older: "suggested", elsewhere: "finished" })
  expect(reasons(candidates, CHOSEN.id)).toEqual([CHOSEN_BEFORE, SAME_WORKTREE])
  expect(reasons(candidates, ROUTED.id)).toEqual([OPEN_NOW, SAME_WORKTREE])
  expect(reasons(candidates, ELSEWHERE.id)).toEqual([])
})

test("the open session ranks with the rest when the file lies outside its folder", () => {
  const candidates = ranked(store().getState(), FILE, { ...SIGNALS, routed: ELSEWHERE.id })

  expect(ids(candidates).at(-1)).toBe(ELSEWHERE.id)
  expect(reasons(candidates, ELSEWHERE.id)).toEqual([])
})

test("a source with no place puts the open session first, then the sessions it names", () => {
  const candidates = ranked(store().getState(), APP_SOURCE, { ...SIGNALS, linked: [{ id: CHOSEN.id, reason: MADE_THIS }] })

  expect(ids(candidates).slice(0, 2)).toEqual([ROUTED.id, CHOSEN.id])
  expect(reasons(candidates, ROUTED.id)).toEqual([OPEN_NOW])
  expect(reasons(candidates, CHOSEN.id)).toEqual([MADE_THIS])
  expect(groups(candidates)[VISITED.id]).toBe("finished")
})

const user = (session: ProjectSession | string, via: AppSessionUser["via"], at: number): AppSessionUser => ({ session_id: typeof session === "string" ? session : session.id, last_used_ms: at, via })
const USERS = [user(UNKNOWN_SESSION, "run", 4), user(OLDER, "publish", 3), user(CHOSEN, "checkout", 2), user(ELSEWHERE, "run", 1)]

test.each([
  ["no choice", null, [OLDER.id, CHOSEN.id, ELSEWHERE.id, ROUTED.id]],
  ["a choice", VISITED.id, [VISITED.id, OLDER.id, CHOSEN.id, ELSEWHERE.id, ROUTED.id]],
])("the sessions that used an app lead after %s, the latest first, ahead of the open one", (_, chosen, expected) => {
  const app = store()
  if (chosen !== null) remember(app, APP_SOURCE, chosen)
  app.setState({ appSessionUsers: { [APP_SOURCE.app]: USERS } })

  const candidates = ranked(app.getState(), APP_SOURCE, SIGNALS)

  expect(ids(candidates).slice(0, expected.length)).toEqual(expected)
  expect(ids(candidates)).not.toContain(UNKNOWN_SESSION)
  expect(reasons(candidates, OLDER.id)).toEqual([PUBLISHED_THIS_APP])
  expect(reasons(candidates, CHOSEN.id)).toEqual([CHECKED_OUT_THIS_APP])
  expect(reasons(candidates, ELSEWHERE.id)).toEqual([RAN_THIS_APP])
})

test("only the app that a session used ranks it first", () => {
  const app = store()
  app.setState({ appSessionUsers: { other: USERS } })

  expect(ids(ranked(app.getState(), APP_SOURCE, SIGNALS))[0]).toBe(ROUTED.id)
  expect(ids(ranked(app.getState(), FILE, SIGNALS))[0]).toBe(ROUTED.id)
})

test.each([
  ["run", RAN_THIS_APP],
  ["checkout", CHECKED_OUT_THIS_APP],
  ["publish", PUBLISHED_THIS_APP],
] as const)("a session that used an app by %s says so", (via, reason) => {
  expect(appSessionUsers([user(CHOSEN, via, NOW)])).toEqual([{ id: CHOSEN.id, reason, usedAt: NOW }])
})

test("a session left out lists nowhere, even when open or chosen before", () => {
  const app = store()
  remember(app, FILE, ROUTED.id)

  const candidates = ranked(app.getState(), FILE, { ...SIGNALS, except: ROUTED.id })

  expect(ids(candidates)).toEqual([VISITED.id, OLDER.id, CHOSEN.id, ELSEWHERE.id])
})

test("a browser tab names the sessions of its project, and keeps its choice on the tab", () => {
  const app = store()
  app.getState().openCenterTab(BROWSER_TAB)
  remember(app, BROWSER, OLDER.id)

  const candidates = ranked(app.getState(), BROWSER, { ...SIGNALS, routed: null })

  expect(app.getState().center.tabs[BROWSER_ID]).toEqual({ ...BROWSER_TAB, target: OLDER.id })
  expect(app.getState().sendTargets).toEqual({})
  expect(ids(candidates)[0]).toBe(OLDER.id)
  expect(reasons(candidates, VISITED.id)).toEqual([SAME_PROJECT])
  expect(reasons(candidates, ELSEWHERE.id)).toEqual([])
})

test("sessions that need the user or work list under their own groups, and archived ones not at all", () => {
  const app = store()
  app.setState({
    statuses: { [ELSEWHERE.id]: status(ELSEWHERE.id, { blocked: "permission" }), working: status("working", "working") },
    known: {
      working: { id: "working", cwd: OTHER_ROOT, title: "Working away", name: "Working away" },
      archived: { id: "archived", cwd: OTHER_ROOT, title: "Put away", name: "Put away", archivedAt: 1 },
    },
  } as Partial<AppState>)

  const candidates = ranked(app.getState(), FILE, SIGNALS)

  expect(groups(candidates)).toMatchObject({ elsewhere: "needs", working: "working" })
  expect(ids(candidates)).not.toContain("archived")
  expect(candidates.map((candidate) => candidate.group)).toEqual(["suggested", "suggested", "suggested", "suggested", "needs", "working"])
})

test("a candidate names the space of its session, unless that is General, whichever list holds it", () => {
  const app = store()
  app.setState({
    spaces: TEST_SPACES,
    known: { [CHOSEN.id]: { ...CHOSEN, name: CHOSEN.title, space: CLIENT } },
    projectTree: [{ ...APP, sessions: [OLDER, { ...VISITED, space: RELEASE }] }],
  })
  const found = foundCandidates([{ id: "found", title: "", cwd: ROOT, time: "", snippet: [], space: CLIENT }], false, new Set())

  const places = [...ranked(app.getState(), FILE, SIGNALS), ...found].map((candidate) => [candidate.id, candidatePlace(app.getState(), candidate)])

  expect(Object.fromEntries(places)).toMatchObject({
    [CHOSEN.id]: { space: "Client", place: APP.name }, [VISITED.id]: { space: "Release" }, [OLDER.id]: { space: null }, found: { space: "Client" },
  })
})

test("a candidate whose project moved names the space it is in now, not the one an older list or another machine showed", () => {
  const listing = (space: SpaceId) => [{ ...APP, sessions: [{ ...CHOSEN, space }] }]
  const app = store(listing(RELEASE))
  app.setState({
    spaces: TEST_SPACES,
    known: { [CHOSEN.id]: { ...CHOSEN, name: CHOSEN.title, space: CLIENT } },
    nodeListing: { kind: "listed", nodes: [LINKED_MACHINE] },
    nodeProjects: { [OTHER_NODE]: listing(CLIENT) },
  })

  const [candidate] = ranked(app.getState(), FILE, SIGNALS)

  expect(candidatePlace(app.getState(), candidate!).space).toBe("Release")
})

test("only the leading few suggest themselves, and only the latest that rest are listed", () => {
  const many = Array.from({ length: MAX_SUGGESTED + MAX_FINISHED + 2 }, (_, index) => session(`many-${index}`, index))
  const crowded = { ...APP, sessions: many }

  const candidates = ranked(store([crowded]).getState(), FILE, { ...SIGNALS, routed: null })

  expect(candidates.filter((candidate) => candidate.group === "suggested")).toHaveLength(MAX_SUGGESTED)
  expect(candidates.filter((candidate) => candidate.group === "finished")).toHaveLength(MAX_FINISHED)
})

test("a choice outlives the page, and the oldest choices go once there are too many", () => {
  const storage = memoryStorage()
  const app = store([APP], storage)
  for (let index = 0; index <= MAX_SEND_TARGETS; index++) remember(app, { kind: "other", key: `item-${index}` }, CHOSEN.id)
  remember(app, FILE, ROUTED.id)
  app.getState().rememberProject({ node: SELF_NODE, root: ROOT })

  const reloaded = store([APP], storage).getState()

  expect(Object.keys(reloaded.sendTargets)).toHaveLength(MAX_SEND_TARGETS)
  expect(reloaded.sendTargets).not.toHaveProperty("other:item-0")
  expect(Object.values(reloaded.sendTargets).at(-1)).toBe(ROUTED.id)
  expect(reloaded.targetSessions[ROUTED.id]).toEqual({ id: ROUTED.id, title: `Session ${ROUTED.id}`, node: SELF_NODE, cwd: ROOT })
  expect(reloaded.lastProject).toEqual({ node: SELF_NODE, root: ROOT })
  storage.setItem(SEND_TARGETS_KEY, "broken")
  expect(store([APP], storage).getState().sendTargets).toEqual({})
})

test("a target that cannot take the file refuses it, and one that can keeps it and becomes the choice", () => {
  const app = store()
  const candidates = ranked(app.getState(), FILE, SIGNALS)
  const outside = candidates.find((candidate) => candidate.id === ELSEWHERE.id)!
  const inside = candidates.find((candidate) => candidate.id === OLDER.id)!
  const fileBuild = fileMentions(FILE, [PATH])

  expect(sendTo(app.getState(), FILE, outside, fileBuild)).toEqual({ sent: false, refused: outsideFiles(outside.title, 1) })
  expect(sendTo(app.getState(), FILE, { ...inside, node: OTHER_NODE }, fileBuild)).toEqual({ sent: false, refused: outsideFiles(inside.title, 1) })
  expect(app.getState().drafts[ELSEWHERE.id]).toBeUndefined()
  expect(sendTo(app.getState(), FILE, inside, fileBuild)).toEqual({ sent: true, title: inside.title, label: PATH })
  expect(app.getState().drafts[OLDER.id]?.attachments.map((attachment) => attachment.name)).toEqual([PATH])
  expect(ids(ranked(app.getState(), FILE, SIGNALS))[0]).toBe(OLDER.id)
})

test("a context goes through the composer, which refuses an empty one", () => {
  const app = store()
  const target = targetCandidates(app.getState(), APP_SOURCE, SIGNALS).target!

  expect(sendTo(app.getState(), APP_SOURCE, target, () => ({ context: { label: "Run log", text: " " } }))).toEqual({ sent: false, refused: null })
  expect(sendTo(app.getState(), APP_SOURCE, target, () => ({ context: { label: "Run log", text: "Done" } }))).toEqual({ sent: true, title: target.title, label: "Run log" })
})

test("a search adds what the page did not list, older or archived, and filtering matches title and folder", () => {
  const match = (id: string): SessionMatch => ({ id, title: "", cwd: OTHER_ROOT, time: "", snippet: [] })
  const found = foundCandidates([match(OLDER.id), match("gone")], true, new Set([OLDER.id]))

  expect(found).toEqual([{ id: "gone", title: "Untitled session", node: SELF_NODE, cwd: OTHER_ROOT, group: "archived", reasons: [] }])
  const candidates = ranked(store().getState(), FILE, SIGNALS)
  expect(ids(matchingCandidates(candidates, "other session"))).toEqual([ELSEWHERE.id])
})

test("a new session starts where the source is, or in the project used last", () => {
  const app = store()

  expect(sourcePlace(app.getState(), FILE)).toEqual({ node: SELF_NODE, root: ROOT, name: APP.name })
  expect(sourcePlace(app.getState(), BROWSER)).toEqual({ node: SELF_NODE, root: ROOT, name: APP.name })
  expect(sourcePlace(app.getState(), APP_SOURCE)).toBeNull()
  const choices = projectChoices(app.getState())
  expect(defaultProject(app.getState(), choices)?.root).toBe(ROOT)
  app.getState().rememberProject({ node: SELF_NODE, root: OTHER_ROOT })
  expect(defaultProject(app.getState(), choices)?.root).toBe(OTHER_ROOT)
})

test.each([
  ["the project of the picked space, though another was used last", CLIENT, OTHER_ROOT],
  ["no project while none belongs to the picked space", RELEASE, undefined],
])("a new session starts in %s", (_, space, expected) => {
  const linked = `${OTHER_ROOT}-feature`
  const app = store([APP, { ...OTHER, spaces: [CLIENT], worktrees: [{ id: linked, root: linked, branch: null, main: false, sessions: [session("linked", 9, linked)] }] }])
  app.getState().rememberProject({ node: SELF_NODE, root: ROOT })
  app.setState({ spaces: TEST_SPACES, space })

  expect(defaultProject(app.getState(), projectChoices(app.getState()))?.root).toBe(expected)
})

const FOUND = "found"
const LINKED_MACHINE = { id: OTHER_NODE, kind: "remote", label: "Lab", online: true, revoked_at: null, instances: [], sessions: { total: 0, offline: 0 } } as unknown as LinkedNode

test("a session chosen from a search stays the target in its space though no list shows it, also once the page loads again", () => {
  const storage = memoryStorage()
  store([APP, OTHER], storage).getState().rememberTarget(APP_SOURCE, { id: FOUND, title: "Found by search", node: SELF_NODE, cwd: OTHER_ROOT, space: CLIENT })
  const app = store([APP, OTHER], storage)
  app.setState({ spaces: TEST_SPACES })

  const { candidates, target, lost } = targetCandidates(app.getState(), APP_SOURCE, SIGNALS)

  expect(target).toMatchObject({ id: FOUND, title: "Found by search", cwd: OTHER_ROOT, reasons: [CHOSEN_BEFORE] })
  expect(candidatePlace(app.getState(), target!).space).toBe("Client")
  expect(ids(candidates)[0]).toBe(FOUND)
  expect(lost).toBeNull()
})

const GONE = "gone"

test.each([
  ["archived", SELF_NODE, (app: AppStore) => app.setState({ archived: [{ id: GONE, cwd: ROOT, title: null, name: "Put away", archivedAt: 1 }] })],
  ["deleted", SELF_NODE, (app: AppStore) => app.setState({ sessions: { [GONE]: { ...emptySession(GONE, ROOT), missing: true } } })],
  ["on a machine that went offline", OTHER_NODE, (app: AppStore) => app.setState({ nodeListing: { kind: "listed", nodes: [{ ...LINKED_MACHINE, online: false }] } })],
] as const)("a chosen session that is %s is not replaced by another, and takes nothing", (_, node, lose) => {
  const app = store()
  const chosen: Candidate = { id: GONE, title: "Gone away", node, cwd: ROOT, group: "suggested", reasons: [] }
  app.getState().rememberTarget(FILE, chosen)
  lose(app)

  const { candidates, target, lost } = targetCandidates(app.getState(), FILE, SIGNALS)

  expect(target).toBeNull()
  expect(lost).toEqual({ id: GONE, title: chosen.title, node, cwd: ROOT })
  expect(ids(candidates)).toContain(ROUTED.id)
  expect(sendTo(app.getState(), FILE, chosen, fileMentions(FILE, [PATH]))).toEqual({ sent: false, refused: noLongerAvailable(chosen.title) })
})

test("without a session that suits the file, nothing is added to in one click", () => {
  const { candidates, target } = targetCandidates(store([OTHER]).getState(), FILE, { ...SIGNALS, routed: ELSEWHERE.id })

  expect(ids(candidates)).toEqual([ELSEWHERE.id])
  expect(target).toBeNull()
})

test("a session on a machine that is offline is never the default", () => {
  const app = store([])
  app.setState({ nodeListing: { kind: "listed", nodes: [{ ...LINKED_MACHINE, online: false }] }, nodeProjects: { [OTHER_NODE]: [{ ...APP, node: OTHER_NODE }] } })

  const { candidates, target } = targetCandidates(app.getState(), APP_SOURCE, { ...SIGNALS, routed: null })

  expect(candidates.length).toBeGreaterThan(0)
  expect(target).toBeNull()
})

test("a session in another worktree of the project suits a picture of the file, but not a mention of it", () => {
  const tree = (root: string, sessions: ProjectSession[], main: boolean): Worktree => ({ id: root, root, branch: null, main, sessions })
  const linked = session("linked", 9, `${ROOT}-feature`)
  const project: Project = { ...APP, sessions: [], worktrees: [tree(ROOT, [], true), tree(`${ROOT}-feature`, [linked], false)] }
  const state = store([project]).getState()

  expect(targetCandidates(state, FILE, { ...SIGNALS, routed: null }).target?.id).toBe(linked.id)
  expect(reasons(ranked(state, FILE, { ...SIGNALS, routed: null }), linked.id)).toEqual([SAME_PROJECT])
  expect(targetCandidates(state, FILE, { ...SIGNALS, routed: null, mentions: true }).target).toBeNull()
})
