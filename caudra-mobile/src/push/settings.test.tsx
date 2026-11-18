import { beforeEach, expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen } from "@testing-library/react-native"
import { createStore } from "zustand/vanilla"

import type { TokenStorage } from "@/store"
import SettingsScreen from "~/app/settings"
import { createPushManager, PushProvider } from "~/push/provider"
import type { Registry, RegistryState } from "~/servers/registry"
import { applePush } from "../../modules/push"

const SERVER = "server-1"
const OPEN_SETTINGS = "Open iOS Settings"

jest.mock("expo-router", () => ({ Stack: { Screen: () => null }, router: { push: jest.fn() }, useRootNavigationState: () => undefined }))
jest.mock("../../modules/push", () => ({
  push: null,
  applePush: {
    topic: "ai.caudra.app.debug",
    notificationsAllowed: jest.fn(),
    testNotification: jest.fn(),
    addListener: () => ({ remove: () => undefined }),
    takeOpenedNotification: () => null,
  },
}))
jest.mock("~/servers/provider", () => ({ useServers: () => ({ registry: mockRegistry, signOut: jest.fn() }) }))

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
const testNotification = jest.mocked(applePush!.testNotification)

async function renderSettings() {
  const manager = createPushManager(mockRegistry, () => undefined)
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
  notificationsAllowed.mockReset().mockResolvedValue(false)
  testNotification.mockClear()
})

test("iOS settings have no push service to choose, and link to iOS Settings while notifications are blocked", async () => {
  await renderSettings()
  expect(screen.queryByTestId("push-change-service")).toBeNull()
  expect(screen.getByTestId("push-open-settings")).toHaveTextContent(OPEN_SETTINGS)
  expect(screen.getByTestId(`push-enabled-${SERVER}`)).toBeEnabled()
})

test("the iOS test notification goes through the APNs module", async () => {
  notificationsAllowed.mockResolvedValue(true)
  await renderSettings()
  expect(screen.queryByTestId("push-open-settings")).toBeNull()
  await fireEvent.press(screen.getByTestId("push-local-test"))
  expect(testNotification).toHaveBeenCalledWith(SERVER)
})
