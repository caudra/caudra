import { afterEach, expect, jest, test } from "@jest/globals"
import { act, render, screen, waitFor } from "@testing-library/react-native"
import { router } from "expo-router"
import { createStore } from "zustand/vanilla"

import { signedIn } from "@/lib/api"
import { pushTarget } from "@/push/route"
import type { Fetch, TokenStorage } from "@/store"
import { pushHref } from "~/navigation/routes"
import { followPath } from "~/push/live"
import { createPushManager, PushProvider } from "~/push/provider"
import { VAPID_PATH } from "~/push/registration"
import type { Registry, RegistryState } from "~/servers/registry"
import { quietStore } from "~/test/quiet-store"
import { push } from "../../modules/push"

const SERVER = "server-1"
const OTHER_SERVER = "server-2"
const CHAT_PATH = "/n/self/s/0190abcd"
const VAPID_KEY = "vapid-key"
const OK = 200
const NO_CONTENT = 204
const CONFLICT = 409
const FORGOTTEN = "server-gone"
const UNFOLLOW = { instance: SERVER, node: "self", session: "0190abcd", gen: 1_795_000_000_100 }

let mockNavigation: { key: string } | undefined
jest.mock("expo-router", () => ({ router: { navigate: jest.fn() }, useRootNavigationState: () => mockNavigation }))
jest.mock("../../modules/push", () => ({
  push: {
    notificationsAllowed: () => false,
    channels: () => [],
    addListener: () => ({ remove: () => undefined }),
    takeOpenedNotification: jest.fn(() => null),
    takeUnregistered: () => [],
    pendingUnfollows: jest.fn(() => []),
    acknowledgeUnfollow: jest.fn(),
    liveSettings: () => ({ followTurns: true, countsOnly: false }),
    promotionStatus: () => "unsupported",
    follows: () => [],
    showServer: jest.fn(),
  },
}))

const native = jest.mocked(push!)

function memoryStorage(): TokenStorage {
  const items = new Map<string, string>()
  return { getItem: (key) => items.get(key) ?? null, setItem: (key, value) => void items.set(key, value), removeItem: (key) => void items.delete(key) }
}

afterEach(() => {
  mockNavigation = undefined
})

function oneServer(): Registry {
  return registryOf([SERVER], SERVER)
}

function registryOf(ids: string[], activeId: string): Registry {
  const storage = memoryStorage()
  return {
    state: createStore<RegistryState>()(() => ({ servers: ids.map((id) => ({ id, name: id, addresses: [], lastWorking: null })), activeId })),
    storageFor: () => storage,
    save: () => undefined,
    update: () => undefined,
    remove: () => undefined,
    replace: () => undefined,
    items: () => new Map(),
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

test("a notification from a server other than the one shown switches to its server before opening the chat", async () => {
  const registry = registryOf([SERVER, OTHER_SERVER], OTHER_SERVER)
  const show = jest.fn((id: string) => registry.state.setState({ activeId: id }))
  const manager = createPushManager(registry, () => undefined)
  native.pendingUnfollows.mockReturnValue([])
  native.takeOpenedNotification.mockReturnValueOnce({ instance: SERVER, path: CHAT_PATH })
  mockNavigation = { key: "root" }

  await render(
    <PushProvider manager={manager} registry={registry} show={show}>
      {null}
    </PushProvider>
  )

  const navigate = jest.mocked(router.navigate)
  await waitFor(() => expect(navigate).toHaveBeenCalledWith(pushHref(pushTarget(CHAT_PATH))))
  expect(show).toHaveBeenCalledWith(SERVER)
  expect(show.mock.invocationCallOrder[0]).toBeLessThan(navigate.mock.invocationCallOrder[0]!)
})

test("the phone learns which server the app shows, so only that server's alerts stay out of the shade", async () => {
  const registry = registryOf([SERVER, OTHER_SERVER], SERVER)
  const manager = createPushManager(registry, () => undefined)
  native.pendingUnfollows.mockReturnValue([])
  native.showServer.mockClear()

  const view = await render(
    <PushProvider manager={manager} registry={registry} show={() => undefined}>
      {null}
    </PushProvider>
  )
  await act(async () => { registry.state.setState({ activeId: OTHER_SERVER }) })
  await act(async () => { await view.unmount() })

  expect(native.showServer.mock.calls).toEqual([[SERVER], [null], [OTHER_SERVER], [null]])
})

test("the tap that started the app is taken with the manager, which still opens its chat", async () => {
  const registry = oneServer()
  jest.mocked(router.navigate).mockClear()
  native.pendingUnfollows.mockReturnValue([])
  native.takeOpenedNotification.mockReturnValueOnce({ instance: SERVER, path: CHAT_PATH })
  const manager = createPushManager(registry, () => undefined)
  expect(manager.launched).toEqual({ instance: SERVER, path: CHAT_PATH })
  mockNavigation = { key: "root" }

  await render(
    <PushProvider manager={manager} registry={registry} show={() => undefined}>
      {null}
    </PushProvider>
  )

  await waitFor(() => expect(router.navigate).toHaveBeenCalledWith(pushHref(pushTarget(CHAT_PATH))))
})
