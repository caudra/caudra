import { expect, mock, test } from "bun:test"

import type { ChatPlacement } from "@/center/model"
import { textAttachment, type Draft } from "@/composer/draft"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import type { LinkedNode } from "@/nodes/api"
import { MODE_PLAN, type StartMode } from "@/acp/wire"
import { preparePlace, START_FAILED, startModels, startModes, startSession, UncertainCreation } from "@/sessions/start"
import { createAppStore, OFFLINE, type AppState } from "@/store"

const STARTED = "s-started"
const EARLIER = "s-earlier"
const SECOND = "s-second"
const CWD = "/work/app"
const OTHER_CWD = "/work/docs"
const MODEL = "scripted/scripted"
const PROMPT = "Fix the failing build"
const OTHER_PROMPT = "Update the docs"
const REFUSED = "The directory is outside the shared roots"
const CATALOG = { defaultModel: MODEL, models: [] }
const REMOTE: LinkedNode = {
  id: testNodeId("r"), label: "Machine", kind: "remote", online: false,
  instances: [], sessions: { total: 0, offline: 0 }, scopes: [],
  created_at: null, last_seen: null, revoked_at: null,
}

/** A store whose `newSession` leaves `outcome` in the state and answers the session it makes active. */
function storeAnswering(outcome: Partial<AppState>) {
  const store = createAppStore({
    fetch: () => new Promise(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: queueMicrotask,
    newPromptId: () => "prompt",
    setTimeout: () => () => undefined,
    page: { protocol: "https:", host: "caudra.test", assign: () => undefined },
  })
  const newSession = mock(async (_cwd: string, _model?: string, _node?: NodeId, _placement?: ChatPlacement, _mode?: StartMode) => {
    store.setState(outcome)
    return outcome.activeSessionId ?? null
  })
  const submitDraft = mock((_session: string, _draft: Draft, _delivery: string) => true)
  const setDraft = mock((_session: string, _draft: Draft) => undefined)
  store.setState({ nodeListing: { kind: "listed", nodes: [REMOTE] }, activeSessionId: EARLIER, newSession, submitDraft, setDraft })
  return { store, newSession, submitDraft, setDraft }
}

test("a session starts on the model and in the mode chosen, sends the first prompt, and answers its id", async () => {
  const { store, newSession, submitDraft } = storeAnswering({ activeSessionId: STARTED })

  expect(await startSession(store, { node: SELF_NODE, cwd: CWD }, { model: MODEL, mode: MODE_PLAN, placement: "route", text: ` ${PROMPT}\n` })).toBe(STARTED)

  expect(newSession.mock.calls).toEqual([[CWD, MODEL, SELF_NODE, "route", MODE_PLAN]])
  expect(submitDraft.mock.calls).toEqual([[STARTED, { text: PROMPT, attachments: [] }, "queue"]])
})

test("a session that finishes opening after leaving keeps the message unsent", async () => {
  const { store, submitDraft, setDraft } = storeAnswering({ activeSessionId: STARTED })
  const reading = startSession(store, { node: SELF_NODE, cwd: CWD }, { text: PROMPT, proceed: () => false })
  expect(await reading).toBe(STARTED)
  expect(submitDraft).not.toHaveBeenCalled()
  expect(setDraft).toHaveBeenCalledWith(STARTED, { text: PROMPT, attachments: [] })
})

test("a fresh checkout uses the selected node and never starts a session by itself", async () => {
  const { store, newSession } = storeAnswering({})
  const source = { root: CWD, id: "linked", branch: "feature", main: false, sessions: [] }
  const project = { root: "/main", id: "repo", name: "app", sessions: [], worktrees: [source] }
  const node = REMOTE.id
  const available = { ...REMOTE, online: true, instances: [{ instance: "i-node", process_kind: "headless" as const, pid: 1, app_version: "0.3.0", linked_at: 1,
    policy: { revision: 1, paused: false, allow_new_sessions: true, max_permission_mode: "auto" as const, services: [], roots: [CWD] } }] }
  const freshWorktree = mock<AppState["freshWorktree"]>(async () => ({ ...source, id: "fresh", root: OTHER_CWD }))
  store.setState({ connection: "online", nodeListing: { kind: "listed", nodes: [available] }, projectTree: [project], freshWorktree })
  const request = { source: source.id, project: project.id, expected_branch: source.branch }
  const place = { node, cwd: `${CWD}/src` }
  await expect(preparePlace(store, place, request)).rejects.toThrow("checkout changed")
  expect(freshWorktree).not.toHaveBeenCalled()
  store.setState({ nodeProjects: { [node]: [project] } })
  expect(await preparePlace(store, place, request)).toEqual({ node, cwd: OTHER_CWD })
  expect(freshWorktree.mock.calls).toEqual([[node, request]])
  expect(newSession).not.toHaveBeenCalled()
  freshWorktree.mockRejectedValueOnce(new TypeError("Network error"))
  await expect(preparePlace(store, place, request)).rejects.toBeInstanceOf(UncertainCreation)
})

test("a first prompt that is not sent waits in the chat's composer", async () => {
  const { store, submitDraft, setDraft } = storeAnswering({ activeSessionId: STARTED })

  await startSession(store, { node: SELF_NODE, cwd: CWD }, { text: PROMPT, sends: false })

  expect(submitDraft).not.toHaveBeenCalled()
  expect(setDraft.mock.calls).toEqual([[STARTED, { text: PROMPT, attachments: [] }]])
})

test("files alone wait in the chat's composer with no text", async () => {
  const { store, setDraft } = storeAnswering({ activeSessionId: STARTED })
  const file = textAttachment(PROMPT)

  await startSession(store, { node: SELF_NODE, cwd: CWD }, { attachments: [file], sends: false })

  expect(setDraft.mock.calls).toEqual([[STARTED, { text: "", attachments: [file] }]])
})

test("a machine that starts no session now refuses before anything is asked", async () => {
  const { store, newSession } = storeAnswering({ activeSessionId: STARTED })

  await expect(startSession(store, { node: REMOTE.id, cwd: CWD })).rejects.toThrow(OFFLINE)
  expect(newSession).not.toHaveBeenCalled()
})

test.each<[string, Partial<AppState>, string]>([
  ["what the server refused", { chatError: REFUSED }, REFUSED],
  ["that no session started", {}, START_FAILED],
])("a start that fails says %s", async (_, outcome, message) => {
  const { store, submitDraft } = storeAnswering(outcome)

  await expect(startSession(store, { node: SELF_NODE, cwd: CWD }, { text: PROMPT })).rejects.toThrow(message)
  expect(submitDraft).not.toHaveBeenCalled()
})

test.each<[string, string[], typeof CATALOG | null]>([
  ["a server that takes a model at start offers its models", ["session/new/model"], CATALOG],
  ["an older server offers none", [], null],
])("%s", (_, serverFeatures, expected) => {
  const { store } = storeAnswering({})
  store.setState({ serverFeatures, modelCatalog: CATALOG })

  expect(startModels(store.getState(), SELF_NODE)).toEqual(expected)
})

test.each<[string, string[], boolean]>([
  ["a server that takes a mode at start offers a choice", ["session/new/mode"], true],
  ["an older server offers none", [], false],
])("%s", (_, serverFeatures, expected) => {
  const { store } = storeAnswering({})
  store.setState({ serverFeatures })

  expect(startModes(store.getState(), SELF_NODE)).toBe(expected)
})

test("overlapping starts each put their prompt in the session they started, whichever shows last", async () => {
  const { store, newSession, setDraft } = storeAnswering({})
  const started: Record<string, string> = { [CWD]: STARTED, [OTHER_CWD]: SECOND }
  const finish: Array<() => void> = []
  newSession.mockImplementation((cwd) => new Promise((resolve) => finish.push(() => {
    store.setState({ activeSessionId: started[cwd]! })
    resolve(started[cwd]!)
  })))

  const first = startSession(store, { node: SELF_NODE, cwd: CWD }, { text: PROMPT, sends: false })
  const second = startSession(store, { node: SELF_NODE, cwd: OTHER_CWD }, { text: OTHER_PROMPT, sends: false })
  await Promise.resolve()
  finish[1]!()
  finish[0]!()

  expect([await first, await second]).toEqual([STARTED, SECOND])
  expect(setDraft.mock.calls).toEqual([[SECOND, { text: OTHER_PROMPT, attachments: [] }], [STARTED, { text: PROMPT, attachments: [] }]])
})
