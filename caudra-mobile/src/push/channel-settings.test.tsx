import { beforeEach, expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react-native"
import type { ReactNode } from "react"
import { createStore } from "zustand/vanilla"

import { signedIn } from "@/lib/api"
import type { Fetch, TokenStorage } from "@/store"
import { FOLLOWS_PATH } from "~/push/live"
import { createPushManager, PushProvider } from "~/push/provider"
import { DISTRIBUTOR_REQUIRED } from "~/push/registration"
import type { Registry, RegistryState } from "~/servers/registry"
import { NotificationSettings } from "~/settings/notifications"
import { push, type PushChannel } from "../../modules/push"

const SERVER = "server-1"
const VAPID_KEY = "vapid-key"
const GOOGLE: PushChannel = { id: "ai.caudra.app.debug", name: "Google (Firebase Cloud Messaging)", kind: "google", saved: false }
const NTFY: PushChannel = { id: "io.heckel.ntfy", name: "ntfy", kind: "unifiedpush", saved: false }
const SUNUP: PushChannel = { id: "org.unifiedpush.distributor.sunup", name: "Sunup", kind: "unifiedpush", saved: false }
const SUBSCRIPTION = { endpoint: "https://push.example/up", p256dh: "key", auth: "secret" }

jest.mock("expo-router", () => ({ Stack: { Screen: () => null }, router: { push: jest.fn() }, useFocusEffect: () => undefined, useRootNavigationState: () => undefined }))
jest.mock("../../modules/push", () => ({
  push: {
    notificationsAllowed: () => true,
    channels: jest.fn(() => []),
    useChannel: jest.fn(),
    registerInstance: jest.fn(),
    unregisterInstance: jest.fn(),
    subscriptionFor: () => ({ endpoint: "https://push.example/up", p256dh: "key", auth: "secret" }),
    addListener: () => ({ remove: () => undefined }),
    takeOpenedNotification: () => null,
    takeUnregistered: () => [],
    pendingUnfollows: () => [],
    follows: () => [],
    liveSettings: () => ({ followTurns: false, countsOnly: false }),
    promotionStatus: () => "unsupported",
  },
  applePush: null,
}))
jest.mock("~/servers/provider", () => ({ useServers: () => ({ registry: mockRegistry, connectionFor: () => null, signOut: jest.fn() }) }))
jest.mock("expo-secure-store", () => ({ getItem: () => null, setItemAsync: async () => {} }))

function memoryStorage(): TokenStorage {
  const items = new Map<string, string>([["caudra.push.enabled", "true"]])
  return { getItem: (key) => items.get(key) ?? null, setItem: (key, value) => void items.set(key, value), removeItem: (key) => void items.delete(key) }
}

let storage = memoryStorage()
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

/** Has the phone offer `channels`, whose saved flag follows `useChannel`. */
function offer(channels: PushChannel[]) {
  let offered = channels
  native.channels.mockImplementation(() => offered)
  native.useChannel.mockImplementation((id) => { offered = offered.map((channel) => ({ ...channel, saved: channel.id === id })) })
}

async function renderWithPush(children: ReactNode) {
  const manager = createPushManager(mockRegistry, () => signedIn(fetch, storage))
  await render(
    <PushProvider manager={manager} registry={mockRegistry} show={() => undefined}>
      {children}
    </PushProvider>
  )
}

beforeEach(() => {
  storage = memoryStorage()
  fetch.mockReset().mockImplementation(async (path, init) => {
    if (path === FOLLOWS_PATH) return Response.json({ follows: [] })
    return init?.method ? new Response(null, { status: 204 }) : Response.json({ public_key: VAPID_KEY, last_accepted: null })
  })
  jest.clearAllMocks()
})

test("settings mark the saved channel, and choosing Google moves each enabled server's subscription to it", async () => {
  offer([{ ...NTFY, saved: true }, GOOGLE])
  await renderWithPush(<NotificationSettings />)
  await waitFor(() => expect(native.registerInstance).toHaveBeenCalledWith(VAPID_KEY, SERVER))
  expect(screen.getByTestId(`push-channel-${NTFY.id}`)).toBeChecked()
  expect(screen.getByTestId("push-channel-google")).not.toBeChecked()

  await act(async () => { await fireEvent.press(screen.getByTestId("push-channel-google")) })

  expect(native.unregisterInstance).toHaveBeenCalledWith(SERVER)
  expect(native.useChannel).toHaveBeenCalledWith(GOOGLE.id)
  await waitFor(() => expect(native.registerInstance).toHaveBeenCalledTimes(2))
  const upload = fetch.mock.calls.findLast(([, init]) => init?.method === "PUT")
  expect(JSON.parse(String(upload?.[1]?.body))).toMatchObject({ ...SUBSCRIPTION, kind: "fcm" })
})

test("a phone with no push channel says what to install, in settings and for the server", async () => {
  offer([])
  await renderWithPush(<NotificationSettings />)
  expect(await screen.findByTestId("push-no-channel")).toBeOnTheScreen()
  await waitFor(() => expect(screen.getAllByText(DISTRIBUTOR_REQUIRED)).toHaveLength(2))
  expect(native.registerInstance).not.toHaveBeenCalled()
})

test("with several distributors and none saved, the app asks which to use before it registers", async () => {
  offer([GOOGLE, NTFY, SUNUP])
  await renderWithPush(null)
  expect(await screen.findByTestId("push-channel-picker")).toBeOnTheScreen()
  expect(native.registerInstance).not.toHaveBeenCalled()

  await act(async () => { await fireEvent.press(screen.getByTestId(`push-channel-${SUNUP.id}`)) })

  expect(native.useChannel).toHaveBeenCalledWith(SUNUP.id)
  await waitFor(() => expect(native.registerInstance).toHaveBeenCalledWith(VAPID_KEY, SERVER))
})

test("one installed distributor is used before Google without asking", async () => {
  offer([GOOGLE, NTFY])
  await renderWithPush(null)
  await waitFor(() => expect(native.registerInstance).toHaveBeenCalledWith(VAPID_KEY, SERVER))
  expect(native.useChannel).toHaveBeenCalledWith(NTFY.id)
  expect(screen.queryByTestId("push-channel-picker")).toBeNull()
})
