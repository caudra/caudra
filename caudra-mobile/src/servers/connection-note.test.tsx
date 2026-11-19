import { expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen } from "@testing-library/react-native"
import { router } from "expo-router"
import { createStore } from "zustand/vanilla"

import { MINIMUM_SERVER_VERSION } from "@/connection/compatibility"
import { CONNECTION_NOTES, type ConnectionFailure } from "@/connection/diagnosis"
import { StoreContext } from "@/store"
import { PAIR_ROUTE } from "~/navigation/routes"
import { ConnectionNote } from "~/servers/connection-note"
import { pairingFailureNote } from "~/servers/recovery"
import { quietStore } from "~/test/quiet-store"

jest.mock("expo-router", () => ({ router: { push: jest.fn() } }))

test("a TLS proxy on the LAN does not get the Connect certificate advice", () => {
  expect(pairingFailureNote("tls", "https://192.168.1.10")).not.toBe(CONNECTION_NOTES.tls)
  expect(pairingFailureNote("tls", "https://quiet-otter.d.caudra.net")).toBe(CONNECTION_NOTES.tls)
})

async function showNote() {
  const store = quietStore()
  const probeFailure = createStore<ConnectionFailure | null>(() => null)
  const wake = jest.fn(async () => {})
  await render(<StoreContext.Provider value={store}><ConnectionNote kind="connect" connection={{ wake, probeFailure }} /></StoreContext.Provider>)
  return { store, probeFailure, wake }
}

test("a relay probe explains why retrying might help, without asking for a new link", async () => {
  const { store, probeFailure, wake } = await showNote()
  await act(() => {
    store.setState({ connection: "unreachable", connectionFailure: "timeout" })
    probeFailure.setState("tls")
  })
  expect(screen.getByText(CONNECTION_NOTES.tls)).toBeTruthy()
  await fireEvent.press(screen.getByText("Try again"))
  expect(wake).toHaveBeenCalledTimes(1)
  expect(screen.queryByText("Pair again")).toBeNull()
})

test("a signed-out device can pair instead of retrying its address", async () => {
  const { store } = await showNote()
  await act(() => store.setState({ connection: "signed-out" }))
  expect(screen.getByText(CONNECTION_NOTES["signed-out"])).toBeTruthy()
  await fireEvent.press(screen.getByText("Pair again"))
  expect(router.push).toHaveBeenCalledWith(PAIR_ROUTE)
  expect(screen.queryByText("Try again")).toBeNull()
})

test("the update notice clears once a compatible server answers", async () => {
  const { store } = await showNote()
  const info = { version: "0.1.0", pid: 42, ephemeral: false, started_at: "" }
  await act(() => store.setState({ connection: "online", info }))
  expect(screen.getByTestId("connection-note")).toHaveTextContent(MINIMUM_SERVER_VERSION, { exact: false })
  await act(() => store.setState({ info: { ...info, version: MINIMUM_SERVER_VERSION } }))
  expect(screen.queryByTestId("connection-note")).toBeNull()
})
