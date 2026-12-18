import { beforeEach, expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen } from "@testing-library/react-native"
import type { ReactNode } from "react"
import { createStore } from "zustand/vanilla"

import { signedIn } from "@/lib/api"
import type { Fetch, TokenStorage } from "@/store"
import { FOLLOW, FollowAction, UNPIN } from "~/push/follow-action"
import { followPath } from "~/push/live"
import { createPushManager, PushProvider } from "~/push/provider"
import type { Registry, RegistryState } from "~/servers/registry"
import { NotificationSettings } from "~/settings/notifications"
import { push } from "../../modules/push"

const SERVER = "server-1"
const NODE = "self"
const SESSION = "0190abcd"
const GENERATION = 1_795_000_000_100
const VAPID_KEY = "vapid-key"

jest.mock("expo-router", () => ({ Stack: { Screen: () => null }, router: { push: jest.fn() }, useFocusEffect: () => undefined, useRootNavigationState: () => undefined }))
jest.mock("../../modules/push", () => ({
  push: {
    notificationsAllowed: () => true,
    channels: () => [],
    addListener: () => ({ remove: () => undefined }),
    takeOpenedNotification: () => null,
    takeUnregistered: () => [],
    pendingUnfollows: () => [],
    acknowledgeUnfollow: jest.fn(),
    follows: () => [],
    armFollow: jest.fn(),
    disarmFollow: jest.fn(),
    liveSettings: () => ({ followTurns: true, countsOnly: false }),
    setLiveSettings: jest.fn(),
    promotionStatus: () => "blocked",
    openPromotionSettings: jest.fn(),
  },
  applePush: null,
}))
jest.mock("~/servers/provider", () => ({ useServers: () => ({ registry: mockRegistry, connectionFor: () => null, signOut: jest.fn() }) }))
jest.mock("expo-secure-store", () => ({ getItem: () => null, setItemAsync: async () => {} }))

function memoryStorage(enabled: boolean): TokenStorage {
  const items = new Map<string, string>([["caudra.push.enabled", String(enabled)]])
  return { getItem: (key) => items.get(key) ?? null, setItem: (key, value) => void items.set(key, value), removeItem: (key) => void items.delete(key) }
}

let storage = memoryStorage(true)
const mockRegistry: Registry = {
  state: createStore<RegistryState>()(() => ({ servers: [{ id: SERVER, name: SERVER, addresses: [], lastWorking: null }], activeId: null })),
  storageFor: () => storage,
  save: () => undefined,
  update: () => undefined,
  remove: () => undefined,
  replace: () => undefined,
  items: () => new Map(),
  activate: () => undefined,
  flush: async () => undefined,
}

const native = jest.mocked(push!)
const fetch = jest.fn<Fetch>()

async function renderWithPush(children: ReactNode) {
  const manager = createPushManager(mockRegistry, () => signedIn(fetch, storage))
  await render(
    <PushProvider manager={manager} registry={mockRegistry} show={() => undefined}>
      {children}
    </PushProvider>
  )
}

beforeEach(() => {
  storage = memoryStorage(true)
  fetch.mockReset().mockImplementation(async (_path, init) => {
    if (init?.method === "PUT") return Response.json({ generation: GENERATION })
    return init?.method === "DELETE" ? new Response(null, { status: 204 }) : Response.json({ follows: [], public_key: VAPID_KEY })
  })
  jest.clearAllMocks()
})

test("Follow pins the session's card under the server's generation, and Unpin unfollows that generation", async () => {
  await renderWithPush(<FollowAction server={SERVER} node={NODE} session={SESSION} tint={undefined} />)
  const action = screen.getByTestId("chat-follow")
  expect(action).toHaveAccessibleName(FOLLOW)

  await act(async () => { await fireEvent.press(action) })
  expect(fetch).toHaveBeenCalledWith(followPath(NODE, SESSION), expect.objectContaining({ method: "PUT" }))
  expect(native.armFollow).toHaveBeenLastCalledWith(SERVER, NODE, SESSION, GENERATION)
  expect(screen.getByTestId("chat-follow")).toHaveAccessibleName(UNPIN)

  await act(async () => { await fireEvent.press(screen.getByTestId("chat-follow")) })
  expect(native.disarmFollow).toHaveBeenCalledWith(SERVER, NODE, SESSION)
  expect(fetch).toHaveBeenLastCalledWith(followPath(NODE, SESSION, GENERATION), expect.objectContaining({ method: "DELETE" }))
  expect(screen.getByTestId("chat-follow")).toHaveAccessibleName(FOLLOW)
})

test("Follow stays hidden while this server's notifications are off", async () => {
  storage = memoryStorage(false)
  await renderWithPush(<FollowAction server={SERVER} node={NODE} session={SESSION} tint={undefined} />)
  expect(screen.queryByTestId("chat-follow")).toBeNull()
})

test("Settings keep the live progress choices on the phone and link to Android's live update settings while blocked", async () => {
  await renderWithPush(<NotificationSettings />)
  expect(screen.getByTestId("live-follow-turns")).toHaveProp("value", true)

  await fireEvent(screen.getByTestId("live-counts-only"), "valueChange", true)
  expect(native.setLiveSettings).toHaveBeenCalledWith(true, true)
  expect(screen.getByTestId("live-counts-only")).toHaveProp("value", true)

  await fireEvent.press(screen.getByTestId("live-promotion-settings"))
  expect(native.openPromotionSettings).toHaveBeenCalled()
})
