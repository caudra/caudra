import { afterEach, beforeEach, expect, jest, test } from "@jest/globals"
import { useState, type ComponentType } from "react"
import { Dimensions, Text } from "react-native"
import { act, fireEvent, screen } from "@testing-library/react-native"
import { router, Stack } from "expo-router"

import type { ListedSession } from "@/sessions/api"
import { StoreContext } from "@/store"
import { EdgeNavigation } from "~/navigation/edge-navigation"
import { TERMINALS, type SwitcherTab } from "~/navigation/switcher"
import type { ServerConnection } from "~/servers/connection"
import { quietStore } from "~/test/quiet-store"

const SESSION: ListedSession = { id: "live", cwd: "/repo", title: "Ship the release", name: "live" }
const CONNECTION = { reconnect: async () => undefined, groupedSessions: async () => ({ sessions: [], nextCursor: null }) } as unknown as ServerConnection
const CLOSED = "closed"
const CHAT = "chat"
const TERMINAL_LIST = "terminal list"
const CLOSE = "Close"

interface RootState {
  routes: { state?: { routes: { name: string }[] } }[]
}

interface RouterTesting {
  renderRouter(routes: Record<string, ComponentType>): Promise<{ getRouterState(): RootState | undefined }>
}

const { renderRouter } = jest.requireActual<RouterTesting>("expo-router/testing-library")

jest.mock("~/servers/use-server-name", () => ({ useServerName: () => "Studio" }))

function Host({ sessionId }: { sessionId?: string }) {
  const [tab, show] = useState<SwitcherTab | null>("Sessions")
  return <EdgeNavigation connection={CONNECTION} sessionId={sessionId} tab={tab} show={show}>
    {!tab && <Text>{CLOSED}</Text>}
  </EdgeNavigation>
}

async function show(sessionId?: string) {
  const store = quietStore()
  store.setState({ listed: [SESSION] })
  const app = await renderRouter({
    _layout: () => <StoreContext value={store}><Stack /></StoreContext>,
    index: () => <Host sessionId={sessionId} />,
    terminals: () => <Text>{TERMINAL_LIST}</Text>,
    "n/[node]/s/[session]": () => <Text>{CHAT}</Text>,
  })
  return () => app.getRouterState()?.routes[0]?.state?.routes.map((route) => route.name)
}

beforeEach(() => { jest.useFakeTimers() })
afterEach(async () => {
  await act(() => jest.runOnlyPendingTimers())
  jest.useRealTimers()
})

test("the sheet opens on Sessions with Projects a tab away", async () => {
  await show()
  expect(screen.getByRole("tab", { name: "Sessions" })).toBeSelected()
  expect(screen.getByTestId(`session-${SESSION.id}`)).toBeOnTheScreen()

  await fireEvent.press(screen.getByRole("tab", { name: "Projects" }))
  expect(screen.getByRole("tab", { name: "Projects" })).toBeSelected()
  expect(screen.getByLabelText("Search projects and branches")).toBeOnTheScreen()
})

test("a session opens its chat on the usual route and closes the sheet, so Back returns to the screen beneath", async () => {
  const stack = await show()
  await fireEvent.press(screen.getByTestId(`session-${SESSION.id}`))
  expect(screen.getByText(CHAT)).toBeOnTheScreen()
  expect(stack()).toEqual(["index", "n/[node]/s/[session]"])

  await act(async () => router.back())
  expect(screen.getByText(CLOSED)).toBeOnTheScreen()
  expect(screen.queryByTestId("switcher")).toBeNull()
})

test("choosing the current chat closes the sheet without pushing a duplicate", async () => {
  const stack = await show(SESSION.id)
  await fireEvent.press(screen.getByTestId(`session-${SESSION.id}`))
  expect(screen.getByText(CLOSED)).toBeOnTheScreen()
  expect(stack()).toEqual(["index"])
})

test("Terminals opens the terminal list and closes the sheet", async () => {
  const stack = await show()
  await fireEvent.press(screen.getByRole("button", { name: TERMINALS }))
  expect(screen.getByText(TERMINAL_LIST)).toBeOnTheScreen()
  expect(stack()).toEqual(["index", "terminals"])
  expect(screen.queryByTestId("switcher")).toBeNull()
})

test("Close closes the sheet without leaving the screen", async () => {
  const stack = await show()
  await fireEvent.press(screen.getByRole("button", { name: CLOSE }))
  expect(screen.getByText(CLOSED)).toBeOnTheScreen()
  expect(stack()).toEqual(["index"])
})

test("Back closes the sheet without leaving the screen", async () => {
  const stack = await show()
  let sheet = screen.getByTestId("switcher").parent
  while (sheet && sheet.props.onRequestClose === undefined) sheet = sheet.parent
  await fireEvent(sheet!, "requestClose")
  expect(screen.getByText(CLOSED)).toBeOnTheScreen()
  expect(stack()).toEqual(["index"])
})

async function edges() {
  const stack = await show()
  await fireEvent.press(screen.getByRole("button", { name: CLOSE }))
  return stack
}

type Touch = { numberOfTouches: number; changedTouches: { x: number; y: number }[] }
type Events = Record<"onTouchesDown" | "onTouchesMove" | "onTouchesUp", (event: Touch) => void> & {
  onFinalize: (event: { canceled: boolean }) => void
}
let mockGesture: Events
const mockTap = jest.fn()
const mockActivate = jest.fn()
jest.mock("~/terminal/use-terminal-keys", () => ({ useKeyTap: () => mockTap }))
jest.mock("react-native-gesture-handler", () => ({
  GestureHandlerRootView: require("react-native").View,
  GestureDetector: require("react-native").View,
  useManualGesture: (events: Events) => { mockGesture = events },
  GestureStateManager: {
    activate: () => mockActivate(),
    fail: () => mockGesture.onFinalize({ canceled: true }),
    deactivate: () => mockGesture.onFinalize({ canceled: false }),
  },
}))

function gesture(x: number, y: number) {
  mockTap.mockClear()
  mockActivate.mockClear()
  return (event: keyof Omit<Events, "onFinalize">, dx = 0, dy = 0, fingers = 1) => act(async () => {
    mockGesture[event]({ numberOfTouches: fingers, changedTouches: [{ x: x + dx, y: y + dy }] })
    jest.runAllTicks()
  })
}

const right = Dimensions.get("window").width - 4

test.each([
  ["Sessions", 4, 90, 65, -40],
  ["Projects", 4, 590, 65, 40],
  [TERMINALS, right, 720, -65, -40],
] as const)("%s gives feedback once after the turn and opens on release", async (target, x, y, dx, dy) => {
  const stack = await edges()
  const touch = gesture(x, y)
  await touch("onTouchesDown")
  await touch("onTouchesMove", 1, dy)
  expect(mockActivate).not.toHaveBeenCalled()
  expect(mockTap).not.toHaveBeenCalled()
  await touch("onTouchesMove", dx, dy)
  await touch("onTouchesMove", dx, dy)
  expect(mockActivate).toHaveBeenCalledTimes(1)
  expect(mockTap).toHaveBeenCalledTimes(1)
  expect(screen.getByTestId("edge-hint")).toHaveTextContent(target)
  expect(screen.queryByTestId("switcher")).toBeNull()
  expect(stack()).toEqual(["index"])
  await touch("onTouchesUp", dx, dy, 0)
  expect(screen.queryByTestId("edge-hint")).toBeNull()
  if (target === TERMINALS) expect(stack()).toEqual(["index", "terminals"])
  else expect(screen.getByRole("tab", { name: target })).toBeSelected()
})

test("Back, scrolling, off-edge starts and down then left stay with the screen", async () => {
  const stack = await edges()
  for (const [x, firstX, firstY, dx, dy] of [[4, 35, 0, 90, -50], [4, 0, -40, 0, -80], [90, 0, -40, 65, -40], [right, 0, 40, -65, 40]]) {
    const touch = gesture(x, 100)
    await touch("onTouchesDown")
    await touch("onTouchesMove", firstX, firstY)
    await touch("onTouchesMove", dx, dy)
    await touch("onTouchesUp", dx, dy, 0)
    expect(mockActivate).not.toHaveBeenCalled()
    expect(mockTap).not.toHaveBeenCalled()
  }
  expect(screen.queryByTestId("switcher")).toBeNull()
  expect(stack()).toEqual(["index"])
})

test("retraction, cancellation and another finger clear feedback without navigation", async () => {
  await edges()
  for (const end of ["retract", "cancel", "second"]) {
    const touch = gesture(4, 300)
    await touch("onTouchesDown")
    await touch("onTouchesMove", 0, -40)
    await touch("onTouchesMove", 70, -40)
    if (end === "retract") await touch("onTouchesUp", 10, -40, 0)
    else if (end === "cancel") await act(async () => { mockGesture.onFinalize({ canceled: true }); jest.runAllTicks() })
    else await touch("onTouchesDown", 30, 0, 2)
    expect(screen.queryByTestId("edge-hint")).toBeNull()
    expect(screen.queryByTestId("switcher")).toBeNull()
  }
})
