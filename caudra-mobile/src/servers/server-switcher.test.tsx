import { afterEach, expect, jest, test } from "@jest/globals"
import { fireEvent, render, screen } from "@testing-library/react-native"
import { router } from "expo-router"
import { createStore } from "zustand"

import { ROUTE_PATHS } from "@/lib/route"
import { PAIR_ROUTE } from "~/navigation/routes"
import type { Route } from "~/servers/route"
import { ServerSwitcher, SHOWN_SERVER, SWITCH_SERVER } from "~/servers/server-switcher"

const HOME = { id: "home", name: "abc.quiet-otter.eu.d.caudra.net", label: "Home lab", hostName: "workstation" }
const WORK = { id: "work", name: "192.168.1.20:22837", hostName: "Work box" }
const mockState = createStore(() => ({ servers: [HOME, WORK] }))
const mockShow = jest.fn()
const LAN: Route = { url: "http://192.168.1.20:22837", kind: "direct", reach: "closest" }
const mockActive = { id: "home", route: createStore<Route | null>(() => LAN), nearbyHost: createStore<string | null>(() => null), reconnect: async () => undefined }

jest.mock("expo-router", () => ({ router: { push: jest.fn() } }))
jest.mock("react-native-safe-area-context", () => require("react-native-safe-area-context/jest/mock").default)
jest.mock("~/servers/provider", () => ({ useServers: () => ({ registry: { state: mockState }, active: mockActive, show: mockShow }) }))
afterEach(() => { jest.clearAllMocks() })

test("the title names the server shown and opens the paired servers by name, marking the one shown", async () => {
  await render(<ServerSwitcher tint="black" />)
  await fireEvent.press(screen.getByRole("button", { name: `${SWITCH_SERVER}: ${HOME.label}` }))
  expect(screen.getByTestId(`server-${WORK.id}`)).toHaveTextContent(WORK.hostName, { exact: false })
  expect(screen.getByTestId(`server-${HOME.id}`)).toHaveTextContent(SHOWN_SERVER, { exact: false })
  expect(screen.getByTestId(`server-${WORK.id}`)).not.toHaveTextContent(SHOWN_SERVER, { exact: false })
  await fireEvent.press(screen.getByTestId(`server-${WORK.id}`))
  expect(mockShow).toHaveBeenCalledWith(WORK.id)
  expect(screen.queryByTestId("server-menu")).toBeNull()
})

test("Add server opens pairing", async () => {
  await render(<ServerSwitcher tint="black" />)
  await fireEvent.press(screen.getByTestId("server-switcher"))
  await fireEvent.press(screen.getByTestId("add-server"))
  expect(router.push).toHaveBeenCalledWith(PAIR_ROUTE)
})

test("under the title the route opens the connection's details, as the menu's Connection does", async () => {
  await render(<ServerSwitcher tint="black" />)
  expect(screen.getByTestId("route-subtitle")).toHaveTextContent(ROUTE_PATHS.lan)

  await fireEvent.press(screen.getByTestId("route-subtitle"))
  expect(screen.getByTestId("route-sheet")).toHaveTextContent(LAN.url, { exact: false })
  await fireEvent.press(screen.getByTestId("server-switcher"))
  expect(screen.getByTestId("connection")).toHaveTextContent(ROUTE_PATHS.lan, { exact: false })
})
