import { expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen } from "@testing-library/react-native"
import { router } from "expo-router"
import { createStore, type StoreApi } from "zustand/vanilla"

import { MINIMUM_SERVER_VERSION } from "@/connection/compatibility"
import { CONNECTION_NOTES, type ConnectionFailure } from "@/connection/diagnosis"
import { StoreContext, type AppStore } from "@/store"
import { PAIR_ROUTE } from "~/navigation/routes"
import type { AddressKind } from "~/servers/address"
import { ConnectionNote } from "~/servers/connection-note"
import { CONNECT_TLS, pairingFailureNote } from "~/servers/recovery"
import { quietStore } from "~/test/quiet-store"

jest.mock("expo-router", () => ({ router: { push: jest.fn() } }))

test("a TLS proxy on the LAN does not get the Connect certificate advice", () => {
  expect(pairingFailureNote("tls", "https://192.168.1.10")).not.toBe(CONNECTION_NOTES.tls)
  expect(pairingFailureNote("tls", "https://quiet-otter.d.caudra.net")).toBe(CONNECTION_NOTES.tls)
})

async function showNote(kind?: AddressKind) {
  const store = quietStore()
  const probeFailure = createStore<ConnectionFailure | null>(() => null)
  const wake = jest.fn(async () => {})
  await render(<StoreContext.Provider value={store}><ConnectionNote kind={kind} connection={{ wake, probeFailure }} /></StoreContext.Provider>)
  return { store, probeFailure, wake }
}

async function failTls(store: AppStore, probeFailure: StoreApi<ConnectionFailure | null>) {
  await act(() => {
    store.setState({ connection: "unreachable", connectionFailure: "timeout" })
    probeFailure.setState("tls")
  })
}

test("a relay address that fails its TLS handshake says it may have changed, and offers both a retry and a new pairing", async () => {
  const { store, probeFailure, wake } = await showNote("connect")
  await failTls(store, probeFailure)
  expect(screen.getByText(CONNECT_TLS)).toBeTruthy()
  await fireEvent.press(screen.getByText("Try again"))
  expect(wake).toHaveBeenCalledTimes(1)
  await fireEvent.press(screen.getByText("Pair again"))
  expect(router.push).toHaveBeenCalledWith(PAIR_ROUTE)
})

test.each<[string, AddressKind | undefined]>([
  ["a direct address", "direct"],
  ["an address of no known kind", undefined],
])("%s that fails its TLS handshake offers a retry, not a new pairing", async (_case, kind) => {
  const { store, probeFailure } = await showNote(kind)
  await failTls(store, probeFailure)
  expect(screen.getByText("Try again")).toBeTruthy()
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
