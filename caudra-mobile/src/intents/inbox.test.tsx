import { afterEach, expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen, within } from "@testing-library/react-native"
import { router } from "expo-router"

import { ATTACHMENTS_TOO_LARGE } from "@/composer/draft"
import { SELF_NODE } from "@/lib/node"
import { parsePromptLink } from "@/navigation/prompt-link"
import type { SessionStatus } from "@/events/stream"
import type { ListedSession, SessionMatch } from "@/sessions/api"
import { attachmentsWaiting, CHOSEN_BEFORE, GROUP_LABELS } from "@/sessions/send-to"
import { StoreContext, type AppStore, type StoreDeps } from "@/store"
import { handedOff } from "~/intents/handoff"
import { IntentsInbox } from "~/intents/inbox"
import { sharedAtLaunch } from "~/intents/launch-share"
import { NEW_SESSION_SHORTCUT } from "~/intents/shortcuts"
import { chatHref } from "~/navigation/routes"
import { quietStore } from "~/test/quiet-store"
import { intents, type SharedContent } from "../../modules/intents"

const SERVER = "server-a"
const LINK = "https://example.test/article"
const EARLIER = "Look at this"
const QUEUED = "Review the tests"
const SESSION: ListedSession = { id: "s1", cwd: "/work/app", title: "Fix the build", name: "Fix the build", updatedAt: "2026-03-01T00:00:00Z" }
const OLDER: ListedSession = { id: "s0", cwd: "/work/app", title: "Write the notes", name: "Write the notes", updatedAt: "2026-02-01T00:00:00Z" }
const WORKING: ListedSession = { id: "s2", cwd: "/work/app", title: "Run the tests", name: "Run the tests", updatedAt: "2026-01-01T00:00:00Z" }
const WAITING: ListedSession = { id: "s3", cwd: "/work/app", title: "Deploy", name: "Deploy", updatedAt: "2026-01-02T00:00:00Z" }
const PUT_AWAY: SessionMatch = { id: "s9", title: "Old build fix", cwd: "/work/app", time: "", snippet: [] }
const NOTHING_SHARED: SharedContent | null = null
const SHARE_ID = "5f0c6a1e-8a51-4c3e-9d0b-2f6b1c7e4a90"

let mockActive: { id: string; store: AppStore } | null = null

jest.mock("expo-router", () => ({ router: { navigate: jest.fn() } }))
jest.mock("react-native-safe-area-context", () => ({ useSafeAreaInsets: () => ({ top: 0, bottom: 0, left: 0, right: 0 }) }))
jest.mock("~/servers/provider", () => ({ useServers: () => ({ active: mockActive }) }))
jest.mock("../../modules/intents", () => ({
  intents: { takeShared: jest.fn(), releaseShared: jest.fn(), setShortcuts: jest.fn(), addListener: jest.fn(() => ({ remove: jest.fn() })) },
}))
afterEach(() => { jest.clearAllMocks() })

const native = jest.mocked(intents!)

function shared(content: Partial<SharedContent>): SharedContent {
  return { id: SHARE_ID, text: null, subject: null, files: [], refusal: null, ...content }
}

function status(session: string, state: SessionStatus["state"]): SessionStatus {
  return { session, state, holder: "server", subagents: [], more: 0 }
}

async function renderInbox(arrives: SharedContent | null, listed: ListedSession[] = [SESSION], fetch?: StoreDeps["fetch"]) {
  const store = quietStore(fetch && { fetch })
  store.setState({ listed })
  mockActive = { id: SERVER, store }
  native.takeShared.mockResolvedValue(arrives)
  await render(
    <StoreContext value={store}>
      <IntentsInbox />
    </StoreContext>
  )
  return store
}

test("shared text goes to the session picked, after its draft, and waits there unsent, and the last screen yields to it", async () => {
  const store = await renderInbox(shared({ text: LINK }))
  expect(await sharedAtLaunch).toBe(true)
  store.getState().setDraft(SESSION.id, { text: EARLIER, attachments: [] })

  expect(await screen.findByTestId("shared-text")).toHaveTextContent(LINK)
  await fireEvent.press(screen.getByTestId(`share-session-${SESSION.id}`))

  expect(store.getState().drafts[SESSION.id]).toEqual({ text: `${EARLIER}\n${LINK}`, attachments: [] })
  expect(router.navigate).toHaveBeenCalledWith(chatHref(SELF_NODE, SESSION.id))
  expect(screen.queryByTestId("send-to")).toBeNull()
  expect(native.releaseShared).toHaveBeenCalledWith(SHARE_ID)
})

test("shared text for a new session goes to the new session screen", async () => {
  await renderInbox(shared({ subject: "An article", text: LINK }))

  await fireEvent.press(await screen.findByTestId("share-new-session"))

  const [href] = jest.mocked(router.navigate).mock.calls[0]! as [{ pathname: string; params: { share: string } }]
  expect(href.pathname).toBe("/new")
  expect(handedOff(href.params.share)).toEqual({ text: `An article\n${LINK}`, attachments: [] })
})

test("sharing during a queue edit leaves the edit alone and Cancel restores both the earlier text and the share", async () => {
  const store = await renderInbox(shared({ text: LINK }))
  const { setDraft, editQueued, patchControls, cancelQueueEdit } = store.getState()
  setDraft(SESSION.id, { text: EARLIER, attachments: [] })
  patchControls(SESSION.id, { queue: { revision: 1, delivery: "separate", items: [{ id: 1, summary: QUEUED, lane: "queue", editing: false, controller: null, messageId: null }] } })
  await editQueued(SESSION.id, 1)
  await fireEvent.press(await screen.findByTestId(`share-session-${SESSION.id}`))
  expect(store.getState().drafts[SESSION.id].text).toBe(QUEUED)
  cancelQueueEdit(SESSION.id)
  expect(store.getState().drafts[SESSION.id].text).toBe(`${EARLIER}\n${LINK}`)
})

test("files the phone left out say why before anything is picked", async () => {
  await renderInbox(shared({ text: LINK, refusal: "count" }))

  expect(await screen.findByTestId("share-refusal")).toHaveTextContent(ATTACHMENTS_TOO_LARGE)
})

test("canceling forgets the share and fills no composer", async () => {
  const store = await renderInbox(shared({ text: LINK }))

  await fireEvent.press(await screen.findByTestId("share-cancel"))

  expect(screen.queryByTestId("send-to")).toBeNull()
  expect(store.getState().drafts[SESSION.id]).toBeUndefined()
  expect(router.navigate).not.toHaveBeenCalled()
  expect(native.releaseShared).toHaveBeenCalledWith(SHARE_ID)
})

test("a share that arrives while the app runs is taken then", async () => {
  await renderInbox(NOTHING_SHARED)
  expect(screen.queryByTestId("send-to")).toBeNull()
  const [[event, arrived]] = native.addListener.mock.calls

  native.takeShared.mockResolvedValue(shared({ text: LINK }))
  arrived()

  expect(event).toBe("shared")
  expect(await screen.findByTestId("shared-text")).toHaveTextContent(LINK)
})

test("the launcher offers New session and the shown server's latest sessions, naming that server", async () => {
  await renderInbox(NOTHING_SHARED)

  const shortcuts = native.setShortcuts.mock.calls.at(-1)![0]
  expect(shortcuts.map(({ id }) => id)).toEqual([NEW_SESSION_SHORTCUT, `session:${SESSION.id}`])
  expect(parsePromptLink(shortcuts[1]!.url)).toMatchObject({ kind: "session", session: SESSION.id, server: SERVER })
})

test("the sheet lists what needs the user, then what works, then the latest that rest, as the web's picker does", async () => {
  const store = await renderInbox(shared({ text: LINK }), [SESSION, WORKING, WAITING])
  await act(async () => store.setState({ statuses: { [WORKING.id]: status(WORKING.id, "working"), [WAITING.id]: status(WAITING.id, { blocked: "permission" }) } }))

  expect(await screen.findByText(GROUP_LABELS.needs)).toBeTruthy()
  const order = [GROUP_LABELS.needs, WAITING.title, GROUP_LABELS.working, WORKING.title, GROUP_LABELS.finished, SESSION.title]
  const shown = within(screen.getByTestId("send-to")).queryAllByText(new RegExp(`^(${order.join("|")})$`)).map((node) => String(node.props.children))
  expect(shown).toEqual(order)
})

test("the session a share went to leads the next share, as chosen before", async () => {
  const store = await renderInbox(shared({ text: LINK }), [SESSION, OLDER])
  await fireEvent.press(await screen.findByTestId(`share-session-${OLDER.id}`))

  native.takeShared.mockResolvedValue(shared({ id: "second", text: LINK }))
  native.addListener.mock.calls[0]![1]()

  const row = await screen.findByTestId(`share-session-${OLDER.id}`)
  expect(within(row).getByText(CHOSEN_BEFORE, { exact: false })).toBeTruthy()
  expect(screen.getByText(GROUP_LABELS.suggested)).toBeTruthy()
  expect(Object.values(store.getState().sendTargets)).toEqual([OLDER.id])
})

test("a search finds older and archived sessions on the server beyond those listed", async () => {
  const asked: string[] = []
  const fetch: StoreDeps["fetch"] = async (input) => {
    const url = new URL(String(input), "https://caudra.test")
    if (!url.pathname.endsWith("/sessions/search")) return new Promise(() => undefined)
    asked.push(url.searchParams.get("archived") ?? "false")
    return Response.json({ matches: url.searchParams.get("archived") === "true" ? [PUT_AWAY] : [], indexing: false })
  }
  await renderInbox(shared({ text: LINK }), [SESSION], fetch)

  await fireEvent.changeText(await screen.findByTestId("share-search"), "build")

  expect(await screen.findByTestId(`share-session-${PUT_AWAY.id}`)).toBeTruthy()
  expect(screen.getByText(GROUP_LABELS.archived)).toBeTruthy()
  expect(screen.getByTestId(`share-session-${SESSION.id}`)).toBeTruthy()
  expect(asked.toSorted()).toEqual(["false", "true"])
})

test("a session's row names the attachments waiting in its draft", async () => {
  const store = await renderInbox(shared({ text: LINK }))
  const note = { kind: "text" as const, id: "a1", name: "notes.txt", text: EARLIER, size: EARLIER.length }
  await act(async () => store.getState().setDraft(SESSION.id, { text: "", attachments: [note, { ...note, id: "a2" }] }))

  expect(await screen.findByTestId(`share-session-${SESSION.id}`)).toHaveTextContent(attachmentsWaiting(2), { exact: false })
})
