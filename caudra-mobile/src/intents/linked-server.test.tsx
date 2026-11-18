import { afterEach, expect, jest, test } from "@jest/globals"
import { act, render, screen } from "@testing-library/react-native"
import { Text } from "react-native"
import { createStore } from "zustand/vanilla"

import { HOME_ROUTE } from "~/navigation/routes"
import { LinkedServer, UNPAIRED_SERVER } from "~/intents/linked-server"
import { nativeNotifier } from "~/servers/notifier"
import type { RegistryState } from "~/servers/registry"

const SHOWN = "server-a"
const OTHER = "server-b"
const FORGOTTEN = "server-gone"
const CHAT = "chat"

const mockRegistryState = createStore<RegistryState>()(() => ({ servers: [], activeId: null }))
const mockActivate = jest.fn((id: string) => mockRegistryState.setState({ activeId: id }))

jest.mock("expo-router", () => {
  const { createElement } = jest.requireActual<typeof import("react")>("react")
  const { Text } = jest.requireActual<typeof import("react-native")>("react-native")
  return { Redirect: ({ href }: { href: string }) => createElement(Text, { testID: "redirect" }, href) }
})
jest.mock("~/servers/provider", () => {
  const { useStore } = jest.requireActual<typeof import("zustand")>("zustand")
  return {
    useServers: () => {
      const activeId = useStore(mockRegistryState, (state) => state.activeId)
      return { registry: { state: mockRegistryState, activate: mockActivate }, active: activeId === null ? null : { id: activeId } }
    },
  }
})
afterEach(() => { jest.clearAllMocks(); jest.restoreAllMocks() })

async function renderLink(server: string | undefined) {
  mockRegistryState.setState({ servers: [{ id: SHOWN }, { id: OTHER }] as RegistryState["servers"], activeId: SHOWN })
  await render(
    <LinkedServer server={server}>
      <Text testID={CHAT}>{CHAT}</Text>
    </LinkedServer>
  )
}

test.each([
  ["names no server", undefined],
  ["names the server shown", SHOWN],
])("a link that %s opens there", async (_, server) => {
  await renderLink(server)

  expect(screen.getByTestId(CHAT)).toBeOnTheScreen()
  expect(mockActivate).not.toHaveBeenCalled()
})

test("a link naming another paired server switches to it, then opens", async () => {
  await renderLink(OTHER)

  expect(mockActivate).toHaveBeenCalledWith(OTHER)
  expect(await screen.findByTestId(CHAT)).toBeOnTheScreen()
  expect(mockRegistryState.getState().activeId).toBe(OTHER)
})

test("once open, a later switch elsewhere is never undone", async () => {
  await renderLink(OTHER)
  await screen.findByTestId(CHAT)

  await act(() => mockRegistryState.setState({ activeId: SHOWN }))

  expect(mockActivate).toHaveBeenCalledTimes(1)
  expect(mockRegistryState.getState().activeId).toBe(SHOWN)
})

test("a link naming a server no longer paired opens nothing and says so", async () => {
  const message = jest.spyOn(nativeNotifier, "message").mockImplementation(() => {})

  await renderLink(FORGOTTEN)

  expect(screen.queryByTestId(CHAT)).toBeNull()
  expect(screen.getByTestId("redirect")).toHaveTextContent(HOME_ROUTE)
  expect(message).toHaveBeenCalledWith(UNPAIRED_SERVER)
  expect(mockActivate).not.toHaveBeenCalled()
  expect(mockRegistryState.getState().activeId).toBe(SHOWN)
})
