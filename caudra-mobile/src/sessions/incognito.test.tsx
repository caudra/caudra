import { afterEach, expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen } from "@testing-library/react-native"
import { setStringAsync } from "expo-clipboard"
import { Alert } from "react-native"

import { DISCLOSURE, UNAVAILABLE } from "@/incognito"
import { SELF_NODE } from "@/lib/node"
import type { LinkedNode } from "@/nodes/api"
import { StoreContext } from "@/store"
import { testNodeId } from "@/test/ids"
import { Listeners, offerNativeSockets } from "@/transport/socket"
import NewSessionScreen from "~/app/new"
import { handOff } from "~/intents/handoff"
import { quietStore } from "~/test/quiet-store"

const ROOT = "/work/app"
const FEATURE = "/work/feature"
const MODEL = "scripted/fast"
const SECRET = "Incognito canary"
const FOLLOW_UP = "What else?"
const REPLY = "![private](https://example.test/hidden)"
const REMOTE: LinkedNode = {
  id: testNodeId("r"), label: "Laptop", kind: "remote", online: true,
  instances: [{ instance: "first", process_kind: "tui", pid: 1, app_version: "1", linked_at: 0,
    policy: { revision: 1, paused: false, allow_new_sessions: true, roots: [ROOT], max_permission_mode: "ask", services: [] } }],
  sessions: { total: 0, offline: 0 }, scopes: [], created_at: null, last_seen: null, revoked_at: null,
}
const mockLeave = jest.fn()
let mockParams: Record<string, string> = {}
jest.mock("expo-router", () => ({
  useFocusEffect: () => undefined,
  useLocalSearchParams: () => mockParams,
  Stack: { Screen: ({ options }: { options: { headerRight?: (props: object) => unknown } }) => options.headerRight?.({}) ?? null },
}))
jest.mock("expo-router/react-navigation", () => ({ useHeaderHeight: () => 0 }))
jest.mock("~/navigation/leave-screen", () => ({ useLeaveScreen: () => mockLeave }))
jest.mock("~/servers/server-screen", () => ({ ServerScreen: ({ children }: { children: (props: object) => unknown }) => children({}) }))
jest.mock("~/servers/connection-note", () => ({ ConnectionNote: () => null }))
jest.mock("~/servers/notifier", () => ({ nativeNotifier: { message: jest.fn() } }))
jest.mock("~/servers/use-server-name", () => ({ useServerName: () => "Studio" }))

afterEach(() => {
  offerNativeSockets(null)
  jest.restoreAllMocks()
  jest.clearAllMocks()
  mockParams = {}
})

async function setup() {
  const listeners = new Listeners()
  const sent: unknown[] = []
  offerNativeSockets(() => ({
    readyState: 1, binaryType: "arraybuffer", send: data => sent.push(JSON.parse(String(data))), close: () => {},
    addEventListener: listeners.add.bind(listeners), removeEventListener: listeners.remove.bind(listeners),
  }))
  const message = (event: unknown) => act(() => listeners.dispatch("message", { data: JSON.stringify(event) }))
  const store = quietStore({ fetch: async path => {
    if (!path.includes("/incognito")) return new Promise<Response>(() => {})
    return Response.json(path.endsWith("/ticket") ? { ticket: "private" } : { version: path.includes(REMOTE.id) ? 0 : 1 })
  } })
  const idle = async () => {}
  store.setState({
    connection: "online", nodeListing: { kind: "listed", nodes: [REMOTE] },
    projectTree: [{ id: "app", name: "app", root: ROOT, sessions: [], worktrees: [
      { id: "main", root: ROOT, branch: "main", main: true, sessions: [] },
      { id: "feature", root: FEATURE, branch: "feature", main: false, sessions: [] },
    ] }],
    serverFeatures: ["session/new/model"], modelCatalog: { defaultModel: MODEL, models: [
      { id: MODEL, name: "Fast", provider: "scripted", contextWindow: 1000, efforts: [], fast: true },
    ] },
    refreshNodes: idle, refreshProjects: idle, refreshModels: idle,
  })
  const normal = jest.spyOn(store.getState(), "newSession")
  const show = () => render(<StoreContext value={store}><NewSessionScreen /></StoreContext>)
  const view = await show()
  return { view, show, store, chats: store.getState().incognito, normal, listeners, sent, message }
}

const press = (id: string) => fireEvent.press(screen.getByTestId(id))
const type = (text: string) => fireEvent.changeText(screen.getByTestId("incognito-question"), text)

test("only an existing checkout can receive the first private prompt", async () => {
  const { chats, normal } = await setup()
  await fireEvent.changeText(screen.getByTestId("new-session-draft"), SECRET)
  await press("new-worktree")
  expect(screen.getByTestId("start-incognito")).toBeDisabled()
  await press("new-worktree")
  await press("start-incognito")
  expect(Object.values(chats.getState())[0]).toMatchObject({ cwd: ROOT, turns: [{ question: SECRET }] })
  expect(normal).not.toHaveBeenCalled()
})

test("an unsupported linked machine never falls back to a normal chat or the hub", async () => {
  const { chats, normal } = await setup()
  expect(screen.getByTestId("start-incognito")).toBeEnabled()
  await press("pick-machine")
  await press(`machine-${REMOTE.id}`)
  expect(screen.getByText(UNAVAILABLE)).toBeOnTheScreen()
  expect(screen.getByTestId("start-incognito")).toBeDisabled()
  await press("start-incognito")
  expect(chats.getState()).toEqual({})
  expect(normal).not.toHaveBeenCalled()
})

test("a linked chat stays on its machine when support disappears", async () => {
  const { chats, normal, view, show } = await setup()
  const support = jest.spyOn(chats, "available").mockResolvedValue(true)
  await press("pick-machine")
  await press(`machine-${REMOTE.id}`)
  await press("start-incognito")
  await type(SECRET)
  expect(Object.values(chats.getState())[0]).toMatchObject({ node: REMOTE.id, cwd: ROOT, draft: SECRET })
  await view.unmount()
  support.mockRestore()
  await show()
  await press("resume-incognito")
  expect(screen.getByText(UNAVAILABLE)).toBeOnTheScreen()
  expect(screen.getByTestId("incognito-send")).toBeDisabled()
  expect(screen.queryByTestId("start-session")).toBeNull()
  expect(normal).not.toHaveBeenCalled()
})

test.each(["prompt", "share", "incognito"])("a %s link cannot open or populate a private chat", async key => {
  mockParams = { [key]: key === "share" ? handOff({ text: SECRET, attachments: [] }) : SECRET }
  await setup()
  expect(screen.queryByTestId("start-incognito")).toBeNull()
  expect(screen.queryByTestId("incognito-question")).toBeNull()
})

test("Back keeps the selected worktree, model, reply and draft in memory until discard", async () => {
  const { view, show, chats, normal, store, listeners, message, sent } = await setup()
  await press("pick-worktree")
  await press("worktree-feature")
  await press("pick-model")
  await press(`model-${MODEL}`)
  await press("start-incognito")
  expect(screen.getByText(DISCLOSURE, { exact: false })).toBeOnTheScreen()
  await type(SECRET)
  await press("incognito-send")
  await act(() => listeners.dispatch("open", {}))
  expect(sent).toEqual([expect.objectContaining({ cwd: FEATURE, model: MODEL, question: SECRET })])
  await message({ type: "text", text: "partial" })
  expect(screen.getByText("partial")).toBeOnTheScreen()
  await type(FOLLOW_UP)
  await view.unmount()
  await message({ type: "done", answer: REPLY })
  await show()
  expect(screen.queryByText(SECRET)).toBeNull()
  await press("resume-incognito")
  expect(screen.getByText(SECRET)).toBeOnTheScreen()
  expect(screen.getByText("private")).toBeOnTheScreen()
  expect(screen.queryByRole("link")).toBeNull()
  expect(screen.getByDisplayValue(FOLLOW_UP)).toBeOnTheScreen()
  await fireEvent.press(screen.getByLabelText("Copy reply"))
  expect(setStringAsync).toHaveBeenCalledWith(REPLY)
  await press("incognito-send")
  await act(() => listeners.dispatch("open", {}))
  expect(sent.at(-1)).toMatchObject({ question: FOLLOW_UP, history: [{ question: SECRET, answer: REPLY }] })
  await press("incognito-stop")
  expect(screen.getByText("Stopped")).toBeOnTheScreen()
  expect(normal).not.toHaveBeenCalled()
  expect(JSON.stringify(store.getState())).not.toContain(SECRET)
  expect(Object.values(chats.getState())[0].node).toBe(SELF_NODE)
  const alert = jest.spyOn(Alert, "alert").mockImplementation(() => {})
  await press("discard-incognito")
  expect(mockLeave).not.toHaveBeenCalled()
  await act(() => alert.mock.calls[0][2]?.at(-1)?.onPress?.())
  expect(chats.getState()).toEqual({})
  expect(mockLeave).toHaveBeenCalled()
})

test("permissions show the tool and full request before a one-time grant, and allow immediate denial", async () => {
  const { message, sent, listeners } = await setup()
  await press("start-incognito")
  await type(SECRET)
  await press("incognito-send")
  await act(() => listeners.dispatch("open", {}))
  await message({ type: "tool", name: "file_read" })
  expect(screen.getByText("file_read")).toBeOnTheScreen()
  const ask = { type: "permission", id: "first", tool: "file_read", detail: "Read README" }
  await message(ask)
  await fireEvent.press(screen.getByText("Review file_read"))
  expect(screen.getByText(ask.detail)).toBeOnTheScreen()
  expect(screen.getByRole("button", { name: "Allow once" })).toBeDisabled()
  const body = screen.getByTestId("sheet-body")
  await fireEvent(body, "layout", { nativeEvent: { layout: { height: 300 } } })
  await fireEvent(body, "contentSizeChange", 320, 200)
  await fireEvent.press(screen.getByText("Allow once"))
  await message({ ...ask, id: "second" })
  await fireEvent.press(screen.getByText("Review file_read"))
  await fireEvent.press(screen.getByText("Deny"))
  expect(sent.slice(1)).toEqual([{ type: "permission", id: ask.id, allow: true }, { type: "permission", id: "second", allow: false }])
})
