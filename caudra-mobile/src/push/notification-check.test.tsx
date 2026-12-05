import { beforeEach, expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react-native"
import { createStore } from "zustand/vanilla"

import { signedIn } from "@/lib/api"
import type { Fetch, TokenStorage } from "@/store"
import { ALL_GOOD, NEEDS_ATTENTION, NotificationCheck } from "~/push/notification-check"
import { FOLLOWS_PATH } from "~/push/live"
import { createPushManager, PushProvider, type PushManager } from "~/push/provider"
import { MISSED_PATH, PUSH_PATH, TEST_PUSH_PATH } from "~/push/registration"
import { backgroundLimited, GOOGLE_LOST, MISSED_IN_APP, MISSED_TOO_OLD, PERMISSION_OFF, SERVER_TOO_OLD, TEST_UNCONFIRMED } from "~/push/check"
import type { Registry, RegistryState } from "~/servers/registry"
import { push, type PushChannel } from "../../modules/push"

const SERVER = "server-1"
const VAPID_KEY = "vapid-key"
const PROBE = "probe-1"
const ENDPOINT = "https://push.example/up"
const GOOGLE: PushChannel = { id: "ai.caudra.app.debug", name: "Google (Firebase Cloud Messaging)", kind: "google", saved: true }
const NTFY: PushChannel = { id: "io.heckel.ntfy", name: "ntfy", kind: "unifiedpush", saved: true }
/** Long enough that the test push in flight arrives first, as it would over a push service. */
const PUSH_DELAY_MS = 10
const CURSOR = 1_764_000_000_000_000

jest.mock("expo-crypto", () => ({ randomUUID: () => "probe-1" }))
jest.mock("../../modules/push", () => ({
  push: {
    notificationsAllowed: jest.fn(() => true),
    sessionsChannelBlocked: () => false,
    openSessionsChannelSettings: jest.fn(),
    channels: jest.fn(() => []),
    channelBackground: jest.fn(() => null),
    openAppInfo: jest.fn(),
    useChannel: jest.fn(),
    registerInstance: jest.fn(),
    unregisterInstance: jest.fn(),
    subscriptionFor: () => ({ endpoint: "https://push.example/up", p256dh: "key", auth: "secret" }),
    takeProbe: jest.fn(() => null),
    addListener: () => ({ remove: () => undefined }),
    takeOpenedNotification: () => null,
    takeUnregistered: () => [],
    pendingUnfollows: () => [],
    follows: () => [],
    liveSettings: () => ({ followTurns: false, countsOnly: false }),
    promotionStatus: () => "unsupported",
    showServer: jest.fn(),
    alertLedger: jest.fn(() => ({ generation: 0, seeded: false })),
    seedAlerts: jest.fn(() => true),
    seenAlerts: jest.fn(() => true),
    catchUpInBackground: jest.fn(() => true),
  },
  applePush: null,
}))
jest.mock("expo-router", () => ({ useRootNavigationState: () => undefined }))

function memoryStorage(): TokenStorage {
  const items = new Map<string, string>([["caudra.push.enabled", "true"]])
  return { getItem: (key) => items.get(key) ?? null, setItem: (key, value) => void items.set(key, value), removeItem: (key) => void items.delete(key) }
}

let storage = memoryStorage()
const registry: Registry = {
  state: createStore<RegistryState>()(() => ({ servers: [{ id: SERVER, name: SERVER, addresses: [], lastWorking: null }], activeId: SERVER })),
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
let manager: PushManager
/** What the server answers for the endpoint it holds; undefined leaves the field out, as an older server does. */
let held: string | null | undefined
/** Whether the test push reaches the phone. */
let delivered: boolean
/** Whether the test push arrives before the server answers the request that sent it. */
let beatsAnswer: boolean

async function renderCheck() {
  manager = createPushManager(registry, () => signedIn(fetch, storage))
  await act(async () => { await manager.registration(SERVER).start() })
  await render(
    <PushProvider manager={manager} registry={registry} show={() => undefined}>
      <NotificationCheck server={SERVER} />
    </PushProvider>
  )
}

beforeEach(() => {
  jest.clearAllMocks()
  storage = memoryStorage()
  held = ENDPOINT
  delivered = true
  beatsAnswer = false
  native.channels.mockReturnValue([GOOGLE])
  fetch.mockReset().mockImplementation(async (path, init) => {
    if (path === FOLLOWS_PATH) return Response.json({ follows: [] })
    if (path === TEST_PUSH_PATH) {
      const arrive = () => manager.probes.setState({ instance: SERVER, probe: JSON.parse(String(init?.body)).probe }, true)
      if (delivered && beatsAnswer) arrive()
      else if (delivered) setTimeout(arrive, PUSH_DELAY_MS)
      return Response.json({ status: "accepted", last_accepted: null })
    }
    if (path === PUSH_PATH && !init?.method) return Response.json(held === undefined ? { last_accepted: null } : { last_accepted: null, endpoint: held })
    if (path === MISSED_PATH) return held === undefined ? new Response(null, { status: 404 }) : Response.json({ cursor: CURSOR, alerts: [] })
    if (init?.method) return new Response(null, { status: 204 })
    return Response.json({ public_key: VAPID_KEY })
  })
})

test("on a working phone every step passes and the test push it sent comes back", async () => {
  await renderCheck()
  expect(await screen.findByTestId("check-missed-ok")).toBeOnTheScreen()
  expect(screen.getByTestId("check-roundtrip")).toHaveTextContent(/^Received after \d+ s\.$/)
  expect(screen.getByTestId("check-summary")).toHaveTextContent(ALL_GOOD)
  expect(fetch).toHaveBeenCalledWith(TEST_PUSH_PATH, expect.objectContaining({ body: JSON.stringify({ probe: PROBE }) }))
  for (const step of ["permission", "category", "service", "registration", "server", "roundtrip"]) expect(screen.getByTestId(`check-${step}-ok`)).toBeOnTheScreen()
  expect(native.seedAlerts).toHaveBeenCalledWith(SERVER, 0, CURSOR)
  expect(native.showServer).toHaveBeenCalledWith(SERVER)
})

test("a server the phone cannot reach in the background says background recovery is unavailable", async () => {
  native.catchUpInBackground.mockReturnValue(false)
  await renderCheck()
  expect(await screen.findByTestId("check-missed-warn")).toBeOnTheScreen()
  expect(screen.getByTestId("check-missed")).toHaveTextContent(MISSED_IN_APP)
  expect(native.catchUpInBackground).toHaveBeenCalledWith(SERVER)
})

test("blocked notifications fail the first step with a way to fix it, and Run again checks once more", async () => {
  native.notificationsAllowed.mockReturnValue(false)
  await renderCheck()
  expect(await screen.findByTestId("check-permission-fail")).toBeOnTheScreen()
  expect(screen.getByTestId("check-permission")).toHaveTextContent(PERMISSION_OFF)
  expect(screen.getByTestId("check-fix-permission")).toBeOnTheScreen()
  expect(screen.getByTestId("check-roundtrip-skipped")).toBeOnTheScreen()
  expect(screen.getByTestId("check-summary")).toHaveTextContent(NEEDS_ATTENTION)

  native.notificationsAllowed.mockReturnValue(true)
  await act(async () => { await fireEvent.press(screen.getByTestId("check-run-again")) })
  expect(await screen.findByTestId("check-roundtrip-ok")).toBeOnTheScreen()
})

test("a distributor Android restricts warns with its app info, and a lost test fails", async () => {
  native.channels.mockReturnValue([NTFY])
  native.channelBackground.mockReturnValue(false)
  delivered = false
  jest.useFakeTimers({ doNotFake: ["setImmediate", "nextTick", "queueMicrotask"] })
  try {
    await renderCheck()
    await waitFor(() => expect(screen.getByTestId("check-roundtrip-running")).toBeOnTheScreen())
    expect(screen.getByTestId("check-background")).toHaveTextContent(backgroundLimited(NTFY.name))
    await act(async () => { await fireEvent.press(screen.getByTestId("check-fix-background")) })
    expect(native.openAppInfo).toHaveBeenCalledWith(NTFY.id)
    await act(async () => { jest.runOnlyPendingTimers() })
    expect(await screen.findByTestId("check-roundtrip-fail")).toBeOnTheScreen()
    expect(native.takeProbe).toHaveBeenCalledWith(SERVER)
  } finally {
    jest.useRealTimers()
  }
})

test("Google losing the test says to check Play services", async () => {
  delivered = false
  jest.useFakeTimers({ doNotFake: ["setImmediate", "nextTick", "queueMicrotask"] })
  try {
    await renderCheck()
    await waitFor(() => expect(screen.getByTestId("check-roundtrip-running")).toBeOnTheScreen())
    await act(async () => { jest.runOnlyPendingTimers() })
    expect(await screen.findByTestId("check-roundtrip-fail")).toBeOnTheScreen()
    expect(screen.getByTestId("check-roundtrip")).toHaveTextContent(GOOGLE_LOST)
  } finally {
    jest.useRealTimers()
  }
})

test("a test push that arrives before the server answers still counts", async () => {
  beatsAnswer = true
  await renderCheck()
  expect(await screen.findByTestId("check-roundtrip-ok")).toBeOnTheScreen()
})

test("an older server skips the subscription and only sends the test, as it drops the probe", async () => {
  held = undefined
  delivered = false
  await renderCheck()
  expect(await screen.findByTestId("check-missed-skipped")).toBeOnTheScreen()
  expect(screen.getByTestId("check-missed")).toHaveTextContent(MISSED_TOO_OLD)
  expect(screen.getByTestId("check-roundtrip")).toHaveTextContent(TEST_UNCONFIRMED)
  expect(screen.getByTestId("check-server")).toHaveTextContent(SERVER_TOO_OLD)
  expect(screen.getByTestId("check-summary")).toHaveTextContent(ALL_GOOD)
})
