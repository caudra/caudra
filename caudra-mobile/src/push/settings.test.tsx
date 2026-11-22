import { beforeEach, expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen } from "@testing-library/react-native"
import * as SecureStore from "expo-secure-store"
import { createStore } from "zustand/vanilla"

import type { TokenStorage } from "@/store"
import type { Send } from "@/lib/api"
import { PUSH_PATH, TEST_PUSH_PATH } from "~/push/registration"
import SettingsScreen from "~/app/settings"
import { createPushManager, PushProvider } from "~/push/provider"
import type { Registry, RegistryState } from "~/servers/registry"
import { CHOICES_KEY } from "~/ui/full-screen"
import { applePush } from "../../modules/push"

const SERVER = "server-1"
const OPEN_SETTINGS = "Open iOS Settings"
const ACCEPTED_AT = "2026-11-18T10:00:00Z"

jest.mock("expo-router", () => ({ Stack: { Screen: () => null }, router: { push: jest.fn() }, useRootNavigationState: () => undefined }))
jest.mock("../../modules/push", () => ({
  push: null,
  applePush: {
    topic: "ai.caudra.app.debug",
    notificationsAllowed: jest.fn(),
    addListener: () => ({ remove: () => undefined }),
    takeOpenedNotification: () => null,
  },
}))
jest.mock("expo-secure-store", () => ({ getItem: () => null, setItemAsync: jest.fn(async () => {}) }))
const mockStore = createStore(() => ({ connection: "online", notifications: null, refreshNotifications: async () => undefined }))
jest.mock("~/servers/provider", () => ({ useServers: () => ({ registry: mockRegistry, connectionFor: () => ({store: mockStore}), signOut: jest.fn() }) }))

function memoryStorage(): TokenStorage {
  const items = new Map<string, string>([["caudra.push.enabled", "false"]])
  return { getItem: (key) => items.get(key) ?? null, setItem: (key, value) => void items.set(key, value), removeItem: (key) => void items.delete(key) }
}

const storage = memoryStorage()
const mockRegistry: Registry = {
  state: createStore<RegistryState>()(() => ({ servers: [{ id: SERVER, name: SERVER, addresses: [], lastWorking: null }], activeId: SERVER })),
  storageFor: () => storage,
  save: () => undefined,
  update: () => undefined,
  remove: () => undefined,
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

beforeEach(() => {
  mockStore.setState({ connection: "online" })
  notificationsAllowed.mockReset().mockResolvedValue(false)
  send.mockReset().mockResolvedValue(Response.json({ last_accepted: null }))
})

test("iOS settings have no push service to choose, and link to iOS Settings while notifications are blocked", async () => {
  await renderSettings()
  expect(screen.queryByTestId("push-change-service")).toBeNull()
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
