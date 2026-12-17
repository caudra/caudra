import { afterEach, beforeEach, expect, jest, test } from "@jest/globals"
import { useState, type ComponentType } from "react"
import { Text } from "react-native"
import { act, fireEvent, screen } from "@testing-library/react-native"
import { router, Stack } from "expo-router"

import type { ListedSession } from "@/sessions/api"
import { StoreContext } from "@/store"
import { EdgeNavigation } from "~/navigation/edge-navigation"
import { TERMINALS } from "~/navigation/switcher"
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
  const [open, setOpen] = useState(true)
  return <>
    {!open && <Text>{CLOSED}</Text>}
    <EdgeNavigation connection={CONNECTION} sessionId={sessionId} visible={open} show={setOpen} />
  </>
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

function gesture(side: "left" | "right") {
  const handle = screen.getByTestId(`edge-${side}`)
  return (event: string, inward: number, up: number, fingers = 1) => fireEvent(handle, `responder${event}`, {
    nativeEvent: { pageX: side === "left" ? 5 + inward : 395 - inward, pageY: 400 - up, touches: Array(fingers).fill({}) },
  })
}

test.each(["left", "right"] as const)("up then inward from the %s edge opens only on release", async (side) => {
  const stack = await edges()
  const touch = gesture(side)
  await touch("Grant", 0, 0)
  await touch("Move", 3, 40)
  await touch("Move", 65, 40)
  expect(screen.queryByTestId("switcher")).toBeNull()
  expect(stack()).toEqual(["index"])
  await touch("Release", 65, 40, 0)
  if (side === "left") expect(screen.getByRole("tab", { name: "Sessions" })).toBeSelected()
  else expect(stack()).toEqual(["index", "terminals"])
})

test("straight swipes, downward starts, reversals, interruptions and second fingers do not open the switcher", async () => {
  await edges()
  const touch = gesture("left")
  for (const [firstX, firstY, lastX, lastY] of [[35, 0, 90, 50], [0, -30, 65, 40], [0, 40, 0, 80], [0, 40, 10, 40]]) {
    await touch("Grant", 0, 0)
    await touch("Move", firstX, firstY)
    if (lastX === 10) await touch("Move", 65, 40)
    await touch("Release", lastX, lastY, 0)
    expect(screen.queryByTestId("switcher")).toBeNull()
  }
  for (const event of ["Terminate", "Start"]) {
    await touch("Grant", 0, 0)
    await touch("Move", 0, 40)
    await touch(event, 0, 40, 2)
    await touch("Release", 65, 40, 0)
    expect(screen.queryByTestId("switcher")).toBeNull()
  }
})
