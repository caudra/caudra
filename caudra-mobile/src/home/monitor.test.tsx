import { expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen } from "@testing-library/react-native"
import { router } from "expo-router"
import { RefreshControl } from "react-native"

import { SELF_NODE } from "@/lib/node"
import type { ListedSession } from "@/sessions/api"
import { StoreContext, type AppState } from "@/store"
import { Monitor } from "~/home/monitor"
import { chatHref } from "~/navigation/routes"
import { receiptHref } from "~/receipt/link"
import { quietStore } from "~/test/quiet-store"

const NOW = Date.UTC(2026, 11, 12)
const REPLY: ListedSession = { id: "reply", name: "reply", title: "Update dependencies", cwd: "/app", updatedAt: new Date(NOW).toISOString(), lastReply: "Tests passed." }

jest.mock("expo-router", () => ({ router: { push: jest.fn() }, useFocusEffect: () => undefined }))
jest.mock("~/servers/use-server-name", () => ({ useServerName: () => "Studio" }))

async function show(state: Partial<AppState>) {
  const store = quietStore()
  const reconnect = jest.fn(async () => undefined)
  const onWorkspace = jest.fn<(filter: string) => void>()
  store.setState(state)
  await render(
    <StoreContext value={store}>
      <Monitor connection={{ reconnect }} onWorkspace={onWorkspace} />
    </StoreContext>
  )
  return { store, reconnect, onWorkspace }
}

test("Home prioritizes decisions, includes pinned work once and moves a read finish to Resume", async () => {
  const { store } = await show({
    listed: [
      REPLY,
      { ...REPLY, id: "build", pinned: true },
      { ...REPLY, id: "deploy" },
      { ...REPLY, id: "docs" },
      { ...REPLY, id: "old", archivedAt: NOW / 1000 },
    ],
    statuses: {
      build: { session: "build", state: "working", subagents: [], more: 0, holder: "server" },
      deploy: { session: "deploy", state: { blocked: "permission" }, subagents: [], more: 0, holder: "server" },
    },
    looked: { since: NOW - 1, at: { docs: NOW } },
  })

  expect(screen.getAllByRole("header").map((title) => title.props.children)).toEqual(["Needs you", "Running", "Recent finishes", "Resume"])
  expect(screen.getAllByTestId(/^session-/).map((row) => row.props.testID)).toEqual(["session-deploy", "session-build", "session-reply", "session-docs"])
  expect(screen.getByTestId("blocker-deploy")).toBeOnTheScreen()
  await fireEvent.press(screen.getByTestId("receipt-reply"))
  expect(router.push).toHaveBeenLastCalledWith(receiptHref(SELF_NODE, REPLY.id))

  await act(async () => store.setState({ looked: { since: NOW - 1, at: { docs: NOW, reply: NOW } } }))
  expect(screen.queryByText("Recent finishes")).toBeNull()
  await fireEvent.press(screen.getByTestId("session-reply"))
  expect(router.push).toHaveBeenLastCalledWith(chatHref(SELF_NODE, REPLY.id))
})

test("decisions stay above running terminals and finished work", async () => {
  await show({
    listed: [REPLY, { ...REPLY, id: "deploy" }],
    statuses: { deploy: { session: "deploy", state: { blocked: "permission" }, subagents: [], more: 0, holder: "server" } },
    terminals: [{ id: 1, command: null, cwd: "/app", exited: false }],
    looked: { since: NOW - 1, at: {} },
  })
  expect(screen.getAllByRole("header").map((title) => title.props.children)).toEqual(["Needs you", "Terminals", "Recent finishes"])
  expect(screen.getByTestId("home-terminals")).toBeOnTheScreen()
  expect(screen.getByText("Show all")).toBeOnTheScreen()
})

test("a long queue leaves room for Resume and Show all opens Workspace", async () => {
  const queue = ["a", "b", "c", "d"].map((id) => ({ ...REPLY, id }))
  const { onWorkspace } = await show({ listed: [...queue, REPLY], looked: { since: NOW - 1, at: { reply: NOW } } })

  expect(screen.getByText("3 of 4")).toBeOnTheScreen()
  expect(screen.queryByTestId("session-d")).toBeNull()
  expect(screen.getByTestId("session-reply")).toBeOnTheScreen()
  await fireEvent.press(screen.getByText("Show all"))
  expect(onWorkspace).toHaveBeenCalledWith("finished")
})

test("a cold start keeps saved sessions available until the live list replaces them", async () => {
  const refreshSessions = jest.fn<AppState["refreshSessions"]>(async () => undefined)
  const { store, reconnect } = await show({
    connection: "online",
    refreshSessions,
    refreshLooked: async () => undefined,
    refreshNotifications: async () => undefined,
    savedCopy: { listed: [REPLY], savedAt: NOW, transcripts: [] },
  })
  expect(refreshSessions).toHaveBeenCalledTimes(1)
  expect(screen.getByTestId("sessions")).toBeOnTheScreen()
  expect(screen.getByTestId("saved-copy")).toBeOnTheScreen()
  expect(screen.getByTestId("session-reply")).toBeOnTheScreen()

  await act(async () => store.setState({ listed: [], statusLive: false }))
  expect(screen.queryByTestId("saved-copy")).toBeNull()
  expect(screen.queryByTestId("session-reply")).toBeNull()
  expect(screen.getByTestId("status-stale")).toBeOnTheScreen()
  expect(screen.getByTestId("start-first-session")).toBeOnTheScreen()
  const { latestRef } = RefreshControl as typeof RefreshControl & { latestRef: RefreshControl }
  await act(async () => { await latestRef.props.onRefresh!() })
  expect(reconnect).toHaveBeenCalledTimes(1)
  expect(refreshSessions).toHaveBeenCalledTimes(2)
})
