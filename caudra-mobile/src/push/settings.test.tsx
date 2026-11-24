import { beforeEach, expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen } from "@testing-library/react-native"
import * as SecureStore from "expo-secure-store"
import { createStore } from "zustand/vanilla"

import type { TokenStorage } from "@/store"
import type { Send } from "@/lib/api"
import { PUSH_PATH, TEST_PUSH_PATH } from "~/push/registration"
import SettingsScreen from "~/app/settings"
import { createPushManager, PushProvider } from "~/push/provider"
import { SAME_SERVER } from "~/servers/merge"
import type { Registry, RegistryState, ServerRecord } from "~/servers/registry"
import { PAIRING } from "~/servers/trust"
import { clipboardAccess, DEFAULT_CLIPBOARD_ACCESS } from "~/terminal/clipboard-access"
import { DEFAULT_PREFERENCES, PREFERENCES_KEY } from "~/terminal/preferences"
import { CHOICES_KEY } from "~/ui/full-screen"
import { applePush } from "../../modules/push"

const SERVER = "server-1"
const OPEN_SETTINGS = "Open iOS Settings"
const ACCEPTED_AT = "2026-11-18T10:00:00Z"
const HUB = "hub-1"
const TAILNET_ENTRY = "tailnet"
const CONNECT_ENTRY = "connect"
const OLD_ENTRY = "old-server"

jest.mock("expo-router", () => ({ Stack: { Screen: () => null }, router: { push: jest.fn() }, useFocusEffect: (effect: () => void) => jest.requireActual<typeof import("react")>("react").useEffect(effect, [effect]), useRootNavigationState: () => undefined }))
jest.mock("../../modules/push", () => ({
  push: null,
  applePush: {
    topic: "ai.caudra.app.debug",
    notificationsAllowed: jest.fn(),
    addListener: () => ({ remove: () => undefined }),
    takeOpenedNotification: () => null,
  },
}))
jest.mock("../../modules/terminal-keys", () => ({ terminalKeys: { tap: jest.fn(), setVolumeKeys: jest.fn(), addListener: jest.fn() } }))
jest.mock("expo-secure-store", () => ({ getItem: () => null, setItemAsync: jest.fn(async () => {}) }))
const mockStore = createStore(() => ({ connection: "online", notifications: null, refreshNotifications: async () => undefined }))
const mockMerge = jest.fn(async (_ids: readonly string[]) => undefined)
jest.mock("~/servers/provider", () => ({ useServers: () => ({ registry: mockRegistry, connectionFor: () => ({store: mockStore}), signOut: jest.fn(), merge: mockMerge }) }))

function memoryStorage(): TokenStorage {
  const items = new Map<string, string>([["caudra.push.enabled", "false"]])
  return { getItem: (key) => items.get(key) ?? null, setItem: (key, value) => void items.set(key, value), removeItem: (key) => void items.delete(key) }
}

const storage = memoryStorage()
const storages = new Map<string, TokenStorage>()
const ONE_SERVER: ServerRecord[] = [{ id: SERVER, name: SERVER, addresses: [], lastWorking: null }]
const mockRegistry: Registry = {
  state: createStore<RegistryState>()(() => ({ servers: ONE_SERVER, activeId: SERVER })),
  storageFor: (id) => storages.get(id) ?? storage,
  save: () => undefined,
  update: () => undefined,
  remove: () => undefined,
  replace: () => undefined,
  items: () => new Map(),
  activate: () => undefined,
  flush: async () => undefined,
}

const notificationsAllowed = jest.mocked(applePush!.notificationsAllowed)
const send = jest.fn<Send>()

async function renderSettings() {
  const manager = createPushManager(mockRegistry, () => send)
  await render(
    <PushProvider manager={manager} registry={mockRegistry} show={() => undefined}>
      <SettingsScreen />
    </PushProvider>
  )
  await act(async () => {
    await notificationsAllowed.mock.results.at(-1)?.value
  })
}

function pairedWith(hub: string | null): TokenStorage {
  const paired = memoryStorage()
  if (hub !== null) paired.setItem(PAIRING, JSON.stringify({ server: hub, device: "device", key: "key" }))
  return paired
}

beforeEach(() => {
  storages.clear()
  mockMerge.mockClear()
  mockRegistry.state.setState({ servers: ONE_SERVER, activeId: SERVER })
  mockStore.setState({ connection: "online" })
  notificationsAllowed.mockReset().mockResolvedValue(false)
  send.mockReset().mockResolvedValue(Response.json({ last_accepted: null }))
})

test("iOS settings have no push service to choose, and link to iOS Settings while notifications are blocked", async () => {
  await renderSettings()
  expect(screen.queryByTestId("push-no-channel")).toBeNull()
  expect(screen.getByTestId("push-open-settings")).toHaveTextContent(OPEN_SETTINGS)
  expect(screen.getByTestId(`push-enabled-${SERVER}`)).toBeEnabled()
})

test("the checklist follows the connection after the server goes offline", async () => {
  await renderSettings()
  expect(screen.getByLabelText("Server reached: Yes")).toBeTruthy()
  await act(() => mockStore.setState({ connection: "unreachable" }))
  expect(screen.getByLabelText("Server reached: Not yet")).toBeTruthy()
})

test("a server test records push service acceptance", async () => {
  storage.setItem("caudra.push.enabled", "true")
  let last: string | null = null
  send.mockImplementation(async (path) => {
    if (path === TEST_PUSH_PATH) last = ACCEPTED_AT
    return Response.json({ status: "accepted", last_accepted: last })
  })
  notificationsAllowed.mockResolvedValue(true)
  await renderSettings()
  expect(screen.queryByTestId("push-open-settings")).toBeNull()
  expect(send).toHaveBeenCalledWith(PUSH_PATH, expect.anything())
  await fireEvent.press(screen.getByTestId(`push-test-${SERVER}`))
  expect(send).toHaveBeenCalledWith(TEST_PUSH_PATH, expect.objectContaining({ method: "POST" }))
  expect(await screen.findByLabelText("Push service accepted the test: Yes")).toBeTruthy()
})

test("the full screen switches keep a choice for terminals and one for chats on the device", async () => {
  await renderSettings()
  await fireEvent(screen.getByTestId("full-screen-terminals"), "valueChange", true)
  expect(screen.getByTestId("full-screen-terminals")).toHaveProp("value", true)
  expect(screen.getByTestId("full-screen-chats")).toHaveProp("value", false)
  expect(jest.mocked(SecureStore.setItemAsync).mock.calls).toEqual([[CHOICES_KEY, JSON.stringify({ terminal: true, chat: false })]])
})

test("the terminal's key switches start with only haptic feedback on, and keep their choices on the device", async () => {
  await renderSettings()
  expect(["terminal-volume-keys", "terminal-back-escape", "terminal-haptics"].map((id) => screen.getByTestId(id).props.value)).toEqual([false, false, true])
  await fireEvent(screen.getByTestId("terminal-volume-keys"), "valueChange", true)
  await fireEvent(screen.getByTestId("terminal-haptics"), "valueChange", false)
  expect(screen.getByTestId("terminal-volume-keys")).toHaveProp("value", true)
  expect(jest.mocked(SecureStore.setItemAsync).mock.calls.slice(-2)).toEqual([
    [PREFERENCES_KEY, JSON.stringify({ ...DEFAULT_PREFERENCES, volumeKeys: true })],
    [PREFERENCES_KEY, JSON.stringify({ ...DEFAULT_PREFERENCES, volumeKeys: true, haptics: false })],
  ])
})

test("the shown server's terminals ask before copying and never read the clipboard until chosen otherwise, which its own storage keeps", async () => {
  const shown = memoryStorage()
  storages.set(SERVER, shown)
  await renderSettings()
  expect(screen.getByTestId("terminal-clipboard-write-ask")).toHaveProp("accessibilityState", { checked: true })
  expect(screen.getByTestId("terminal-clipboard-read-never")).toHaveProp("accessibilityState", { checked: true })
  await fireEvent.press(screen.getByTestId("terminal-clipboard-read-ask"))
  expect(screen.getByTestId("terminal-clipboard-read-ask")).toHaveProp("accessibilityState", { checked: true })
  expect(clipboardAccess(shown)).toEqual({ write: "ask", read: "ask" })
  expect(clipboardAccess(storage)).toEqual(DEFAULT_CLIPBOARD_ACCESS)
})

test("paired servers that reach one hub show one notice whose Merge folds them", async () => {
  storages.set(TAILNET_ENTRY, pairedWith(HUB)).set(CONNECT_ENTRY, pairedWith(HUB)).set(OLD_ENTRY, pairedWith(null))
  const entry = (id: string): ServerRecord => ({ id, name: `${id}.example`, addresses: [], lastWorking: null })
  mockRegistry.state.setState({ servers: [entry(TAILNET_ENTRY), entry(OLD_ENTRY), entry(CONNECT_ENTRY)], activeId: TAILNET_ENTRY })
  await renderSettings()

  expect(screen.getAllByText(new RegExp(`^${SAME_SERVER}`))).toHaveLength(1)
  expect(screen.getByText(`${SAME_SERVER}: tailnet.example, connect.example`)).toBeTruthy()
  await fireEvent.press(screen.getByTestId(`same-server-merge-${TAILNET_ENTRY}`))
  expect(mockMerge).toHaveBeenCalledWith([TAILNET_ENTRY, CONNECT_ENTRY])
})

test("entries without a hub id, as from an older server, show no notice", async () => {
  storages.set(TAILNET_ENTRY, pairedWith(null)).set(CONNECT_ENTRY, pairedWith(null))
  const entry = (id: string): ServerRecord => ({ id, name: `${id}.example`, addresses: [], lastWorking: null })
  mockRegistry.state.setState({ servers: [entry(TAILNET_ENTRY), entry(CONNECT_ENTRY)], activeId: TAILNET_ENTRY })
  await renderSettings()

  expect(screen.queryByText(new RegExp(`^${SAME_SERVER}`))).toBeNull()
})
