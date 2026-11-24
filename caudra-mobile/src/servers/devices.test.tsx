import { afterEach, expect, jest, test } from "@jest/globals"
import { Alert, type AlertButton } from "react-native"
import { act, fireEvent, render, screen, within } from "@testing-library/react-native"

import type { Device } from "@/devices/api"
import { NOT_SAVED, UNSAVED_SIGN_OUTS } from "@/devices/text"
import { nodeIdSchema } from "@/lib/node"
import { lastRouteLabel, ROUTE_PATHS, routeLabel, routesLabel, TRANSPORTS, type Route } from "@/lib/route"
import { NO_LINKING, PROCESS_KINDS, type LinkedNode, type NodeInstance } from "@/nodes/api"
import { OFFLINE, ONLINE, StoreContext, type AppState, type AppStore, type NodeListing, type ServerInfo } from "@/store"
import { Devices, NO_DEVICES, SIGN_OUT_DEVICE_DETAIL, signOutTitle, THIS_DEVICE } from "~/servers/devices"
import { HUB, NO_LINKED_MACHINES, SHARED_NAME, USE_HOST_NAME } from "~/servers/linked-machines"
import { SIGN_OUT } from "~/servers/sign-out"
import { quietStore } from "~/test/quiet-store"

const CANCEL = "Cancel"
const SEEN = "2026-11-19T09:00:00Z"
const PHONE: Device = { id: "phone", label: "Pixel 9", created_at: SEEN, last_seen: SEEN, expires_at: SEEN, current: true, unsaved_sign_out: null, push: null }
const LAPTOP: Device = { ...PHONE, id: "laptop", label: "Firefox on Linux", current: false, push: "push.example" }
const TABLET: Device = { ...PHONE, id: "tablet", label: "Old tablet", current: false, unsaved_sign_out: "file_kept" }
const LAN_TCP: Route = { path: "lan", transport: "tcp", protocol: "h2", since: 0 }
const RELAY_QUIC: Route = { path: "relay", transport: "quic", protocol: "h3", since: 0 }
const UNAVAILABLE_REASON = "Set link = true under [experimental]."
const INSTANCE: NodeInstance = {
  instance: "tui", process_kind: "tui", pid: 1, app_version: "1", linked_at: 0, route: LAN_TCP,
  policy: { revision: 1, paused: false, allow_new_sessions: true, max_permission_mode: "ask", services: [], roots: [] },
}
const WORK_LAPTOP: LinkedNode = {
  id: nodeIdSchema.parse("a".repeat(43)), label: "work-laptop", kind: "remote", online: true, instances: [INSTANCE, { ...INSTANCE, instance: "headless", process_kind: "headless", route: RELAY_QUIC }],
  sessions: { total: 0, offline: 0 }, scopes: [], created_at: 0, last_seen: 0, revoked_at: null,
}
const DESKTOP: LinkedNode = { ...WORK_LAPTOP, id: nodeIdSchema.parse("b".repeat(43)), label: "desktop", online: false, instances: [] }
const HOST = "dev-box"
const HUB_NAME = "Studio"
const INFO: ServerInfo = { version: "1", pid: 1, started_at: SEEN, ephemeral: false, host: HOST, name: HOST }
const REFUSAL = "The name is too long."

jest.mock("react-native-safe-area-context", () => ({ useSafeAreaInsets: () => ({ top: 0, bottom: 0, left: 0, right: 0 }) }))

afterEach(() => { jest.restoreAllMocks() })

function answerAlert(text: string) {
  return jest.spyOn(Alert, "alert").mockImplementation((_title, _message, buttons?: AlertButton[]) => buttons?.find((button) => button.text === text)?.onPress?.())
}

async function show(devices: Device[], nodeListing: NodeListing = { kind: "listed", nodes: [] }): Promise<AppStore> {
  const store = quietStore()
  const refreshDevices = jest.fn<AppState["refreshDevices"]>(async () => store.setState({ devices }))
  const refreshNodes = jest.fn<AppState["refreshNodes"]>(async () => store.setState({ nodeListing }))
  store.setState({
    info: INFO,
    refreshDevices,
    refreshNodes,
    signOutDevice: jest.fn<AppState["signOutDevice"]>(async () => {}),
    renameHub: jest.fn<AppState["renameHub"]>(async (label) => {
      store.setState({ info: { ...INFO, name: label ?? HOST } })
      return true
    }),
    renameNode: jest.fn<AppState["renameNode"]>(async () => true),
  })
  await render(
    <StoreContext value={store}>
      <Devices />
    </StoreContext>
  )
  return store
}

test("lists the server's devices fresh, marks this phone, and offers Sign out only for the others", async () => {
  const store = await show([PHONE, LAPTOP])
  expect(store.getState().refreshDevices).toHaveBeenCalledTimes(1)
  expect(screen.getByText(PHONE.label)).toBeOnTheScreen()
  expect(screen.getByText(LAPTOP.label)).toBeOnTheScreen()
  expect(screen.getByTestId("this-device")).toHaveTextContent(THIS_DEVICE)
  await fireEvent.press(screen.getByTestId(`device-more-${PHONE.id}`))
  expect(screen.queryByTestId(`device-sign-out-${PHONE.id}`)).toBeNull()
  await fireEvent.press(screen.getByTestId(`device-more-${LAPTOP.id}`))
  expect(screen.getByTestId(`device-sign-out-${LAPTOP.id}`)).toBeOnTheScreen()
})

test("a server with no devices listed says so", async () => {
  await show([])
  expect(screen.getByText(NO_DEVICES)).toBeOnTheScreen()
})

test("signing out another device asks first, and Cancel keeps it signed in", async () => {
  const store = await show([PHONE, LAPTOP])
  const alert = answerAlert(CANCEL)
  await fireEvent.press(screen.getByTestId(`device-more-${LAPTOP.id}`))
  await fireEvent.press(screen.getByTestId(`device-sign-out-${LAPTOP.id}`))
  expect(alert).toHaveBeenCalledWith(signOutTitle(LAPTOP.label), SIGN_OUT_DEVICE_DETAIL, expect.any(Array))
  expect(store.getState().signOutDevice).not.toHaveBeenCalled()
})

test("confirming signs that device out", async () => {
  const store = await show([PHONE, LAPTOP])
  answerAlert(SIGN_OUT)
  await fireEvent.press(screen.getByTestId(`device-more-${LAPTOP.id}`))
  await fireEvent.press(screen.getByTestId(`device-sign-out-${LAPTOP.id}`))
  expect(store.getState().signOutDevice).toHaveBeenCalledWith(LAPTOP.id)
})

test("a sign-out the server could not save says so and retries without asking again", async () => {
  const store = await show([PHONE, TABLET])
  const alert = jest.spyOn(Alert, "alert")
  expect(screen.getByText(NOT_SAVED)).toBeOnTheScreen()
  expect(screen.getByText(UNSAVED_SIGN_OUTS.file_kept)).toBeOnTheScreen()
  await fireEvent.press(screen.getByTestId(`device-retry-${TABLET.id}`))
  expect(alert).not.toHaveBeenCalled()
  expect(store.getState().signOutDevice).toHaveBeenCalledWith(TABLET.id)
})

test("an online device shows each route it holds open, and an offline one how it last came", async () => {
  await show([{ ...PHONE, routes: [RELAY_QUIC] }, { ...LAPTOP, routes: [LAN_TCP, RELAY_QUIC], last_route: LAN_TCP }, { ...PHONE, id: "old", current: false, routes: [], last_route: RELAY_QUIC }])
  const pills = screen.getAllByTestId("device-routes")
  expect(pills).toHaveLength(2)
  expect(pills[0]).toHaveTextContent(routesLabel([RELAY_QUIC]))
  expect(pills[1]).toHaveTextContent(routesLabel([LAN_TCP, RELAY_QUIC]))
  expect(screen.getAllByText(lastRouteLabel(RELAY_QUIC), { exact: false })).toHaveLength(1)
})

test("a sign-out the server could not save shows no route", async () => {
  await show([{ ...TABLET, routes: [LAN_TCP], last_route: LAN_TCP }])
  expect(screen.queryByTestId("device-routes")).toBeNull()
  expect(screen.queryByText(lastRouteLabel(LAN_TCP), { exact: false })).toBeNull()
})

test("linked machines list fresh with their state and each online process's route", async () => {
  const store = await show([PHONE], { kind: "listed", nodes: [WORK_LAPTOP, DESKTOP] })
  expect(store.getState().refreshNodes).toHaveBeenCalledTimes(1)
  const laptop = screen.getByTestId(`node-${WORK_LAPTOP.id}`)
  expect(laptop).toHaveTextContent(WORK_LAPTOP.label, { exact: false })
  expect(laptop).toHaveTextContent(ONLINE, { exact: false })
  const instances = screen.getAllByTestId("node-instance")
  expect(instances).toHaveLength(2)
  expect(instances[0]).toHaveTextContent(`${PROCESS_KINDS.tui}${routeLabel(LAN_TCP)}`)
  const routes = screen.getAllByTestId("instance-route")
  expect(routes).toHaveLength(2)
  expect(routes[0]).toHaveTextContent(routeLabel(LAN_TCP))
  expect(routes[1]).toHaveTextContent(routeLabel(RELAY_QUIC))
  expect(screen.getByTestId(`node-${DESKTOP.id}`)).toHaveTextContent(`${DESKTOP.label}${OFFLINE}`)
})

test("the server's own processes fold into its row, with no row of their own", async () => {
  const unix: Route = { path: "local", transport: "unix", protocol: "http/1.1", since: 0 }
  const local: LinkedNode = { ...WORK_LAPTOP, kind: "local", instances: [{ ...INSTANCE, route: unix }, { ...INSTANCE, instance: "second", route: unix }], sessions: { total: 3, offline: 0 } }
  await show([PHONE], { kind: "listed", nodes: [local] })
  expect(screen.queryByTestId(`node-${local.id}`)).toBeNull()
  expect(screen.getByTestId("hub-processes")).toHaveTextContent("2 processes · 3 sessions")
  expect(screen.getByTestId("hub-route")).toHaveTextContent(TRANSPORTS.unix)
  expect(screen.getByTestId("node-hub")).not.toHaveTextContent(ROUTE_PATHS.local, { exact: false })
  expect(screen.getByText(NO_LINKED_MACHINES)).toBeOnTheScreen()
})

test.each<[string, NodeListing, string]>([
  ["no machine is linked", { kind: "listed", nodes: [] }, NO_LINKED_MACHINES],
  ["the server links none now", { kind: "unavailable", reason: UNAVAILABLE_REASON }, `${NO_LINKING} ${UNAVAILABLE_REASON}`],
])("when %s the section says so", async (_case, listing, text) => {
  await show([PHONE], listing)
  expect(screen.getByText(text)).toBeOnTheScreen()
  expect(screen.queryByTestId("node-instance")).toBeNull()
})

test("the server comes first as the hub, and Save renames it for every device", async () => {
  const store = await show([PHONE], { kind: "listed", nodes: [WORK_LAPTOP] })
  const hub = screen.getByTestId("node-hub")
  expect(hub).toHaveTextContent(`${HOST}${HUB}`)
  await fireEvent.press(screen.getByLabelText(`Rename ${HOST}`))
  expect(screen.getByText(SHARED_NAME)).toBeOnTheScreen()
  expect(screen.queryByTestId("hub-name-reset")).toBeNull()

  await fireEvent.changeText(screen.getByTestId("hub-name-input"), ` ${HUB_NAME} `)
  await fireEvent.press(screen.getByTestId("hub-name-save"))

  expect(store.getState().renameHub).toHaveBeenCalledWith(HUB_NAME)
  expect(screen.queryByTestId("rename-hub")).toBeNull()
  expect(screen.getByTestId("node-hub")).toHaveTextContent(HUB_NAME, { exact: false })
})

test("a renamed hub offers its host name back", async () => {
  const store = await show([PHONE])
  await act(() => store.setState({ info: { ...INFO, name: HUB_NAME } }))
  await fireEvent.press(screen.getByLabelText(`Rename ${HUB_NAME}`))
  await fireEvent.press(screen.getByText(USE_HOST_NAME))
  expect(store.getState().renameHub).toHaveBeenCalledWith(null)
  expect(screen.getByTestId("node-hub")).toHaveTextContent(HOST, { exact: false })
})

test("a paired machine can be renamed, and a revoked one cannot", async () => {
  const revoked = { ...WORK_LAPTOP, id: nodeIdSchema.parse("c".repeat(43)), label: "old-laptop", revoked_at: 1 }
  const store = await show([PHONE], { kind: "listed", nodes: [WORK_LAPTOP, revoked] })
  expect(screen.queryByLabelText(`Rename ${revoked.label}`)).toBeNull()

  await fireEvent.press(screen.getByLabelText(`Rename ${WORK_LAPTOP.label}`))
  await fireEvent.changeText(screen.getByTestId("node-name-input"), "build-box")
  await fireEvent.press(screen.getByTestId("node-name-save"))

  expect(store.getState().renameNode).toHaveBeenCalledWith(WORK_LAPTOP.id, "build-box")
  expect(screen.queryByTestId(`rename-node-${WORK_LAPTOP.id}`)).toBeNull()
})

test("a name the hub refuses keeps the sheet open and says why", async () => {
  const store = await show([PHONE], { kind: "listed", nodes: [WORK_LAPTOP] })
  const refuse = jest.fn<AppState["renameNode"]>(async () => {
    store.setState({ nodesError: REFUSAL })
    return false
  })
  await act(() => store.setState({ renameNode: refuse }))
  await fireEvent.press(screen.getByLabelText(`Rename ${WORK_LAPTOP.label}`))
  await fireEvent.changeText(screen.getByTestId("node-name-input"), "build-box")
  await fireEvent.press(screen.getByTestId("node-name-save"))

  expect(screen.getByTestId(`rename-node-${WORK_LAPTOP.id}`)).toBeOnTheScreen()
  expect(within(screen.getByTestId(`rename-node-${WORK_LAPTOP.id}`)).getByRole("alert")).toHaveTextContent(REFUSAL)
})
