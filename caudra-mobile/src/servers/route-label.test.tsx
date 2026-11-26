import { afterEach, expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen } from "@testing-library/react-native"
import { createStore } from "zustand/vanilla"

import { socketTransports } from "~/servers/quic"
import { DIRECT_VIA, ROUTE_PATHS, ROUTE_SEPARATOR, TRANSPORTS } from "@/lib/route"
import { PROTOCOLS, REACH_TEXT, type Route } from "~/servers/route"
import { RouteLabel } from "~/servers/route-label"

const HOME_LAN = "http://192.168.1.20:22837"
const HOME_TAILNET = "http://100.64.0.2:22837"
const RELAY_HOST = "quiet-otter.d.caudra.net"
const RELAY_URL = `https://${RELAY_HOST}`
const ROUTE_LABEL = "route-label"
const ROUTE_SHEET = "route-sheet"

jest.mock("react-native-safe-area-context", () => require("react-native-safe-area-context/jest/mock").default)

afterEach(() => {
  socketTransports.setState({}, true)
})

async function showLabel(route: Route | null, nearbyHost: string | null = null, reconnect: () => Promise<void> = async () => undefined) {
  const store = createStore<Route | null>(() => route)
  await render(<RouteLabel connection={{ route: store, nearbyHost: createStore<string | null>(() => nearbyHost), reconnect }} />)
  return store
}

test("before the app picked an address it shows no label", async () => {
  await showLabel(null)
  expect(screen.queryByTestId(ROUTE_LABEL)).toBeNull()
})

test("on the home network the label reads LAN, and its sheet shows the address, WebSocket, and that the route is the closest", async () => {
  await showLabel({ url: HOME_LAN, kind: "direct", reach: "closest" })
  expect(screen.getByTestId(ROUTE_LABEL)).toHaveTextContent(ROUTE_PATHS.lan)

  await fireEvent.press(screen.getByTestId(ROUTE_LABEL))

  const sheet = screen.getByTestId(ROUTE_SHEET)
  expect(sheet).toHaveTextContent(HOME_LAN, { exact: false })
  expect(sheet).toHaveTextContent(PROTOCOLS.websocket, { exact: false })
  expect(screen.getByTestId("route-reach")).toHaveTextContent(REACH_TEXT.closest)
})

test("through the relay over QUIC the label says so, and the sheet follows the look for a closer route", async () => {
  socketTransports.setState({ [RELAY_HOST]: "quic" })
  const route = await showLabel({ url: RELAY_URL, kind: "connect", reach: "checking" })
  expect(screen.getByTestId(ROUTE_LABEL)).toHaveTextContent(`${ROUTE_PATHS.relay}${ROUTE_SEPARATOR}${TRANSPORTS.quic}`)

  await fireEvent.press(screen.getByTestId(ROUTE_LABEL))
  expect(screen.getByTestId(ROUTE_SHEET)).toHaveTextContent(PROTOCOLS.quic, { exact: false })
  expect(screen.getByTestId("route-reach")).toHaveTextContent(REACH_TEXT.checking)

  await act(() => route.setState({ url: RELAY_URL, kind: "connect", reach: "relay-only" }, true))
  expect(screen.getByTestId("route-reach")).toHaveTextContent(REACH_TEXT["relay-only"])
})

test("sockets through a hole punched past the relay read Direct · QUIC, and the sheet says the hole was punched", async () => {
  socketTransports.setState({ [RELAY_HOST]: "punched" })
  await showLabel({ url: RELAY_URL, kind: "connect", reach: "relay-only" })
  expect(screen.getByTestId(ROUTE_LABEL)).toHaveTextContent(`${ROUTE_PATHS.direct}${ROUTE_SEPARATOR}${TRANSPORTS.quic}`)

  await fireEvent.press(screen.getByTestId(ROUTE_LABEL))

  const sheet = screen.getByTestId(ROUTE_SHEET)
  expect(sheet).toHaveTextContent(DIRECT_VIA.punched, { exact: false })
  expect(sheet).toHaveTextContent(PROTOCOLS.punched, { exact: false })
  expect(screen.getByTestId("route-reach")).toHaveTextContent(REACH_TEXT.closest)
})

test("sockets to the relay that fell back to WebSocket drop QUIC from the label", async () => {
  socketTransports.setState({ [RELAY_HOST]: "quic" })
  await showLabel({ url: RELAY_URL, kind: "connect", reach: "relay-only" })

  await act(() => socketTransports.setState({ [RELAY_HOST]: "websocket" }))

  expect(screen.getByTestId(ROUTE_LABEL)).toHaveTextContent(ROUTE_PATHS.relay)
})

test("before a socket to the relay opened the sheet names no protocol", async () => {
  await showLabel({ url: RELAY_URL, kind: "connect", reach: "checking" })
  await fireEvent.press(screen.getByTestId(ROUTE_LABEL))

  const sheet = screen.getByTestId(ROUTE_SHEET)
  expect(sheet).not.toHaveTextContent(PROTOCOLS.quic, { exact: false })
  expect(sheet).not.toHaveTextContent(PROTOCOLS.websocket, { exact: false })
})

test.each([
  ["Tailscale", HOME_TAILNET, "tailscale" as const, ROUTE_PATHS.tailscale],
  ["LAN", HOME_LAN, "direct" as const, ROUTE_PATHS.lan],
])("sockets over QUIC on the %s route read that route · QUIC, looked up by the socket host, and the sheet says HTTP/3", async (_, url, kind, path) => {
  socketTransports.setState({ [RELAY_HOST]: "quic", [new URL(url).host]: "websocket" })
  await showLabel({ url, kind, reach: "closest" }, RELAY_HOST)
  expect(screen.getByTestId(ROUTE_LABEL)).toHaveTextContent(`${path}${ROUTE_SEPARATOR}${TRANSPORTS.quic}`)

  await fireEvent.press(screen.getByTestId(ROUTE_LABEL))

  const sheet = screen.getByTestId(ROUTE_SHEET)
  expect(sheet).toHaveTextContent(url, { exact: false })
  expect(sheet).toHaveTextContent(PROTOCOLS.quic, { exact: false })
  expect(sheet).not.toHaveTextContent(DIRECT_VIA.punched, { exact: false })
})

test("sockets on the Tailscale route that fell back to a WebSocket at its address read Tailscale alone", async () => {
  socketTransports.setState({ [RELAY_HOST]: "websocket" })
  await showLabel({ url: HOME_TAILNET, kind: "tailscale", reach: "closest" }, RELAY_HOST)

  expect(screen.getByTestId(ROUTE_LABEL)).toHaveTextContent(ROUTE_PATHS.tailscale)
  await fireEvent.press(screen.getByTestId(ROUTE_LABEL))
  expect(screen.getByTestId(ROUTE_SHEET)).toHaveTextContent(PROTOCOLS.websocket, { exact: false })
})

test("Reconnect in the sheet picks the route again, and the sheet closes once it has", async () => {
  const reconnected = Promise.withResolvers<void>()
  const reconnect = jest.fn(() => reconnected.promise)
  await showLabel({ url: RELAY_URL, kind: "connect", reach: "relay-only" }, null, reconnect)
  await fireEvent.press(screen.getByTestId(ROUTE_LABEL))

  await fireEvent.press(screen.getByTestId("route-reconnect"))
  expect(reconnect).toHaveBeenCalledTimes(1)
  expect(screen.getByTestId("route-reconnect")).toBeDisabled()

  await act(async () => reconnected.resolve())
  expect(screen.queryByTestId(ROUTE_SHEET)).toBeNull()
})
