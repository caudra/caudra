import { expect, jest, test } from "@jest/globals"
import { act, render, screen, waitFor } from "@testing-library/react-native"
import { createStore } from "zustand/vanilla"

import { signedIn } from "@/lib/api"
import type { Fetch, TokenStorage } from "@/store"
import { followPath } from "~/push/live"
import { createPushManager, PushProvider } from "~/push/provider"
import { VAPID_PATH } from "~/push/registration"
import type { Registry, RegistryState } from "~/servers/registry"
import { quietStore } from "~/test/quiet-store"
import { push } from "../../modules/push"

const SERVER = "server-1"
const VAPID_KEY = "vapid-key"
const OK = 200
const NO_CONTENT = 204
const CONFLICT = 409
const FORGOTTEN = "server-gone"
const UNFOLLOW = { instance: SERVER, node: "self", session: "0190abcd", gen: 1_795_000_000_100 }

jest.mock("expo-router", () => ({ router: { navigate: jest.fn() }, useRootNavigationState: () => undefined }))
jest.mock("../../modules/push", () => ({
  push: {
    notificationsAllowed: () => false,
    distributors: () => [],
    addListener: () => ({ remove: () => undefined }),
    takeOpenedNotification: () => null,
    takeUnregistered: () => [],
    pendingUnfollows: jest.fn(() => []),
    acknowledgeUnfollow: jest.fn(),
    liveSettings: () => ({ followTurns: true, countsOnly: false }),
    promotionStatus: () => "unsupported",
    follows: () => [],
  },
}))

const native = jest.mocked(push!)

function memoryStorage(): TokenStorage {
  const items = new Map<string, string>()
  return { getItem: (key) => items.get(key) ?? null, setItem: (key, value) => void items.set(key, value), removeItem: (key) => void items.delete(key) }
}

function oneServer(): Registry {
  const storage = memoryStorage()
  return {
    state: createStore<RegistryState>()(() => ({ servers: [{ id: SERVER, name: SERVER, addresses: [], lastWorking: null }], activeId: SERVER })),
    storageFor: () => storage,
    save: () => undefined,
    update: () => undefined,
    remove: () => undefined,
    activate: () => undefined,
    flush: async () => undefined,
  }
}

/** Renders the provider for a server whose push key request answers `status`, once the app knows whether it sends push. */
async function renderAnswering(status: number) {
  const registry = oneServer()
  const fetch = jest.fn<Fetch>(() => Promise.resolve(new Response(VAPID_KEY, { status })))
  const manager = createPushManager(registry, () => signedIn(fetch, registry.storageFor(SERVER)))
  const sendsPush = jest.spyOn(manager, "sendsPush")
  await render(
    <PushProvider manager={manager} registry={registry} show={() => undefined}>
      {null}
    </PushProvider>
  )
  await act(async () => {
    await sendsPush.mock.results[0]?.value
  })
  expect(fetch).toHaveBeenCalledWith(VAPID_PATH, expect.anything())
}

test("the push explainer shows for a server that sends push", async () => {
  await renderAnswering(OK)
  expect(screen.getByTestId("push-explainer-enable")).toBeOnTheScreen()
})

test("the push explainer stays hidden when the server has push turned off", async () => {
  await renderAnswering(CONFLICT)
  expect(screen.queryByTestId("push-explainer-enable")).toBeNull()
})

test("queued unfollows of a server no longer paired are dropped, and the rest go once the server shown is back online", async () => {
  const registry = oneServer()
  const fetch = jest.fn<Fetch>(() => Promise.resolve(new Response(null, { status: NO_CONTENT })))
  const manager = createPushManager(registry, () => signedIn(fetch, registry.storageFor(SERVER)))
  const shown = quietStore()
  shown.setState({ connection: "unreachable" })
  await render(
    <PushProvider manager={manager} registry={registry} show={() => undefined} shown={shown}>
      {null}
    </PushProvider>
  )
  native.pendingUnfollows.mockReturnValue([{ ...UNFOLLOW, instance: FORGOTTEN }, UNFOLLOW])

  await act(async () => { shown.setState({ connection: "online" }) })

  expect(native.acknowledgeUnfollow).toHaveBeenCalledWith(FORGOTTEN, UNFOLLOW.node, UNFOLLOW.session, UNFOLLOW.gen)
  expect(fetch).toHaveBeenCalledWith(followPath(UNFOLLOW.node, UNFOLLOW.session, UNFOLLOW.gen), expect.objectContaining({ method: "DELETE" }))
  await waitFor(() => expect(native.acknowledgeUnfollow).toHaveBeenCalledWith(SERVER, UNFOLLOW.node, UNFOLLOW.session, UNFOLLOW.gen))
})
