import { afterEach, expect, jest, test } from "@jest/globals"
import { AppState } from "react-native"
import { act, fireEvent, render, screen } from "@testing-library/react-native"
import { router } from "expo-router"

import { PROVIDER } from "@/provider-accounts/fixture"
import { emptySession } from "@/chat/reducer"
import { Refused } from "@/lib/api"
import { SELF_NODE } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import { StoreContext } from "@/store"
import UsageScreen from "~/app/usage"
import { quietStore } from "~/test/quiet-store"
import { UsageChip, usageLabel } from "~/usage/gauge"

const SESSION = "chat"
const NOW = new Date("2026-11-18T13:00:00Z")
const MINUTE_MS = 60_000
const LINKED = testNodeId("linked")
const mockActive = {}

let mockFocused = true

jest.mock("expo-router", () => ({ Stack: { Screen: ({ options }: { options: { headerRight?: (props: { tintColor?: string }) => unknown } }) => options.headerRight?.({}) ?? null }, useLocalSearchParams: () => ({ session: "chat" }), useIsFocused: () => mockFocused, router: { push: jest.fn() } }))
jest.mock("~/servers/provider", () => ({ useServers: () => ({ active: mockActive }) }))
afterEach(() => { mockFocused = true; jest.useRealTimers(); jest.clearAllMocks() })

function setup(model = "anthropic/model", node = SELF_NODE) {
  const store = quietStore()
  const session = emptySession(SESSION, null, node)
  session.configOptions = [{ type: "select", id: "model", name: "Model", options: [], currentValue: model }]
  session.totals = { ...session.totals, reports: 1, priced: 1, costUsd: 0.32, inputTokens: 123, outputTokens: 42 }
  const providerAccount = PROVIDER.accounts[0]!
  const client = {
    list: jest.fn(async () => ({ providers: [{ ...PROVIDER, accounts: [{ ...providerAccount, name: "home", left_percent: 72 }, providerAccount] }] })),
    refresh: jest.fn(async () => {}),
  }
  store.setState({ providerAccountsClient: client, sessions: { [SESSION]: session } })
  return { store, client }
}

test("Usage shows the session it opened from and the provider windows; refresh requests readings but polling only lists", async () => {
  jest.useFakeTimers({ now: NOW })
  const { store, client } = setup()
  const view = await render(<StoreContext value={store}><UsageScreen /></StoreContext>)
  for (const text of ["Anthropic · Auto", "work", "home", "Session usage", "123", "42", "$0.32"]) expect(screen.getByText(text)).toBeTruthy()
  for (const text of ["Low · max", "5h · 88% used", "Resets in 2 h", "Read 1 min ago"]) expect(screen.getAllByText(text)).toHaveLength(2)
  await fireEvent.press(screen.getByRole("button", { name: "Refresh" }))
  expect(client.list).toHaveBeenCalledTimes(2)
  await act(async () => { jest.advanceTimersByTime(MINUTE_MS) })
  expect(client.list).toHaveBeenCalledTimes(3)
  expect(client.refresh).toHaveBeenCalledTimes(1)
  await view.unmount()
  jest.advanceTimersByTime(MINUTE_MS)
  expect(client.list).toHaveBeenCalledTimes(3)
})

test("Usage polls only while focused with the app in front, and once refocused polls when the interval has passed", async () => {
  jest.useFakeTimers({ now: NOW })
  const appState = jest.spyOn(AppState, "addEventListener")
  const { store, client } = setup()
  const usageScreen = () => <StoreContext value={store}><UsageScreen /></StoreContext>
  const view = await render(usageScreen())
  expect(client.list).toHaveBeenCalledTimes(1)

  mockFocused = false
  await view.rerender(usageScreen())
  await act(async () => { jest.advanceTimersByTime(2 * MINUTE_MS) })
  expect(client.list).toHaveBeenCalledTimes(1)

  mockFocused = true
  await view.rerender(usageScreen())
  expect(client.list).toHaveBeenCalledTimes(2)

  const [, changed] = appState.mock.calls.at(-1)!
  await act(async () => { changed("background") })
  await act(async () => { jest.advanceTimersByTime(2 * MINUTE_MS) })
  expect(client.list).toHaveBeenCalledTimes(2)
})

test("Usage shows the server's refusal when it cannot read accounts", async () => {
  const { store, client } = setup()
  client.list.mockRejectedValue(new Refused("Not found", 404))
  await render(<StoreContext value={store}><UsageScreen /></StoreContext>)
  expect(screen.getByText("Could not load account usage: Not found")).toBeTruthy()
})

test("the usage chip opens Usage for its session at the lowest known quota", async () => {
  const { store } = setup()
  await render(<StoreContext value={store}><UsageChip sessionId={SESSION} /></StoreContext>)
  await fireEvent.press(await screen.findByRole("button", { name: usageLabel(null, { name: "Anthropic", left: 12 }) }))
  expect(router.push).toHaveBeenCalledWith({ pathname: "/usage", params: { session: SESSION } })
})

test("the usage chip shows how full the context is beside the quota", async () => {
  const { store } = setup()
  store.setState({ sessions: { [SESSION]: { ...store.getState().sessions[SESSION]!, usage: { used: 50_000, size: 200_000 } } } })
  await render(<StoreContext value={store}><UsageChip sessionId={SESSION} /></StoreContext>)
  expect(await screen.findByRole("button", { name: usageLabel(25, { name: "Anthropic", left: 12 }) })).toHaveTextContent("25% · 12% left")
})

test.each([["unqualified", SELF_NODE], ["other/model", SELF_NODE], ["anthropic/model", LINKED]] as const)("the usage chip hides for %s on %s without context usage", async (model, node) => {
  const { store } = setup(model, node)
  await render(<StoreContext value={store}><UsageChip sessionId={SESSION} /></StoreContext>)
  expect(screen.queryByRole("button")).toBeNull()
})
