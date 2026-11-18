import { router } from "expo-router"
import { fetch as nativeFetch } from "expo/fetch"
import { createStore, type StoreApi } from "zustand/vanilla"

import { openAcpSocket, socketUrl, type AcpSocket } from "@/acp/socket"
import { devicesApi } from "@/devices/api"
import { responseFailure, transportFailure, type ConnectionFailure } from "@/connection/diagnosis"
import { signedIn, type Send } from "@/lib/api"
import { errorMessage } from "@/lib/error-message"
import { frameScheduler } from "@/lib/frame"
import { nodeOf, SELF_NODE, type NodeId } from "@/lib/node"
import type { Notifier } from "@/lib/notifier"
import { randomId } from "@/lib/random-id"
import { createAppStore, INFO_PATH, LOGIN_PATH, type AppState, type AppStore, type Fetch, type SessionRoute, type TokenStorage } from "@/store"
import type { PageLocation } from "@/store/connect"
import { ADDRESSES_PATH, CONNECT_PROBE_MS, firstReachable, pairedKind, parseAddresses, probeOrder, type Address, type Candidate } from "~/servers/address"
import { createGate } from "~/servers/gate"
import { parsePairingLink } from "~/servers/pairing-link"
import type { ServerRecord } from "~/servers/registry"
import { forgetWhenSignedOut } from "~/servers/forget-offline"
import type { ServerFiles } from "~/servers/server-files"
import { USER_AGENT } from "~/runtime/user-agent"
import { chatHref } from "~/navigation/routes"

const ORIGIN_HEADER = "Origin"
const USER_AGENT_HEADER = "User-Agent"
const NO_ADDRESS = "The server has no address to reach it at"
const REPROBE_FIRST_MS = 2000
const REPROBE_MAX_MS = 60_000
/** How long the app waits after a change before it saves its copy of the server again. */
const SNAPSHOT_SAVE_MS = 5000

export type AddressChange = Partial<Pick<ServerRecord, "addresses" | "lastWorking">>

/** One paired server: its store, and the address the app reaches it at. */
export interface ServerConnection {
  readonly id: string
  readonly store: AppStore
  readonly probeFailure: StoreApi<ConnectionFailure | null>
  /** Signed, address-aware requests without opening sockets or waiting for the foreground. */
  request: Send
  /** Opens `sessionId`'s chat on `node`, as the web does when its address names the session. */
  show: (sessionId: string, node: NodeId) => void
  /** Leaves `sessionId`'s chat, unless another one showed since. */
  leave: (sessionId: string) => void
  /** Picks the address that answers, lets requests through, and connects again. */
  wake: () => Promise<void>
  /** Holds every request and closes the server's sockets, for the app in the background. */
  suspend: () => void
  /** Signs this device out at the server, where it can be reached. */
  signOut: () => Promise<void>
}

export interface ConnectionDeps {
  storage: TokenStorage
  notify: Notifier
  /** Hears the addresses the server listed, and the one that last answered. */
  changed: (change: AddressChange) => void
  files: ServerFiles
  /** Follows the turn a prompt to `sessionId` on `node` starts, as the prompt goes out. */
  followTurn: (node: NodeId, sessionId: string) => Promise<void>
}

function later(run: () => void, ms: number): () => void {
  const timer = setTimeout(run, ms)
  return () => clearTimeout(timer)
}

/** Whether what the saved copy keeps changed: the list, or a transcript that loaded or whose run ended. */
function copyChanged(state: AppState, previous: AppState): boolean {
  if (state.listed !== previous.listed) return true
  if (state.sessions === previous.sessions) return false
  return Object.values(state.sessions).some((session) => {
    const before = previous.sessions[session.id]
    return session.readiness === "ready" && session.turn === null && (before?.readiness !== "ready" || before.turn !== null)
  })
}

async function probe({ url, timeoutMs }: Candidate): Promise<ConnectionFailure | null> {
  const signal = AbortSignal.timeout(timeoutMs)
  try {
    const response = await nativeFetch(new URL(INFO_PATH, url).href, { signal, headers: { Origin: url }, credentials: "omit" })
    return response.ok ? null : responseFailure(response.status, response.status === 403 ? await response.text() : "")
  } catch (error) {
    return signal.aborted ? "timeout" : transportFailure(error)
  }
}

export function createConnection(server: ServerRecord, { storage, notify, changed, files, followTurn }: ConnectionDeps): ServerConnection {
  const initial = server.lastWorking ?? server.addresses[0]?.url
  if (initial === undefined) throw new Error(NO_ADDRESS)
  let origin = new URL(initial)
  let addresses: Address[] = server.addresses
  let lastWorking = server.lastWorking
  let routed: string | null = null
  let routedNode: NodeId | undefined
  let awake = true
  let started = false
  let picking: Promise<void> | null = null
  let cancelReprobe: (() => void) | null = null
  let reprobeMs = REPROBE_FIRST_MS
  let cancelSave: (() => void) | null = null
  const gate = createGate()
  const sockets = new Set<AcpSocket>()
  const probeFailure = createStore<ConnectionFailure | null>(() => null)

  const addressedFetch: Fetch = async (path, init = {}) => {
    const headers = new Headers(init.headers)
    headers.set(ORIGIN_HEADER, origin.origin)
    headers.set(USER_AGENT_HEADER, USER_AGENT)
    // Native errors retain the certificate failure that the default fetch hides.
    if (path === LOGIN_PATH || path === INFO_PATH) {
      const signal = init.signal ?? AbortSignal.timeout(CONNECT_PROBE_MS)
      try {
        return await nativeFetch(new URL(path, origin).href, { ...init, headers, signal })
      } catch (error) {
        throw signal.aborted ? signal.reason : error
      }
    }
    return fetch(new URL(path, origin).href, { ...init, headers })
  }

  const serverFetch: Fetch = async (path, init = {}) => {
    await gate.pass(init.signal)
    return addressedFetch(path, init)
  }

  const page: PageLocation = {
    get protocol() {
      return origin.protocol
    },
    get host() {
      return origin.host
    },
    assign: (url) => void followSignIn(url),
  }

  const route: SessionRoute = {
    read: () => routed,
    readNode: () => routedNode,
    write: (sessionId) => {
      if (routed === sessionId) return
      routed = sessionId
      routedNode = store.getState().sessions[sessionId]?.node ?? SELF_NODE
      router.navigate(chatHref(routedNode, sessionId))
    },
  }

  async function openSocket(ticket: string, node: NodeId, instance?: string): Promise<AcpSocket> {
    const socket = await openAcpSocket(socketUrl(page, node, instance), ticket)
    if (!awake) socket.close()
    sockets.add(socket)
    void socket.closed.then(() => sockets.delete(socket))
    return socket
  }

  const store = createAppStore({
    fetch: serverFetch,
    storage,
    openSocket,
    route,
    page,
    schedule: frameScheduler({ requestFrame: (run) => requestAnimationFrame(run), setTimeout: later }),
    newPromptId: randomId,
    setTimeout: later,
    notify,
    dev: __DEV__,
    outbox: files.outbox,
    snapshotCache: files.snapshot,
    beforePrompt: (sessionId) => followTurn(nodeOf(store.getState().sessions[sessionId]), sessionId),
  })

  store.subscribe((state, previous) => {
    if (copyChanged(state, previous)) cancelSave ??= later(saveCopy, SNAPSHOT_SAVE_MS)
  })
  forgetWhenSignedOut(store, files)

  function saveCopy() {
    cancelSave?.()
    cancelSave = null
    store.getState().saveSnapshot()
  }

  store.subscribe((state, previous) => {
    if (state.connection === previous.connection) return
    if (state.connection === "online" && lastWorking !== origin.origin) {
      lastWorking = origin.origin
      changed({ lastWorking })
    }
    if (state.connection === "unreachable" && awake) {
      void pick()
      reprobe()
    } else {
      stopReprobing()
    }
  })

  function pick(): Promise<void> {
    picking ??= firstReachable(probeOrder(addresses, lastWorking), probe)
      .then(({ url, failure }) => {
        if (url !== null) origin = new URL(url)
        probeFailure.setState(failure)
      })
      .finally(() => (picking = null))
    return picking
  }

  /** Picks an address again while the server stays unreachable, waiting longer each time. */
  function reprobe() {
    if (cancelReprobe !== null || !awake) return
    cancelReprobe = later(() => void reprobeNow(), reprobeMs)
    reprobeMs = Math.min(reprobeMs * 2, REPROBE_MAX_MS)
  }

  async function reprobeNow() {
    cancelReprobe = null
    await pick()
    if (!awake || store.getState().connection !== "unreachable") return
    await store.getState().refresh()
    if (store.getState().connection === "unreachable") reprobe()
  }

  function stopReprobing() {
    cancelReprobe?.()
    cancelReprobe = null
    reprobeMs = REPROBE_FIRST_MS
  }

  async function learnAddresses() {
    try {
      const response = await signedIn(serverFetch, storage)(ADDRESSES_PATH)
      addresses = parseAddresses(await response.json())
      changed({ addresses })
    } catch (error) {
      console.debug("Caudra kept the addresses it knew", error)
    }
  }

  /** Signs in at the address a `caudra connect` rotation moved the server to. */
  async function followSignIn(url: string) {
    try {
      const link = parsePairingLink(url)
      addresses = [...addresses.filter((address) => address.url !== link.origin), { kind: pairedKind(link.origin), url: link.origin }]
      changed({ addresses })
      origin = new URL(link.origin)
      await store.getState().connect(link.code)
      await learnAddresses()
    } catch (error) {
      notify.error(errorMessage(error))
    }
  }

  function routeTo(sessionId: string | null, node?: NodeId) {
    routed = sessionId
    routedNode = node
    if (store.getState().connection === "online") store.getState().resume()
  }

  return {
    id: server.id,
    store,
    probeFailure,
    request: async (path, init) => {
      const send = signedIn(addressedFetch, storage)
      try {
        return await send(path, init)
      } catch (error) {
        if (!(error instanceof TypeError)) throw error
        await pick()
        return send(path, init)
      }
    },
    show: (sessionId, node) => {
      if (routed !== sessionId) routeTo(sessionId, node)
    },
    leave: (sessionId) => {
      if (routed === sessionId) routeTo(null)
    },
    wake: async () => {
      awake = true
      await pick()
      if (!awake) return
      gate.open()
      const state = store.getState()
      if (!started) {
        started = true
        await state.connect(null)
        state.watch()
      } else {
        const wasOnline = state.connection === "online"
        state.followEvents()
        await state.refresh()
        if (wasOnline && store.getState().connection === "online") store.getState().resume()
      }
      if (store.getState().connection === "unreachable") reprobe()
      await learnAddresses()
    },
    suspend: () => {
      saveCopy()
      awake = false
      stopReprobing()
      gate.close()
      store.getState().stopEvents()
      for (const socket of sockets) socket.close()
    },
    signOut: async () => {
      await pick()
      const devices = devicesApi(addressedFetch, storage)
      const current = (await devices.list()).find((device) => device.current)
      if (current) await devices.signOut(current.id)
    },
  }
}
