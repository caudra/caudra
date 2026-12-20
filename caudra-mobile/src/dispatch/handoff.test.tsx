import { beforeEach, expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react-native"
import { router } from "expo-router"

import type { Board, BoardCard } from "@/board/api"
import { launchDraft } from "@/board/launch"
import type { WorktreeRef } from "@/center/model"
import { EMPTY_DRAFT } from "@/composer/draft"
import { HANDOFF_BUSY, HANDOFF_CHANGED, HANDOFF_DONE, issueDraft, type HandoffOutcome, type HandoffSource } from "@/dispatch/handoff"
import type { Integrations, IssueDetail } from "@/integrations/schema"
import { SELF_NODE } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import type { LinkedNode } from "@/nodes/api"
import type { Project, Worktree } from "@/projects/api"
import { StoreContext, type AppState, type AppStore } from "@/store"
import { workbenchClient } from "@/workbench/client"
import { ProjectQueue } from "~/dispatch/project-queue"
import { handoffHref } from "~/navigation/routes"
import { CHECKOUT_GONE, HANDOFF_INTERRUPTED, NewSession, OPEN_CHAT, START } from "~/sessions/new-session"
import { quietStore } from "~/test/quiet-store"

const STARTED = "s-started"
const FIRST_SESSION = "s-first"
const SECOND_SESSION = "s-second"
const INSTANCE = "first"
const CARD = "card-1"
const TODO = "todo"
const DONE = "done"
const HOST = "github.com"
const REPO = "team/app"
const CONNECTION = "gh-1"
const CATALOG_FAILED = "Integrations are unavailable"
const ISSUE_URL = "https://github.com/team/app/issues/7"
const REMOTE = testNodeId("remote")
const LOCAL_MAIN: Worktree = { id: "main", root: "/work/app", branch: "main", main: true, sessions: [] }
const REMOTE_MAIN: Worktree = { ...LOCAL_MAIN, root: "/home/laptop/app" }
const REMOTE_FEATURE: Worktree = { id: "feature", root: "/home/laptop/app-feature", branch: "feature", main: false, sessions: [] }
const OTHER_MAIN: Worktree = { id: "other-main", root: "/home/laptop/other", branch: "main", main: true, sessions: [] }
const LOCAL_APP: Project = { id: "app", root: LOCAL_MAIN.root, name: "app", worktrees: [LOCAL_MAIN], sessions: [] }
const REMOTE_APP: Project = { ...LOCAL_APP, root: REMOTE_MAIN.root, worktrees: [REMOTE_MAIN] }
const REMOTE_OTHER: Project = { id: "other", root: OTHER_MAIN.root, name: "other", worktrees: [OTHER_MAIN], sessions: [] }
const LAPTOP: LinkedNode = {
  id: REMOTE, label: "Laptop", kind: "remote", online: true,
  instances: [{
    instance: INSTANCE, process_kind: "tui", pid: 1, app_version: "0.3.0", linked_at: 0,
    policy: { revision: 1, paused: false, allow_new_sessions: true, roots: [], max_permission_mode: "ask", services: [] },
  }],
  sessions: { total: 0, offline: 0 }, scopes: [], created_at: null, last_seen: null, revoked_at: null,
}
const ON_LAPTOP: WorktreeRef = { node: REMOTE, worktree: REMOTE_MAIN.id }
const CARD_SOURCE: HandoffSource = { kind: "card", place: ON_LAPTOP, card: CARD }
const ISSUE: IssueDetail = {
  key: "#7", title: "Crash on start", state: "open", done: false, kind: null, url: ISSUE_URL, assignee: null, updated_at: "2026-11-19T10:00:00Z", labels: [],
  body: "It crashes.", reporter: null, created_at: "2026-11-18T10:00:00Z", comments_list: [],
}
const CATALOG = {
  integrations: [{ id: "github", capabilities: { issues: true, repositories: true } }],
  connections: [{ id: CONNECTION, integration: "github", host: HOST }],
} as unknown as Integrations
const STATUS = { branch: "main", remote: { host: HOST, path: REPO }, conflicts: [], staged: [], unstaged: [], untracked: [], truncated: false }

const mockOutcomes: Promise<HandoffOutcome>[] = []
jest.mock("@/dispatch/handoff", () => {
  const actual = jest.requireActual<typeof import("@/dispatch/handoff")>("@/dispatch/handoff")
  return {
    ...actual,
    createHandoffs: () => {
      const startHandoff = actual.createHandoffs()
      return (...args: Parameters<typeof startHandoff>) => {
        const outcome = startHandoff(...args)
        mockOutcomes.push(outcome)
        return outcome
      }
    },
  }
})
jest.mock("expo-router", () => ({ router: { push: jest.fn() }, useFocusEffect: () => undefined }))
const mockLeave = jest.fn()
jest.mock("~/navigation/leave-screen", () => ({ useLeaveScreen: () => mockLeave }))
jest.mock("react-native-safe-area-context", () => ({ useSafeAreaInsets: () => ({ top: 0, bottom: 0, left: 0, right: 0 }) }))
jest.mock("~/servers/use-server-name", () => ({ useServerName: () => "Studio" }))

beforeEach(() => {
  jest.clearAllMocks()
})

function card(fields: Partial<BoardCard> = {}): BoardCard {
  return { id: CARD, lane: TODO, title: "Fix the login", description: "It loops.", labels: [], revision: 1, createdAt: 0, updatedAt: 0, archivedAt: null, sessions: [], refs: [], ...fields }
}

function board(cards: BoardCard[]): Board {
  return { repository: "/home/laptop/app/.git", clock: 1, lanes: [{ id: TODO, name: "Todo", done: false }, { id: DONE, name: "Done", done: true }], cards }
}

function cardSource(id: string, place: WorktreeRef = ON_LAPTOP): HandoffSource {
  return { kind: "card", place, card: id }
}

function deferred<T>() {
  let resolve!: (value: T) => void
  const promise = new Promise<T>((settle) => {
    resolve = settle
  })
  return { promise, resolve }
}

/** A store whose worktree requests `answer` answers by path, recording each one. */
function storeAnswering(answer: (path: string) => unknown, state: Partial<AppState> = {}) {
  const store = quietStore()
  const asked: string[] = []
  const fetch = async (path: string) => {
    asked.push(path)
    return Response.json(await answer(path))
  }
  const idle = async () => undefined
  store.setState({
    connection: "online",
    nodeListing: { kind: "listed", nodes: [LAPTOP] },
    projectTree: [LOCAL_APP],
    nodeProjects: { [REMOTE]: [REMOTE_APP] },
    serverFeatures: [],
    refreshNodes: idle,
    refreshProjects: idle,
    refreshModels: idle,
    refreshIntegrations: idle,
    worktreeClient: ({ worktree, node }) => workbenchClient(worktree, { node, token: () => null, fetch }),
    ...state,
  })
  return { store, asked }
}

/** A board read that answers `shown` except for the second read, which waits for `gate`. */
function secondReadWaits(shown: Board) {
  const gate = deferred<Board>()
  let reads = 0
  return { gate, reads: () => reads, answer: () => ((reads += 1) === 2 ? gate.promise : shown) }
}

async function renderHandoff(store: AppStore, handoff: HandoffSource, started: () => Promise<string | null> = async () => STARTED, fresh = false) {
  const newSession = jest.fn<AppState["newSession"]>(started)
  store.setState({ newSession })
  const view = await render(
    <StoreContext value={store}>
      <NewSession start={{ draft: EMPTY_DRAFT, handoff, fresh }} />
    </StoreContext>,
  )
  return { newSession, unmount: view.unmount }
}

async function renderQueue(state: Partial<AppState>, issues = jest.fn<AppState["integrationsClient"]["issues"]>(async () => ({ items: [ISSUE], next_cursor: null }))) {
  const { store } = storeAnswering((path) => (path.includes("/status") ? STATUS : board([card(), card({ id: "card-2", title: "Shipped", lane: DONE })])), {
    integrations: CATALOG,
    integrationsClient: { ...quietStore().getState().integrationsClient, issues },
    ...state,
  })
  await render(
    <StoreContext value={store}>
      <ProjectQueue place={ON_LAPTOP} />
    </StoreContext>,
  )
  return { store, issues }
}

test("a card from another machine sends the reviewed prompt in its checkout and owes the card a link", async () => {
  const shown = board([card()])
  const { store, asked } = storeAnswering(() => shown)
  const { newSession } = await renderHandoff(store, CARD_SOURCE)
  const submitDraft = jest.spyOn(store.getState(), "submitDraft").mockReturnValue(true)

  await screen.findByTestId("handoff-draft")
  expect(screen.getByTestId("new-session-draft")).toHaveDisplayValue(launchDraft([shown.cards[0]!], shown.lanes))
  expect(screen.getByTestId("start-session")).toHaveTextContent(START)
  expect(screen.queryByTestId("machine-self")).toBeNull()
  await fireEvent.press(screen.getByTestId("start-session"))

  await waitFor(() => expect(mockLeave).toHaveBeenCalled())
  expect(newSession).toHaveBeenCalledTimes(1)
  expect(newSession).toHaveBeenCalledWith(REMOTE_MAIN.root, undefined, REMOTE, "route", undefined)
  expect(asked.every((path) => path.startsWith(`/api/n/${REMOTE}/worktrees/main/board`))).toBe(true)
  expect(submitDraft).toHaveBeenCalledWith(STARTED, { text: launchDraft([shown.cards[0]!], shown.lanes), attachments: [] }, "queue")
  expect(store.getState().cardLinks[STARTED]).toMatchObject({ worktree: ON_LAPTOP, card: CARD })
})

test("a card edited since it was shown is shown again and starts only on the next tap", async () => {
  const id = "card-edited"
  const edited = card({ id, title: "Fix the login on Android", revision: 2 })
  let reads = 0
  const freshWorktree = jest.fn<AppState["freshWorktree"]>(async () => REMOTE_FEATURE)
  const { store } = storeAnswering(() => board([(reads += 1) === 1 ? card({ id }) : edited]), { freshWorktree })
  const { newSession } = await renderHandoff(store, cardSource(id), undefined, true)

  await screen.findByTestId("handoff-draft")
  await fireEvent.press(screen.getByTestId("start-session"))

  expect(await screen.findByTestId("handoff-changed")).toHaveTextContent(HANDOFF_CHANGED)
  expect(screen.getByTestId("handoff-draft")).toHaveTextContent(edited.title, { exact: false })
  expect(freshWorktree).not.toHaveBeenCalled()
  expect(newSession).not.toHaveBeenCalled()
  expect(mockLeave).not.toHaveBeenCalled()

  await fireEvent.press(screen.getByTestId("start-session"))
  await waitFor(() => expect(mockLeave).toHaveBeenCalled())
  expect(newSession).toHaveBeenCalledTimes(1)
  expect(freshWorktree).toHaveBeenCalledTimes(1)
  expect(store.getState().drafts[STARTED]?.text).toContain(edited.title)
})

test("a reread after a reconnect flags changes without replacing edits", async () => {
  const id = "card-reread"
  const edited = card({ id, title: "Fix the login on iOS", revision: 2 })
  let reads = 0
  const { store } = storeAnswering(() => board([(reads += 1) === 1 ? card({ id }) : edited]))
  await renderHandoff(store, cardSource(id))

  await screen.findByTestId("handoff-draft")
  await fireEvent.changeText(screen.getByTestId("new-session-draft"), "My edit")
  await act(async () => store.setState({ connection: "unreachable" }))
  await act(async () => store.setState({ connection: "online" }))

  await waitFor(() => expect(screen.getByTestId("handoff-draft")).toHaveTextContent(edited.title, { exact: false }))
  expect(screen.getByTestId("handoff-changed")).toBeOnTheScreen()
  expect(screen.getByTestId("new-session-draft")).toHaveDisplayValue("My edit")
})

test("a card changed during creation keeps the edited prompt and the new checkout for confirmation", async () => {
  const prompt = "Start by reproducing the login loop"
  const revised = card({ revision: 2, description: "Only on Android" })
  const freshWorktree = jest.fn<AppState["freshWorktree"]>(async () => REMOTE_FEATURE)
  const submitDraft = jest.fn<AppState["submitDraft"]>(() => true)
  const { store } = storeAnswering(() => board([freshWorktree.mock.calls.length ? revised : card()]), { freshWorktree, submitDraft })
  const { newSession } = await renderHandoff(store, CARD_SOURCE, undefined, true)
  await screen.findByTestId("handoff-draft")
  expect(screen.getByTestId("new-worktree")).toBeSelected()
  expect(freshWorktree).not.toHaveBeenCalled()
  await fireEvent.changeText(screen.getByTestId("new-session-draft"), prompt)
  await fireEvent.press(screen.getByTestId("start-session"))
  expect(await screen.findByTestId("handoff-changed")).toHaveTextContent(HANDOFF_CHANGED)
  expect(screen.getByTestId("handoff-draft")).toHaveTextContent(revised.description, { exact: false })
  expect(screen.getByTestId("new-session-draft")).toHaveDisplayValue(prompt)
  expect(screen.getByTestId("created-destination")).toHaveTextContent(REMOTE_FEATURE.root)
  expect(newSession).not.toHaveBeenCalled()
  await fireEvent.press(screen.getByTestId("start-session"))
  await waitFor(() => expect(mockLeave).toHaveBeenCalled())
  expect(freshWorktree).toHaveBeenCalledTimes(1)
  expect(freshWorktree).toHaveBeenCalledWith(REMOTE, { source: REMOTE_MAIN.id, project: REMOTE_APP.id, expected_branch: REMOTE_MAIN.branch })
  expect(newSession).toHaveBeenCalledWith(REMOTE_FEATURE.root, undefined, REMOTE, "route", undefined)
  expect(submitDraft).toHaveBeenCalledWith(STARTED, { text: prompt, attachments: [] }, "queue")
  expect(store.getState().cardLinks[STARTED]).toMatchObject({ worktree: ON_LAPTOP, card: CARD })
})

test("leaving during worktree creation starts no session or prompt", async () => {
  const pending = deferred<Worktree>()
  const freshWorktree = jest.fn<AppState["freshWorktree"]>(() => pending.promise)
  const { store } = storeAnswering(() => board([card()]), { freshWorktree })
  const { newSession, unmount } = await renderHandoff(store, CARD_SOURCE, undefined, true)
  await screen.findByTestId("handoff-draft")
  await fireEvent.press(screen.getByTestId("start-session"))
  await waitFor(() => expect(freshWorktree).toHaveBeenCalled())
  expect(screen.getByTestId("start-session")).toBeDisabled()
  await unmount()
  pending.resolve(REMOTE_FEATURE)
  expect(await mockOutcomes.at(-1)).toEqual({ kind: "interrupted" })
  expect(newSession).not.toHaveBeenCalled()
})

test("a second tap while the session starts starts no second one", async () => {
  const id = "card-taps"
  const { store } = storeAnswering(() => board([card({ id })]))
  const started = deferred<string | null>()
  const { newSession } = await renderHandoff(store, cardSource(id), () => started.promise)

  await screen.findByTestId("handoff-draft")
  const button = screen.getByTestId("start-session")
  await fireEvent.press(button)
  await waitFor(() => expect(newSession).toHaveBeenCalled())
  await fireEvent.press(button)
  await act(async () => started.resolve(STARTED))

  await waitFor(() => expect(mockLeave).toHaveBeenCalledTimes(1))
  expect(newSession).toHaveBeenCalledTimes(1)
})

test("a second screen for a card already starting or started says so and starts nothing", async () => {
  const id = "card-twice"
  const source = cardSource(id)
  const { store } = storeAnswering(() => board([card({ id })]))
  const started = deferred<string | null>()
  const newSession = jest.fn<AppState["newSession"]>(() => started.promise)
  store.setState({ newSession })
  await render(
    <StoreContext value={store}>
      <NewSession start={{ draft: EMPTY_DRAFT, handoff: source }} />
      <NewSession start={{ draft: EMPTY_DRAFT, handoff: source }} />
    </StoreContext>,
  )
  await waitFor(() => expect(screen.getAllByTestId("handoff-draft")).toHaveLength(2))
  const [first, second] = screen.getAllByTestId("start-session")

  await fireEvent.press(first!)
  await waitFor(() => expect(newSession).toHaveBeenCalled())
  await fireEvent.press(second!)
  expect(await screen.findByTestId("handoff-note")).toHaveTextContent(HANDOFF_BUSY)

  await act(async () => started.resolve(STARTED))
  await waitFor(() => expect(mockLeave).toHaveBeenCalledTimes(1))
  await fireEvent.press(second!)
  await waitFor(() => expect(screen.getByTestId("handoff-note")).toHaveTextContent(HANDOFF_DONE))
  expect(newSession).toHaveBeenCalledTimes(1)
})

test("two cards started at once each get their own session, draft and link", async () => {
  const first = card({ id: "card-first", title: "Fix the login" })
  const second = card({ id: "card-second", title: "Fix the logout" })
  const shown = board([first, second])
  const { store } = storeAnswering(() => shown)
  const answers = [deferred<string | null>(), deferred<string | null>()]
  let calls = 0
  const newSession = jest.fn<AppState["newSession"]>(() => answers[calls++]!.promise)
  store.setState({ newSession })
  await render(
    <StoreContext value={store}>
      <NewSession start={{ draft: EMPTY_DRAFT, handoff: cardSource(first.id) }} />
      <NewSession start={{ draft: EMPTY_DRAFT, handoff: cardSource(second.id) }} />
    </StoreContext>,
  )
  await waitFor(() => expect(screen.getAllByTestId("handoff-draft")).toHaveLength(2))
  const [firstStart, secondStart] = screen.getAllByTestId("start-session")

  await fireEvent.press(firstStart!)
  await waitFor(() => expect(newSession).toHaveBeenCalledTimes(1))
  await fireEvent.press(secondStart!)
  await waitFor(() => expect(newSession).toHaveBeenCalledTimes(2))
  await act(async () => answers[1]!.resolve(SECOND_SESSION))
  await act(async () => answers[0]!.resolve(FIRST_SESSION))

  await waitFor(() => expect(mockLeave).toHaveBeenCalledTimes(2))
  expect(store.getState().cardLinks[FIRST_SESSION]).toMatchObject({ card: first.id })
  expect(store.getState().cardLinks[SECOND_SESSION]).toMatchObject({ card: second.id })
  expect(store.getState().drafts[FIRST_SESSION]?.text).toBe(launchDraft([first], shown.lanes))
  expect(store.getState().drafts[SECOND_SESSION]?.text).toBe(launchDraft([second], shown.lanes))
})

test("leaving while the card is read again starts nothing", async () => {
  const id = "card-left"
  const read = secondReadWaits(board([card({ id })]))
  const { store } = storeAnswering(read.answer)
  const { newSession, unmount } = await renderHandoff(store, cardSource(id))

  await screen.findByTestId("handoff-draft")
  await fireEvent.press(screen.getByTestId("start-session"))
  await waitFor(() => expect(read.reads()).toBe(2))
  await unmount()

  await act(async () => {
    read.gate.resolve(board([card({ id })]))
    expect(await mockOutcomes.at(-1)).toEqual({ kind: "interrupted" })
  })
  expect(newSession).not.toHaveBeenCalled()
  expect(store.getState().cardLinks).toEqual({})
})

test("a reconnect while the card is read again starts nothing and says why", async () => {
  const id = "card-reconnect"
  const read = secondReadWaits(board([card({ id })]))
  const { store } = storeAnswering(read.answer)
  const { newSession } = await renderHandoff(store, cardSource(id))

  await screen.findByTestId("handoff-draft")
  await fireEvent.press(screen.getByTestId("start-session"))
  await waitFor(() => expect(read.reads()).toBe(2))
  await act(async () => store.setState({ connection: "unreachable" }))
  await act(async () => store.setState({ connection: "online" }))

  await act(async () => {
    read.gate.resolve(board([card({ id })]))
    expect(await mockOutcomes.at(-1)).toEqual({ kind: "interrupted" })
  })
  expect(await screen.findByTestId("handoff-note")).toHaveTextContent(HANDOFF_INTERRUPTED)
  expect(newSession).not.toHaveBeenCalled()
  expect(mockLeave).not.toHaveBeenCalled()
})

test("a session that starts after the screen closed still owes its card a link", async () => {
  const id = "card-closed"
  const { store } = storeAnswering(() => board([card({ id })]))
  const started = deferred<string | null>()
  const { newSession, unmount } = await renderHandoff(store, cardSource(id), () => started.promise)
  const submit = jest.spyOn(store.getState(), "submitDraft")

  await screen.findByTestId("handoff-draft")
  await fireEvent.press(screen.getByTestId("start-session"))
  await waitFor(() => expect(newSession).toHaveBeenCalled())
  await unmount()

  await act(async () => {
    started.resolve(STARTED)
    expect(await mockOutcomes.at(-1)).toEqual({ kind: "started", session: STARTED })
  })
  expect(store.getState().cardLinks[STARTED]).toMatchObject({ card: id })
  expect(submit).not.toHaveBeenCalled()
  expect(mockLeave).not.toHaveBeenCalled()
})

test("a card whose checkout is no longer on the machine says so and starts nothing", async () => {
  const { store } = storeAnswering(() => board([card()]))
  const { newSession } = await renderHandoff(store, cardSource(CARD, { ...ON_LAPTOP, worktree: "gone" }))

  await screen.findByTestId("handoff-draft")
  expect(screen.getByTestId("checkout-gone")).toHaveTextContent(CHECKOUT_GONE)
  expect(screen.getByTestId("start-session")).toBeDisabled()
  expect(newSession).not.toHaveBeenCalled()
})

test("a card offers only its own project's checkouts", async () => {
  const id = "card-pinned"
  const app = { ...REMOTE_APP, worktrees: [REMOTE_MAIN, REMOTE_FEATURE] }
  const { store } = storeAnswering(() => board([card({ id })]), { nodeProjects: { [REMOTE]: [app, REMOTE_OTHER] } })
  const { newSession } = await renderHandoff(store, cardSource(id))

  await screen.findByTestId("handoff-draft")
  expect(screen.queryByTestId(`place-${REMOTE_OTHER.id}`)).toBeNull()
  await fireEvent.press(screen.getByTestId("pick-worktree"))
  expect(screen.queryByTestId(`worktree-${OTHER_MAIN.id}`)).toBeNull()
  expect(screen.getByTestId(`worktree-${REMOTE_MAIN.id}`)).toBeChecked()
  await fireEvent.press(screen.getByTestId(`worktree-${REMOTE_FEATURE.id}`))
  await fireEvent.press(screen.getByTestId("start-session"))

  await waitFor(() => expect(newSession).toHaveBeenCalledWith(REMOTE_FEATURE.root, undefined, REMOTE, "route", undefined))
})

test("an issue starts with its title, link and body, and owes no card a link", async () => {
  const issue = jest.fn<AppState["integrationsClient"]["issue"]>(async () => ISSUE)
  const { store } = storeAnswering(() => board([]), { integrationsClient: { ...quietStore().getState().integrationsClient, issue } })
  const source: HandoffSource = { kind: "issue", place: { node: SELF_NODE, worktree: LOCAL_MAIN.id }, connection: CONNECTION, key: ISSUE.key, repo: REPO }
  const { newSession } = await renderHandoff(store, source)

  const submit = jest.spyOn(store.getState(), "submitDraft")
  await screen.findByTestId("handoff-draft")
  expect(screen.getByTestId("new-session-draft")).toHaveDisplayValue(issueDraft(ISSUE))
  expect(screen.getByTestId("start-session")).toHaveTextContent(OPEN_CHAT)
  await fireEvent.press(screen.getByTestId("start-session"))

  await waitFor(() => expect(mockLeave).toHaveBeenCalled())
  expect(issue).toHaveBeenCalledWith(CONNECTION, ISSUE.key, REPO)
  expect(newSession).toHaveBeenCalledWith(LOCAL_MAIN.root, undefined, SELF_NODE, "route", undefined)
  expect(store.getState().drafts[STARTED]?.text).toBe(issueDraft(ISSUE))
  expect(submit).not.toHaveBeenCalled()
  expect(store.getState().cardLinks).toEqual({})
})

test("a card that is gone says so and starts nothing", async () => {
  const { store } = storeAnswering(() => board([]))
  const { newSession } = await renderHandoff(store, CARD_SOURCE)

  expect(await screen.findByTestId("handoff-error")).toBeOnTheScreen()
  expect(screen.getByTestId("start-session")).toBeDisabled()
  expect(newSession).not.toHaveBeenCalled()
})

test("the project queue lists open cards and the repository's issues, each handed to a new session", async () => {
  const { issues } = await renderQueue({})

  await fireEvent.press(await screen.findByTestId(`hand-${CARD}`))
  expect(screen.queryByTestId("hand-card-2")).toBeNull()
  expect(router.push).toHaveBeenLastCalledWith(handoffHref(CARD_SOURCE))
  expect(issues).toHaveBeenCalledWith(CONNECTION, { query: "", repo: REPO })
  expect(await screen.findByTestId(`hand-${ISSUE.key}`)).toBeOnTheScreen()
})

test("a queue card can preselect a fresh checkout without creating one", async () => {
  const freshWorktree = jest.fn<AppState["freshWorktree"]>()
  await renderQueue({ freshWorktree })
  await fireEvent.press(await screen.findByTestId(`fresh-${CARD}`))
  expect(router.push).toHaveBeenCalledWith(handoffHref(CARD_SOURCE, true))
  expect(freshWorktree).not.toHaveBeenCalled()
})

test("an issue in the project queue is handed to a new session in this checkout", async () => {
  await renderQueue({})

  await fireEvent.press(await screen.findByTestId(`hand-${ISSUE.key}`))
  expect(router.push).toHaveBeenLastCalledWith(handoffHref({ kind: "issue", place: ON_LAPTOP, connection: CONNECTION, key: ISSUE.key, repo: REPO }))
})

test("a double tap in the project queue opens one new session screen", async () => {
  await renderQueue({})

  const hand = await screen.findByTestId(`hand-${CARD}`)
  await fireEvent.press(hand)
  await fireEvent.press(hand)

  expect(router.push).toHaveBeenCalledTimes(1)
})

test("a refresh reads the issues once, though the integrations are read again", async () => {
  const { store, issues } = await renderQueue({})
  await act(async () => store.setState({ refreshIntegrations: async () => store.setState({ integrations: { ...CATALOG } }) }))

  await screen.findByTestId(`hand-${ISSUE.key}`)
  expect(issues).toHaveBeenCalledTimes(1)
  await fireEvent.press(screen.getByTestId("queue-refresh"))

  await waitFor(() => expect(store.getState().integrations).not.toBe(CATALOG))
  await screen.findByTestId(`hand-${ISSUE.key}`)
  expect(issues).toHaveBeenCalledTimes(2)
})

test("integrations that fail to load say why in the project queue", async () => {
  const { issues } = await renderQueue({ integrations: null, integrationsError: new Error(CATALOG_FAILED) })

  expect(await screen.findByText(CATALOG_FAILED)).toBeOnTheScreen()
  expect(issues).not.toHaveBeenCalled()
})
