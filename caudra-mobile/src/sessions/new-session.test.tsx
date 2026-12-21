import { beforeEach, expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react-native"
import { router } from "expo-router"

import { MODE_BUILD, MODE_PLAN } from "@/acp/wire"
import { EMPTY_DRAFT } from "@/composer/draft"
import { pasteLabel } from "@/composer/pastes"
import { Refused } from "@/lib/api"
import { SELF_NODE } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import type { LinkedNode } from "@/nodes/api"
import { NO_PROJECTS, type Project, type Worktree } from "@/projects/api"
import { MADE_BY } from "@/projects/forest"
import { ATTENTION_LABELS } from "@/sessions/organization"
import { DEFAULT_MODE_NOTE, START_MODE_FEATURE } from "@/sessions/start"
import { NO_NEW_SESSIONS, StoreContext, type AppState } from "@/store"
import { workbenchClient } from "@/workbench/client"
import { queueHref } from "~/navigation/routes"
import { NewSession, OPEN_CHAT, START, type NewSessionStart } from "~/sessions/new-session"
import { quietStore } from "~/test/quiet-store"

const STARTED = "s-started"
const MODEL = "scripted/fast"
const REFUSED = "The directory is outside the shared roots"
const MAIN: Worktree = { id: "main", root: "/work/app", branch: "main", main: true, sessions: [] }
const FEATURE: Worktree = { id: "feature", root: "/work/app-feature", branch: "feature", main: false, sessions: [] }
const APP: Project = { id: "app", root: MAIN.root, name: "app", worktrees: [MAIN, FEATURE], sessions: [] }
const DOCS: Project = { id: "docs-id", root: "/work/docs", name: "docs", worktrees: [], sessions: [] }
const PROMPT = "Summarize the open issues"
const PASTE = { id: 1, text: "first issue\nsecond issue\nthird issue" }
const PASTE_LABEL = pasteLabel(PASTE)
const CATALOG = {
  defaultModel: "scripted/slow",
  models: [
    { id: "scripted/slow", name: "Slow", provider: "scripted", contextWindow: 1000, efforts: [], fast: false },
    { id: MODEL, name: "Fast", provider: "scripted", contextWindow: 1000, efforts: [], fast: true },
  ],
}
const CLOSED: LinkedNode = {
  id: testNodeId("r"), label: "Laptop", kind: "remote", online: true,
  instances: [{
    instance: "first", process_kind: "tui", pid: 1, app_version: "0.2.0", linked_at: 0,
    policy: { revision: 1, paused: false, allow_new_sessions: false, roots: [], max_permission_mode: "ask", services: [] },
  }],
  sessions: { total: 0, offline: 0 }, scopes: [], created_at: null, last_seen: null, revoked_at: null,
}

const mockLeave = jest.fn()
jest.mock("expo-router", () => ({ router: { push: jest.fn() }, useFocusEffect: () => undefined }))
jest.mock("~/navigation/leave-screen", () => ({ useLeaveScreen: () => mockLeave }))
jest.mock("react-native-safe-area-context", () => ({ useSafeAreaInsets: () => ({ top: 0, bottom: 0, left: 0, right: 0 }) }))
jest.mock("~/servers/use-server-name", () => ({ useServerName: () => "Studio" }))

beforeEach(() => {
  mockLeave.mockReset()
})

async function renderNewSession(state: Partial<AppState>, outcome: Partial<AppState> = { activeSessionId: STARTED }, start?: NewSessionStart) {
  const store = quietStore()
  const newSession = jest.fn<AppState["newSession"]>(async () => {
    store.setState(outcome)
    return outcome.activeSessionId ?? null
  })
  const idle = async () => undefined
  store.setState({
    connection: "online",
    nodeListing: { kind: "listed", nodes: [] },
    projectTree: [APP],
    serverFeatures: ["session/new/model"],
    modelCatalog: CATALOG,
    refreshNodes: idle,
    refreshProjects: idle,
    refreshModels: idle,
    newSession,
    ...state,
  })
  await render(
    <StoreContext value={store}>
      <NewSession start={start} />
    </StoreContext>
  )
  return { newSession, store }
}

test("starting from Workspace keeps the selected checkout and refuses a missing one", async () => {
  const { store } = await renderNewSession({}, undefined, { draft: EMPTY_DRAFT, projectId: APP.id, checkout: FEATURE.id })
  await fireEvent.press(screen.getByTestId("pick-worktree"))
  expect(screen.getByTestId("worktree-feature")).toBeChecked()
  await act(() => store.setState({ projectTree: [{ ...APP, worktrees: [MAIN] }] }))
  expect(screen.getByTestId("checkout-gone")).toBeTruthy()
  expect(screen.getByTestId("start-session")).toBeDisabled()
  await fireEvent.press(screen.getByTestId(`worktree-${MAIN.id}`))
  expect(screen.getByTestId("start-session")).toBeEnabled()
})

test("a missing Workspace project never starts in a different project with the same name as its ID", async () => {
  await renderNewSession({ projectTree: [{ ...DOCS, name: APP.id }] }, undefined, { draft: EMPTY_DRAFT, projectId: APP.id })
  expect(screen.getByTestId("project-gone")).toBeTruthy()
  expect(screen.getByTestId("start-session")).toBeDisabled()
})

test("a missing linked project waits for a new choice, even with another project available", async () => {
  await renderNewSession({}, undefined, { draft: { text: PROMPT, attachments: [] }, project: DOCS.name })
  expect(screen.getByTestId("project-gone")).toBeOnTheScreen()
  expect(screen.getByTestId("start-session")).toBeDisabled()
  await fireEvent.press(screen.getByTestId("pick-project"))
  await fireEvent.press(screen.getByTestId(`place-${APP.id}`))
  expect(screen.getByTestId("start-session")).toBeEnabled()
  expect(screen.getByTestId("start-session")).toHaveTextContent(OPEN_CHAT)
})

test("a missing remote never starts on the local machine without a new choice", async () => {
  await renderNewSession({}, undefined, { draft: EMPTY_DRAFT, node: CLOSED.id, projectId: APP.id, checkout: FEATURE.id })
  expect(screen.getByTestId("new-session-refusal")).toBeTruthy()
  expect(screen.getByTestId("start-session")).toBeDisabled()
  await fireEvent.press(screen.getByTestId("pick-machine"))
  await fireEvent.press(screen.getByTestId("machine-self"))
  expect(screen.getByTestId("start-session")).toBeEnabled()
})

test("starting runs the session in the chosen worktree on the chosen model, then leaves for its chat", async () => {
  const { newSession } = await renderNewSession({})

  await fireEvent.press(screen.getByTestId("pick-worktree"))
  expect(screen.getByTestId("worktree-main")).toBeChecked()
  await fireEvent.press(screen.getByTestId("worktree-feature"))
  await fireEvent.press(screen.getByTestId("pick-model"))
  expect(screen.getByTestId("model-default")).toBeChecked()
  await fireEvent.press(screen.getByTestId(`model-${MODEL}`))
  expect(screen.queryByTestId("model-sheet")).toBeNull()
  await fireEvent.press(screen.getByTestId("start-session"))

  expect(newSession).toHaveBeenCalledWith(FEATURE.root, MODEL, SELF_NODE, "route", undefined)
  expect(mockLeave).toHaveBeenCalled()
})

test("the mode chip offers the checkout's default, and the mode chosen there is the one the session starts in", async () => {
  const sessionDefaults = jest.fn<AppState["sessionDefaults"]>(async () => ({ mode: MODE_PLAN }))
  const { newSession } = await renderNewSession({ serverFeatures: [START_MODE_FEATURE], sessionDefaults })

  expect(sessionDefaults).toHaveBeenCalledWith(MAIN.root, { node: SELF_NODE })
  await fireEvent.press(screen.getByTestId("pick-mode"))
  expect(screen.getByTestId(`mode-${MODE_PLAN}`)).toBeChecked()
  expect(screen.getByTestId(`mode-${MODE_PLAN}`)).toHaveTextContent(DEFAULT_MODE_NOTE, { exact: false })
  await fireEvent.press(screen.getByTestId(`mode-${MODE_BUILD}`))
  await fireEvent.press(screen.getByTestId("start-session"))

  expect(newSession).toHaveBeenCalledWith(MAIN.root, undefined, SELF_NODE, "route", MODE_BUILD)
})

test.each([
  { name: "plain", draft: { text: PROMPT, attachments: [] }, expanded: PROMPT },
  { name: "with a chip", draft: { text: `${PROMPT} ${PASTE_LABEL}`, attachments: [], pastes: [PASTE] }, expanded: `${PROMPT} ${PASTE.text}` },
])("a carried $name prompt shows expanded, then waits unsent in the new chat's composer", async ({ draft, expanded }) => {
  const { store } = await renderNewSession({}, undefined, { draft })
  const submitDraft = jest.spyOn(store.getState(), "submitDraft")

  expect(screen.getByTestId("new-session-draft")).toHaveDisplayValue(expanded)
  expect(screen.getByTestId("start-session")).toHaveTextContent(OPEN_CHAT)
  await fireEvent.press(screen.getByTestId("start-session"))

  expect(store.getState().drafts[STARTED]).toEqual({ text: expanded, attachments: [] })
  expect(submitDraft).not.toHaveBeenCalled()
  expect(mockLeave).toHaveBeenCalled()
})

test("a link's project is offered first", async () => {
  await renderNewSession({ projectTree: [APP, DOCS] }, undefined, { draft: EMPTY_DRAFT, project: DOCS.name })

  await fireEvent.press(screen.getByTestId("pick-project"))
  expect(screen.getByTestId(`place-${DOCS.id}`)).toBeChecked()
  expect(screen.getByTestId("new-session-draft")).toHaveDisplayValue("")
})

test("the first prompt survives toggling a fresh checkout and sends only on confirmation", async () => {
  const submitDraft = jest.fn<AppState["submitDraft"]>(() => true)
  const freshWorktree = jest.fn<AppState["freshWorktree"]>()
  const { newSession } = await renderNewSession({ projectTree: [{ ...APP, worktrees: [MAIN] }], freshWorktree, submitDraft })
  expect(screen.getByTestId("start-session")).toHaveTextContent(OPEN_CHAT)
  await fireEvent.changeText(screen.getByTestId("new-session-draft"), PROMPT)
  await fireEvent.press(screen.getByTestId("new-worktree"))
  expect(screen.getByTestId("fresh-destination")).toHaveTextContent("New worktree · from main")
  await fireEvent.press(screen.getByTestId("new-worktree"))
  expect(screen.getByTestId("new-session-draft")).toHaveDisplayValue(PROMPT)
  expect(newSession).not.toHaveBeenCalled()
  expect(submitDraft).not.toHaveBeenCalled()
  expect(screen.getByTestId("start-session")).toHaveTextContent(START)
  await fireEvent.press(screen.getByTestId("start-session"))
  expect(freshWorktree).not.toHaveBeenCalled()
  expect(submitDraft).toHaveBeenCalledWith(STARTED, { text: PROMPT, attachments: [] }, "queue")
})

test("a plain folder offers no Git controls", async () => {
  await renderNewSession({ projectTree: [{ ...DOCS, worktrees: null }] })
  expect(screen.queryByTestId("new-worktree")).toBeNull()
  expect(screen.queryByTestId("pick-worktree")).toBeNull()
  expect(screen.getByTestId("start-session")).toBeEnabled()
})

test("a provider or branch change blocks creation without losing the prompt", async () => {
  const freshWorktree = jest.fn<AppState["freshWorktree"]>()
  const { store } = await renderNewSession({ freshWorktree })
  await fireEvent.changeText(screen.getByTestId("new-session-draft"), PROMPT)
  await fireEvent.press(screen.getByTestId("new-worktree"))
  await act(() => store.setState({ modelSetup: { ready: false, provider: null, model: null, reason: null } }))
  expect(screen.getByTestId("no-provider")).toBeOnTheScreen()
  expect(screen.getByTestId("start-session")).toBeDisabled()
  await act(() => store.setState({ modelSetup: null, projectTree: [{ ...APP, worktrees: [{ ...MAIN, branch: "next" }] }] }))
  expect(screen.getByTestId("checkout-changed")).toBeOnTheScreen()
  expect(screen.getByTestId("start-session")).toBeDisabled()
  expect(screen.getByTestId("new-session-draft")).toHaveDisplayValue(PROMPT)
  expect(freshWorktree).not.toHaveBeenCalled()
})

test("a share keeps attachments and remembers the chosen project and created checkout without sending", async () => {
  const image = { kind: "image" as const, id: "photo", name: "photo.png", size: 3, mimeType: "image/png", data: "AAAA" }
  const submitDraft = jest.fn<AppState["submitDraft"]>()
  const { store } = await renderNewSession({ submitDraft, freshWorktree: async () => FEATURE }, undefined,
    { share: true, draft: { text: "Review", attachments: [image] } })
  expect(screen.getByText(image.name)).toBeOnTheScreen()
  await fireEvent.changeText(screen.getByTestId("new-session-draft"), PROMPT)
  await fireEvent.press(screen.getByTestId("new-worktree"))
  await fireEvent.press(screen.getByTestId("start-session"))
  await waitFor(() => expect(mockLeave).toHaveBeenCalled())
  expect(submitDraft).not.toHaveBeenCalled()
  expect(store.getState().drafts[STARTED]).toEqual({ text: PROMPT, attachments: [image] })
  expect(store.getState().lastProject).toEqual({ node: SELF_NODE, root: MAIN.root })
  expect(store.getState().targetSessions[STARTED]?.cwd).toBe(FEATURE.root)
})

test("details load refs only on demand and a failed launch retries in the created checkout", async () => {
  const freshWorktree = jest.fn<AppState["freshWorktree"]>(async () => FEATURE)
  const refs = { current: MAIN.branch, branches: [{ name: "release", target: "abc" }], remotes: [], tags: [], upstream: null, remote_names: [] }
  const worktreeClient = jest.fn<AppState["worktreeClient"]>(({ worktree }) => workbenchClient(worktree, { node: SELF_NODE, token: () => null, fetch: async () => Response.json(refs) }))
  const { newSession } = await renderNewSession({ freshWorktree, worktreeClient }, { chatError: REFUSED })
  await fireEvent.press(screen.getByTestId("new-worktree"))
  expect(worktreeClient).not.toHaveBeenCalled()
  await fireEvent.press(screen.getByTestId("pick-details"))
  await fireEvent.changeText(screen.getByTestId("branch-name"), "feature")
  await fireEvent.press(await screen.findByTestId("base-refs/heads/release"))
  await fireEvent.press(screen.getByTestId("details-done"))
  expect(freshWorktree).not.toHaveBeenCalled()
  expect(worktreeClient).toHaveBeenCalledWith({ node: SELF_NODE, worktree: MAIN.id })
  await fireEvent.press(screen.getByTestId("start-session"))
  expect(await screen.findByTestId("new-session-error")).toHaveTextContent(REFUSED)
  expect(freshWorktree).toHaveBeenCalledWith(SELF_NODE, { project: APP.id, source: MAIN.id, expected_branch: MAIN.branch, branch: "feature", base: "refs/heads/release" })
  expect(screen.getByTestId("created-destination")).toHaveTextContent(FEATURE.root)
  newSession.mockResolvedValue(STARTED)
  await fireEvent.press(screen.getByTestId("start-session"))
  expect(newSession).toHaveBeenCalledTimes(2)
  expect(newSession).toHaveBeenLastCalledWith(FEATURE.root, undefined, SELF_NODE, "route", undefined)
  expect(freshWorktree).toHaveBeenCalledTimes(1)
})

test("a refused creation keeps the choice, an uncertain creation requires a checkout selection", async () => {
  const freshWorktree = jest.fn<AppState["freshWorktree"]>().mockRejectedValueOnce(new Refused(REFUSED, 409)).mockRejectedValueOnce(new Error())
  const { newSession } = await renderNewSession({ freshWorktree })
  await fireEvent.changeText(screen.getByTestId("new-session-draft"), PROMPT)
  await fireEvent.press(screen.getByTestId("new-worktree"))
  await fireEvent.press(screen.getByTestId("start-session"))
  expect(await screen.findByTestId("new-session-error")).toHaveTextContent(REFUSED)
  expect(screen.getByTestId("new-worktree")).toBeSelected()
  await fireEvent.press(screen.getByTestId("start-session"))
  await waitFor(() => expect(screen.getByTestId("new-worktree")).toBeDisabled())
  expect(screen.getByTestId("start-session")).toBeDisabled()
  expect(screen.getByTestId("new-session-draft")).toHaveDisplayValue(PROMPT)
  expect(newSession).not.toHaveBeenCalled()
  await fireEvent.press(screen.getByTestId("pick-worktree"))
  await fireEvent.press(screen.getByTestId("worktree-feature"))
  await fireEvent.press(screen.getByTestId("start-session"))
  expect(newSession).toHaveBeenCalledWith(FEATURE.root, undefined, SELF_NODE, "route", undefined)
  expect(freshWorktree).toHaveBeenCalledTimes(2)
})

test("a start the server refuses says why and stays on the screen", async () => {
  await renderNewSession({}, { chatError: REFUSED })

  await fireEvent.press(screen.getByTestId("start-session"))

  expect(await screen.findByTestId("new-session-error")).toHaveTextContent(REFUSED)
  expect(mockLeave).not.toHaveBeenCalled()
})

test("a linked machine that starts no session says why and cannot be chosen", async () => {
  await renderNewSession({ nodeListing: { kind: "listed", nodes: [CLOSED] } })

  await fireEvent.press(screen.getByTestId("pick-machine"))
  expect(screen.getByTestId(`machine-${CLOSED.id}`)).toBeDisabled()
  expect(screen.getByTestId(`machine-${CLOSED.id}`)).toHaveTextContent(NO_NEW_SESSIONS, { exact: false })
  expect(screen.getByTestId("machine-self")).toBeChecked()
})

test("a server that takes no model or mode at start offers neither", async () => {
  await renderNewSession({ serverFeatures: [], sessionDefaults: async () => ({ mode: MODE_PLAN }) })

  expect(screen.queryByTestId("pick-mode")).toBeNull()
  expect(screen.queryByTestId("pick-model")).toBeNull()
  expect(screen.getByTestId("start-session")).toBeEnabled()
})

test("with no project listed there is nothing to start", async () => {
  await renderNewSession({ projectTree: [] })

  expect(screen.getByText(NO_PROJECTS)).toBeOnTheScreen()
  expect(screen.getByTestId("start-session")).toBeDisabled()
})

test("the chosen checkout's project queue is a tap away", async () => {
  await renderNewSession({})

  await fireEvent.press(screen.getByTestId("pick-worktree"))
  await fireEvent.press(screen.getByTestId("worktree-feature"))
  await fireEvent.press(screen.getByTestId("open-queue"))

  expect(router.push).toHaveBeenCalledWith(queueHref({ node: SELF_NODE, worktree: FEATURE.id }))
})

test("a worktree a session added follows the worktree the session works in, naming the session and what it does now", async () => {
  const maker = { session: "s-maker", title: "Split the signup", cwd: FEATURE.root, added_in: FEATURE.root }
  const SPLIT: Worktree = { id: "split", root: "/work/app-split", branch: "split", main: false, sessions: [], origin: maker }
  const LATER: Worktree = { id: "later", root: "/work/app-later", branch: "later", main: false, sessions: [] }
  await renderNewSession({
    projectTree: [{ ...APP, worktrees: [MAIN, SPLIT, LATER, FEATURE] }],
    statuses: { [maker.session]: { session: maker.session, state: "working", subagents: [], more: 0, holder: "server" } },
  })

  await fireEvent.press(screen.getByTestId("pick-worktree"))
  const ids = screen.getAllByRole("radio").map((choice) => choice.props.testID)
  expect(ids.filter((id: string) => id.startsWith("worktree-"))).toEqual(["worktree-main", "worktree-later", "worktree-feature", "worktree-split"])
  expect(screen.getByTestId("worktree-maker-split")).toHaveTextContent(`${MADE_BY} ${maker.title}, ${ATTENTION_LABELS.working}`)
  expect(screen.queryByTestId("worktree-maker-feature")).toBeNull()
})
