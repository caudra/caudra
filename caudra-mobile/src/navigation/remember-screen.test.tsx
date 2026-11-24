import { afterEach, expect, jest, test } from "@jest/globals"
import { act, render } from "@testing-library/react-native"
import { router } from "expo-router"
import * as SecureStore from "expo-secure-store"
import { createStore } from "zustand/vanilla"

import { nodeIdSchema } from "@/lib/node"
import { lastScreenHref, type LastScreen } from "~/navigation/last-screen"
import { LAST_SCREEN_KEY, takeLaunchScreen } from "~/navigation/last-screen-store"
import { LastScreenOpener } from "~/navigation/remember-screen"
import { HOME_ROUTE, NEW_SESSION_ROUTE } from "~/navigation/routes"
import type { Registry, RegistryState } from "~/servers/registry"

const SERVER = "server-1"
const OTHER_SERVER = "server-2"
const NODE = nodeIdSchema.parse("n".repeat(43))
const CHAT: LastScreen = { server: SERVER, kind: "chat", node: NODE, session: "ses_1" }
const SHELL: LastScreen = { server: SERVER, kind: "terminal", node: NODE, id: 3 }
const ROOT = { key: "root" }

const mockSight: { navigation: { key: string } | undefined; pathname: string } = { navigation: ROOT, pathname: HOME_ROUTE }
const mockSecure = new Map<string, string>()

jest.mock("expo-router", () => ({
  router: { navigate: jest.fn() },
  useRootNavigationState: () => mockSight.navigation,
  usePathname: () => mockSight.pathname,
}))
jest.mock("expo-secure-store", () => ({
  getItem: (key: string) => mockSecure.get(key) ?? null,
  setItemAsync: jest.fn(async (key: string, value: string) => void mockSecure.set(key, value)),
  deleteItemAsync: jest.fn(async (key: string) => void mockSecure.delete(key)),
}))
jest.mock("~/navigation/last-screen-store", () => ({
  ...jest.requireActual<object>("~/navigation/last-screen-store"),
  takeLaunchScreen: jest.fn(() => null),
}))

const take = jest.mocked(takeLaunchScreen)
const navigate = jest.mocked(router.navigate)

afterEach(() => {
  jest.clearAllMocks()
  mockSight.navigation = ROOT
  mockSight.pathname = HOME_ROUTE
})

function registryOf(ids: string[], activeId: string): Registry & { show: jest.Mock<(id: string) => void> } {
  const state = createStore<RegistryState>()(() => ({ servers: ids.map((id) => ({ id, name: id, addresses: [], lastWorking: null })), activeId }))
  return {
    state,
    storageFor: () => ({ getItem: () => null, setItem: () => undefined, removeItem: () => undefined }),
    save: () => undefined,
    update: () => undefined,
    remove: () => undefined,
    replace: () => undefined,
    items: () => new Map(),
    activate: () => undefined,
    flush: async () => undefined,
    show: jest.fn((id: string) => state.setState({ activeId: id })),
  }
}

async function opener(registry: ReturnType<typeof registryOf>, elsewhere = false) {
  const opensElsewhere = Promise.resolve(elsewhere)
  const tree = () => <LastScreenOpener registry={registry} show={registry.show} opensElsewhere={opensElsewhere} />
  const view = await render(tree())
  return () => act(async () => view.rerender(tree()))
}

test("the screen shown at the last stop reopens once navigation is ready, on its own server, and only once", async () => {
  const registry = registryOf([SERVER, OTHER_SERVER], OTHER_SERVER)
  take.mockReturnValueOnce(SHELL)
  mockSight.navigation = undefined
  const rerender = await opener(registry)
  expect(navigate).not.toHaveBeenCalled()

  mockSight.navigation = ROOT
  await rerender()
  await rerender()

  expect(registry.show.mock.calls).toEqual([[SERVER]])
  expect(navigate.mock.calls).toEqual([[lastScreenHref(SHELL)]])
  expect(registry.show.mock.invocationCallOrder[0]).toBeLessThan(navigate.mock.invocationCallOrder[0]!)
  expect(take).toHaveBeenCalledTimes(1)
})

test.each([
  ["a tapped notification or a share opens a page of its own", CHAT, true, HOME_ROUTE],
  ["the app started on a link", CHAT, false, NEW_SESSION_ROUTE],
  ["its server is no longer paired", { ...CHAT, server: "forgotten" }, false, HOME_ROUTE],
])("nothing reopens when %s", async (_, screen, elsewhere, pathname) => {
  const registry = registryOf([SERVER], SERVER)
  take.mockReturnValueOnce(screen)
  mockSight.pathname = pathname
  const rerender = await opener(registry, elsewhere)
  await rerender()
  expect(navigate).not.toHaveBeenCalled()
  expect(registry.show).not.toHaveBeenCalled()
})

test("the screen read at launch outlives home clearing it, is taken once, and a closed screen drops only itself", async () => {
  const store = jest.requireActual<typeof import("~/navigation/last-screen-store")>("~/navigation/last-screen-store")
  mockSecure.set(LAST_SCREEN_KEY, JSON.stringify(CHAT))
  store.keepLastScreen(null)
  expect(mockSecure.has(LAST_SCREEN_KEY)).toBe(false)
  expect(store.takeLaunchScreen()).toEqual(CHAT)
  expect(store.takeLaunchScreen()).toBeNull()

  store.keepLastScreen(JSON.stringify(SHELL))
  store.keepLastScreen(JSON.stringify(SHELL))
  expect(jest.mocked(SecureStore.setItemAsync).mock.calls).toEqual([[LAST_SCREEN_KEY, JSON.stringify(SHELL)]])
  store.dropLastScreen(JSON.stringify(CHAT))
  expect(mockSecure.get(LAST_SCREEN_KEY)).toBe(JSON.stringify(SHELL))
  store.dropLastScreen(JSON.stringify(SHELL))
  expect(mockSecure.has(LAST_SCREEN_KEY)).toBe(false)
})
