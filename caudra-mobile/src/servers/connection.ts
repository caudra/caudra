import { router } from "expo-router"
import { CryptoDigestAlgorithm, digest, getRandomBytes } from "expo-crypto"
import { fetch as nativeFetch } from "expo/fetch"
import * as expoNetwork from "expo-network"
import { push } from "../../modules/push"
import { quic } from "../../modules/quic"
import { createStore, type StoreApi } from "zustand/vanilla"

import { openAcpSocket, socketUrl, type AcpSocket } from "@/acp/socket"
import { devicesApi } from "@/devices/api"
import { NoAnswer, OtherServer, transportFailure, type ConnectionFailure } from "@/connection/diagnosis"
import { signedIn, type Send } from "@/lib/api"
import { toBase64 } from "@/lib/base64"
import { openPrivateSocket } from "@/incognito/client"
import { errorMessage } from "@/lib/error-message"
import { frameScheduler } from "@/lib/frame"
import { nodeOf, SELF_NODE, type NodeId } from "@/lib/node"
import type { SessionGroup } from "@/projects/api"
import { sessionsApi, type SessionPage } from "@/sessions/api"
import type { Notifier } from "@/lib/notifier"
import { randomId } from "@/lib/random-id"
import type { SocketTarget } from "@/nodes/routing"
import { createAppStore, DEVICE_TOKEN, INFO_PATH, LOGIN_PATH, type AppState, type AppStore, type Fetch, type SessionRoute, type TokenStorage } from "@/store"
import type { PageLocation } from "@/store/connect"
import type { OpenNodeTerminalSocket } from "@/store/terminals"
import { openTerminalSocket, terminalSocketUrl } from "@/terminal/link"
import { ADDRESSES_PATH, CONNECT_PROBE_MS, firstReachable, pairedKind, parseAddresses, parseDirect, probeOrder, punchable, type Address, type AddressKind, type Candidate, type DirectPaths, type ProbeOutcome, type ProbeOutcomes } from "~/servers/address"
import { createGate } from "~/servers/gate"
import { createHolePunch } from "~/servers/hole-punch"
import { socketOrigin } from "~/servers/nearby"
import { watchNetwork } from "~/servers/network-watch"
import { parsePairingLink } from "~/servers/pairing-link"
import { hearOpenings, quicSockets, socketTransports } from "~/servers/quic"
import type { SocketTransport } from "~/servers/quic-sockets"
import type { ServerRecord } from "~/servers/registry"
import type { Route } from "~/servers/route"
import { createUpgrade } from "~/servers/upgrade"
import { forgetWhenSignedOut } from "~/servers/forget-offline"
import type { ServerFiles } from "~/servers/server-files"
import { createTrust, either, guarded, NO_COOKIES, NO_REDIRECTS, PAIRING_PATH, parsed, reread, storedPairing, type AddressedFetch } from "~/servers/trust"
import { USER_AGENT } from "~/runtime/user-agent"
import { chatHref } from "~/navigation/routes"

const ORIGIN_HEADER = "Origin"
const USER_AGENT_HEADER = "User-Agent"
const AUTHORIZATION = "Authorization"
const BEARER = "Bearer "
const CONTENT_TYPE = "Content-Type"
const OCTET_STREAM = "application/octet-stream"
const HTTPS = "https:"
const TICKET_SUFFIX = "/ticket"
const NO_ADDRESS = "The server has no address to reach it at"
const REPROBE_FIRST_MS = 2000
const REPROBE_MAX_MS = 60_000
/** How long the app waits after a change before it saves its copy of the server again. */
const SNAPSHOT_SAVE_MS = 5000
/** How many images a connection keeps read, so a chat scrolled back and forth reads each once. */
const IMAGES_KEPT = 16
/** The close code a terminal socket that never dialled reports, as a dropped connection does. */
const NEVER_DIALLED = 1006

export type RecordChange = Partial<Pick<ServerRecord, "addresses" | "lastWorking" | "lastOnline" | "hostName">>

/** Reads the image at `path` through the address that proves the paired server, as a data URI that carries no credential. */
export type ReadImage = (path: string, signal: AbortSignal, refresh?: boolean) => Promise<string>

/** Where the shown server's images are read from, while its address proves it is the paired server. */
export interface MediaAccess {
  origin: string
  read: ReadImage
}

/** One paired server: its store, and the address the app reaches it at. */
export interface ServerConnection {
  readonly id: string
  readonly store: AppStore
  /** What the web keeps in `localStorage` for this server, which the app's screens keep their own state in too. */
  readonly storage: TokenStorage
  readonly probeFailure: StoreApi<ConnectionFailure | null>
  /** How the last probe of each kind of address ended, for diagnostics. */
  readonly probes: StoreApi<ProbeOutcomes>
  /** How images are read while the current address proved it is the paired server, else null. */
  readonly media: StoreApi<MediaAccess | null>
  /** The address the last pick chose, null before one did. */
  readonly route: StoreApi<Route | null>
  /** Where the server last said it takes QUIC past the relay, kept in memory only, null while it named nowhere. */
  readonly direct: StoreApi<DirectPaths | null>
  /** The connect host the last sockets opened at over QUIC on the Tailscale or LAN address the last pick chose, else null. */
  readonly nearbyHost: StoreApi<string | null>
  /** Signed, address-aware requests without opening sockets, held while the app is in the background. */
  request: Send
  groupedSessions: (group: SessionGroup, cursor?: string) => Promise<SessionPage>
  /** Opens `sessionId`'s chat on `node`, as the web does when its address names the session. */
  show: (sessionId: string, node: NodeId) => void
  /** Leaves `sessionId`'s chat, unless another one showed since. */
  leave: (sessionId: string) => void
  /** Picks the address that answers, lets requests through, and connects again. Until `suspend`, a change of the phone's network does both again. */
  wake: () => Promise<void>
  /** Picks the address again, the closest that answers first rather than the one that worked last, and connects again over it. */
  reconnect: () => Promise<void>
  /** Holds every request and closes the server's sockets, for the app in the background, and stops watching the network. */
  suspend: () => void
  /** Signs this device out at the server where it can be reached, or once its pairing was cancelled, only at an address that already proved the paired server. */
  signOut: () => Promise<void>
}

export interface ConnectionDeps {
  storage: TokenStorage
  notify: Notifier
  /** Hears the addresses the server listed, the one that last answered, and the machine's name. */
  changed: (change: RecordChange) => void
  files: ServerFiles
  /** Follows the turn a prompt to `sessionId` on `node` starts, as the prompt goes out. */
  followTurn: (node: NodeId, sessionId: string) => Promise<void>
  /** Cancels the sign-in and the first check of a server being paired, and all work the connection starts by itself after them. */
  pairingSignal?: AbortSignal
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

async function sha256(data: Uint8Array<ArrayBuffer>): Promise<Uint8Array<ArrayBuffer>> {
  return new Uint8Array(await digest(CryptoDigestAlgorithm.SHA256, data))
}

function ticketOf(text: string): string | null {
  const body = parsed(text)
  return typeof body === "object" && body !== null && "ticket" in body && typeof body.ticket === "string" ? body.ticket : null
}

export function createConnection(server: ServerRecord, { storage, notify, changed, files, followTurn, pairingSignal }: ConnectionDeps): ServerConnection {
  const initial = server.lastWorking ?? server.addresses[0]?.url
  if (initial === undefined) throw new Error(NO_ADDRESS)
  let origin = new URL(initial)
  let addresses: Address[] = server.addresses
  let lastWorking = server.lastWorking
  let hostName = server.hostName
  let routed: string | null = null
  let routedNode: NodeId | undefined
  let awake = true
  let started = false
  /** The pick in flight, and the trust generation it began in. */
  let picking: { generation: number; done: Promise<ConnectionFailure | null> } | null = null
  let learning = false
  /** The next pick tries the closest address first, not the one that worked last. */
  let closestFirst = false
  let cancelReprobe: (() => void) | null = null
  let reprobeMs = REPROBE_FIRST_MS
  let cancelSave: (() => void) | null = null
  let stopWatching: (() => void) | null = null
  let stopHearingSockets: (() => void) | null = null
  const gate = createGate()
  const sockets = new Set<AcpSocket>()
  /** Which origin handed out each ticket not used yet, and in which trust epoch of that origin, so its socket opens there while that epoch lasts. */
  const tickets = new Map<string, { at: string; epoch: number }>()
  /** Images read, as data URIs, by path, oldest first. */
  const images = new Map<string, string>()
  const probeFailure = createStore<ConnectionFailure | null>(() => null)
  const probes = createStore<ProbeOutcomes>(() => ({}))
  const media = createStore<MediaAccess | null>(() => null)
  const chosenRoute = createStore<Route | null>(() => null)
  const direct = createStore<DirectPaths | null>(() => null)
  const nearbyHost = createStore<string | null>(() => null)
  const upgrade = createUpgrade({
    look: lookCloser,
    found: moveCloser,
    heard: (reach) => {
      const shown = chosenRoute.getState()
      if (shown !== null && shown.reach !== reach) chosenRoute.setState({ ...shown, reach }, true)
    },
    later,
  })
  let signingIn = pairingSignal
  const cancelled = () => pairingSignal?.aborted === true
  const trust = createTrust({
    storage,
    fetch: nativeFetch,
    sha256,
    random: (bytes) => new Uint8Array(getRandomBytes(bytes)),
    connectOrigin: () => httpsConnect(),
    ...(pairingSignal && { signal: pairingSignal }),
  })

  /** Punches toward the server through the quic module, which sends the token only to an address it may go to, over QUIC that checks the certificate naming that address. */
  const holePunch = createHolePunch({
    native: quic,
    signed: (at) => {
      const token = storage.getItem(DEVICE_TOKEN)
      return awake && token && trust.admits(at) ? { [AUTHORIZATION]: `${BEARER}${token}`, [USER_AGENT_HEADER]: USER_AGENT } : null
    },
    later,
    begun: quicSockets.begun,
    punched: () => {
      store.getState().moveChatSockets()
      store.getState().moveTerminalSockets()
    },
  })

  /** Sends through the native client, whose errors keep the certificate failure that the default fetch hides. A sign-in and the first check wait at most a probe's time, and stop when the pairing is cancelled. */
  async function nativeSend(url: URL, path: string, init: RequestInit): Promise<Response> {
    if (path !== LOGIN_PATH && path !== INFO_PATH) return nativeFetch(url.href, init)
    const timeout = init.signal ?? AbortSignal.timeout(CONNECT_PROBE_MS)
    const signal = signingIn === undefined ? timeout : either(timeout, signingIn)
    try {
      return await nativeFetch(url.href, { ...init, signal })
    } catch (error) {
      throw signal.aborted ? signal.reason : error
    }
  }

  /** Follows no redirect and sends no cookie, so a request reaches `at` or fails. Notes which origin handed out each ticket. */
  const sendAt: AddressedFetch = async (at, path, init = {}) => {
    const url = new URL(path, at)
    if (url.origin !== at) throw new OtherServer()
    if (path === LOGIN_PATH) push?.bindAnswers(server.id, null)
    const headers = new Headers(init.headers)
    headers.set(ORIGIN_HEADER, at)
    headers.set(USER_AGENT_HEADER, USER_AGENT)
    const epoch = trust.epoch(at)
    const response = await nativeSend(url, path, { ...init, headers, credentials: NO_COOKIES, redirect: NO_REDIRECTS })
    if (!url.pathname.endsWith(TICKET_SUFFIX) || !response.ok) return response
    const { text, response: readable } = await reread(response)
    const ticket = ticketOf(text)
    if (ticket !== null && trust.epoch(at) === epoch) tickets.set(ticket, { at, epoch })
    return readable
  }
  const fetchAt = (at: string): Fetch => (path, init) => sendAt(at, path, init)
  const addressedFetch = guarded(trust, () => origin.origin, () => pick(), sendAt)

  /** `addressedFetch`, failing as `NoAnswer` and aborting the request once it took longer than a probe. */
  function withinProbe(path: string, init: RequestInit): Promise<Response> {
    const deadline = new AbortController()
    const signal = init.signal == null ? deadline.signal : either(deadline.signal, init.signal)
    return new Promise((resolve, reject) => {
      const cancel = later(() => {
        deadline.abort()
        reject(new NoAnswer("timeout"))
      }, CONNECT_PROBE_MS)
      void addressedFetch(path, { ...init, signal }).then(resolve, reject).finally(cancel)
    })
  }

  /** Requests through the gate. Past it, a socket ticket gets a probe's time: one sent over a network the phone left may never settle, and the chat and terminals try again only once it fails. */
  const serverFetch: Fetch = async (path, init = {}) => {
    await gate.pass(init.signal)
    return new URL(path, origin).pathname.endsWith(TICKET_SUFFIX) ? withinProbe(path, init) : addressedFetch(path, init)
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

  /** The origin that handed out `ticket`, while the trust epoch it was handed out in lasts and that origin may still have the token. Each ticket is used once. */
  function ticketOrigin(ticket: string): URL | null {
    const issued = tickets.get(ticket)
    tickets.delete(ticket)
    if (issued === undefined || issued.epoch !== trust.epoch(issued.at) || !trust.admits(issued.at)) return null
    return new URL(issued.at)
  }

  /** Where the sockets whose tickets `at` handed out open: over QUIC on the nearby route to it where the app can, else at `at`. */
  function socketsAt(at: URL): URL {
    const opened = socketOrigin(at, kindOf(at.origin), direct.getState(), quicSockets)
    if (nearbyHost.getState() !== opened.nearbyHost) nearbyHost.setState(opened.nearbyHost, true)
    return opened.origin
  }

  /** Opens later sockets at the address the app picked, rather than over QUIC on a nearby route to it. */
  function dropNearby() {
    const host = nearbyHost.getState()
    if (host === null) return
    quicSockets.nearby(host, null)
    nearbyHost.setState(null, true)
  }

  async function openSocket(ticket: string, target: SocketTarget): Promise<AcpSocket> {
    const at = ticketOrigin(ticket)
    if (at === null) throw new OtherServer()
    const socket = await openAcpSocket(socketUrl(socketsAt(at), target), ticket)
    if (!awake) socket.close()
    sockets.add(socket)
    void socket.closed.then(() => sockets.delete(socket))
    return socket
  }

  const openNodeTerminalSocket: OpenNodeTerminalSocket = (id, ticket, events, node) => {
    const at = ticketOrigin(ticket)
    if (at !== null) return openTerminalSocket(terminalSocketUrl(socketsAt(at), id, node), ticket, events)
    queueMicrotask(() => events.closed(NEVER_DIALLED))
    return { send: () => {}, close: () => {} }
  }

  const store = createAppStore({
    fetch: serverFetch,
    storage,
    openSocket,
    openIncognitoSocket: (ticket, node) => {
      const at = ticketOrigin(ticket)
      if (at === null) throw new OtherServer()
      return openPrivateSocket(socketsAt(at), ticket, node)
    },
    openTerminalSocket: openNodeTerminalSocket,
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
  chosenRoute.subscribe(considerPunch)
  direct.subscribe(considerPunch)

  function saveCopy() {
    cancelSave?.()
    cancelSave = null
    store.getState().saveSnapshot()
  }

  /** Reads through the gate and the address that proves the paired server, so the image component never holds the token. */
  const readImage: ReadImage = async (path, signal, refresh) => {
    if (refresh) images.delete(path)
    const kept = images.get(path)
    if (kept !== undefined) return kept
    const response = await signedIn(serverFetch, storage)(path, { signal })
    const type = (response.headers.get(CONTENT_TYPE) ?? OCTET_STREAM).split(";")[0]!.trim()
    const uri = `data:${type};base64,${toBase64(new Uint8Array(await response.arrayBuffer()))}`
    images.set(path, uri)
    if (images.size > IMAGES_KEPT) images.delete(images.keys().next().value!)
    return uri
  }

  /** Lets images be read at the current address only while it may have the token. */
  function refreshMedia() {
    const at = origin.origin
    const shown = media.getState()
    if (!awake || storage.getItem(DEVICE_TOKEN) === null || !trust.admits(at)) {
      if (shown !== null) media.setState(null, true)
      return
    }
    if (shown?.origin !== at) media.setState({ origin: at, read: readImage }, true)
  }

  /** Forgets every proof, the tickets handed out, and image reads at once, before any of them is used again. */
  function invalidate() {
    trust.reset()
    tickets.clear()
    refreshMedia()
  }

  store.subscribe(({ info }) => {
    const told = info?.name ?? info?.host
    if (told === undefined || told === hostName || cancelled()) return
    hostName = told
    changed({ hostName })
  })

  store.subscribe((state, previous) => {
    if (state.connection === previous.connection) return
    signingIn = undefined
    if (state.connection === "signed-out") {
      push?.bindAnswers(server.id, null)
      trust.forget()
      images.clear()
    }
    refreshMedia()
    if (cancelled()) return
    if (state.connection === "online") {
      lastWorking = origin.origin
      changed({ lastWorking, lastOnline: Date.now() })
    }
    if (state.connection === "online" && storedPairing(storage).kind === "none") void learnPairing()
    if (state.connection === "unreachable" && awake) {
      void pick()
      reprobe()
    } else {
      stopReprobing()
    }
  })

  /**
   * Picks the first address that answers, which must prove it is the paired server once it gave this device a pairing,
   * and resolves to why none did. A pick begun before a reset or a network event still counts where the address it
   * chose proves the paired server now, as an HTTPS one does past an event that changed nothing visible, so a run of
   * such events cannot keep every pick from ending. Otherwise, while awake, it hands its callers to a fresh one.
   */
  function pick(): Promise<ConnectionFailure | null> {
    if (cancelled()) return Promise.resolve(null)
    if (picking !== null && picking.generation === trust.generation()) return picking.done
    invalidate()
    const generation = trust.generation()
    const answered = new Set<AddressKind>()
    /** Notes how `candidate`'s probe ended under its address's kind, where no other address of that kind answered in this pick. */
    const noted = (candidate: Candidate) => {
      const kind = kindOf(candidate.url)
      const note = (outcome: ProbeOutcome) => {
        if (trust.generation() !== generation || answered.has(kind)) return
        if (outcome === "answered") answered.add(kind)
        probes.setState({ [kind]: outcome })
      }
      const probe = trust.probe(candidate)
      void probe.then((failure) => note(failure ?? "answered"), (error: unknown) => note(transportFailure(error)))
      return probe
    }
    const order = probeOrder(addresses, closestFirst ? null : lastWorking)
    closestFirst = false
    const done = firstReachable(order, noted)
      .then(({ url, failure }) => {
        if (cancelled()) return failure
        if (trust.generation() !== generation && (url === null || !trust.proved(url))) return awake ? pick() : failure
        if (url !== null) {
          origin = new URL(url)
          const stored = storedPairing(storage)
          const token = storage.getItem(DEVICE_TOKEN)
          if (origin.protocol === HTTPS && trust.proved(origin.origin) && stored.kind === "paired" && token) {
            push?.bindAnswers(server.id, JSON.stringify({ origin: origin.origin, token, ...stored.pairing }))
          }
          if (url !== lastWorking) {
            lastWorking = url
            changed({ lastWorking })
          }
          chose(url)
        }
        probeFailure.setState(failure)
        return failure
      })
      .finally(() => {
        if (picking?.generation === generation) picking = null
        refreshMedia()
      })
    picking = { generation, done }
    return done
  }

  function kindOf(url: string): AddressKind {
    return addresses.find((address) => address.url === url)?.kind ?? pairedKind(url)
  }

  /** The origin to punch toward past the relay while the app reaches its server there, awake, and the server listed where a punch may aim past it under the relay's name. Else null, and punching stops. Never while sockets open over QUIC on a nearby route. */
  function punchOrigin(): string | null {
    const at = origin.origin
    const paths = direct.getState()
    if (!awake || cancelled() || kindOf(at) !== "connect" || paths?.host !== origin.hostname || !paths.candidates.some(punchable)) {
      holePunch.stop()
      return null
    }
    dropNearby()
    return at
  }

  function considerPunch() {
    const at = punchOrigin()
    if (at !== null) holePunch.heard(at, socketTransports.getState()[origin.host])
  }

  function socketOpened(host: string, transport: SocketTransport, socket: number) {
    if (host !== origin.host) return
    const at = punchOrigin()
    if (at !== null) holePunch.opened(at, transport, socket)
  }

  /** Notes the address a pick chose, and while it is the relay and the app is awake, looks for a closer one. */
  function chose(url: string) {
    const kind = kindOf(url)
    if (kind === "connect") dropNearby()
    chosenRoute.setState({ url, kind, reach: kind === "connect" ? "checking" : "closest" }, true)
    if (kind === "connect" && awake) upgrade.start()
    else upgrade.stop()
  }

  /** The first local or Tailscale address that proves it is the paired server in this generation, while the app still uses the relay. */
  async function lookCloser(): Promise<string | null> {
    const nearby = addresses.filter((address) => address.kind !== "connect")
    if (nearby.length === 0) return null
    const generation = trust.generation()
    const { url } = await firstReachable(probeOrder(nearby, null), (candidate) => trust.probe(candidate))
    const stillRelayed = awake && !cancelled() && trust.generation() === generation && kindOf(origin.origin) === "connect"
    return url !== null && stillRelayed && trust.proved(url) ? url : null
  }

  /** Makes `url` the address that worked last, then picks again and reconnects as after a network change, so requests and sockets move there. */
  function moveCloser(url: string) {
    if (!awake || cancelled()) return
    lastWorking = url
    changed({ lastWorking })
    networkChanged()
  }

  /** Picks an address again while the server stays unreachable, waiting longer each time. */
  function reprobe() {
    if (cancelReprobe !== null || !awake || cancelled()) return
    cancelReprobe = later(() => void reprobeNow(), reprobeMs)
    reprobeMs = Math.min(reprobeMs * 2, REPROBE_MAX_MS)
  }

  async function reprobeNow() {
    cancelReprobe = null
    await pick()
    if (cancelled() || !awake || store.getState().connection !== "unreachable") return
    await store.getState().refresh()
    if (cancelled()) return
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
      const body: unknown = await response.json()
      addresses = parseAddresses(body)
      direct.setState(parseDirect(body), true)
      changed({ addresses })
    } catch (error) {
      console.debug("Caudra kept the addresses it knew", error)
    }
  }

  /** The server's HTTPS `caudra connect` origin, whose certificate names it, when it listed one. */
  function httpsConnect(): string | null {
    const connect = addresses.find((address) => address.kind === "connect" && new URL(address.url).protocol === HTTPS)
    return connect === undefined ? null : new URL(connect.url).origin
  }

  /**
   * Where a device that signed in before servers handed out a pairing with
   * the token asks for one: the address it last signed in at, else the
   * server's HTTPS `caudra connect` address.
   * Any other address could belong to another computer, so it never asks there.
   */
  function learningOrigin(): string | null {
    return trust.signedInAt() ?? httpsConnect()
  }

  /** Keeps what lets the server prove itself at another address later. A server too old to give it answers 404, and is asked again next time. */
  async function learnPairing() {
    const from = learningOrigin()
    if (learning || from === null) return
    learning = true
    try {
      const response = await signedIn(fetchAt(from), storage)(PAIRING_PATH)
      const body: unknown = await response.json()
      if (cancelled() || storedPairing(storage).kind !== "none") return
      trust.learn(body)
      invalidate()
    } catch (error) {
      console.debug("Caudra has no pairing to check its server by", error)
    } finally {
      learning = false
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

  async function resume() {
    awake = true
    await pick()
    if (!awake || cancelled()) return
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
  }

  function pause() {
    saveCopy()
    awake = false
    invalidate()
    stopReprobing()
    upgrade.stop()
    holePunch.stop()
    gate.close()
    store.getState().incognito.interruptAll()
    store.getState().stopEvents()
    for (const socket of sockets) socket.close()
  }

  /** Any network event may mean another network that looks the same, so no proof over plain HTTP counts any more, and the next request proves its address again. */
  function networkHeard() {
    if (!awake) return
    trust.moved()
    refreshMedia()
  }

  /** A server proved on the network the phone just left proves nothing on this one, so the app checks again as it does after waking. */
  function networkChanged() {
    if (awake) void restart()
  }

  function restart(): Promise<void> {
    dropNearby()
    holePunch.forget()
    if (socketTransports.getState()[origin.host] === "punched") socketTransports.setState({ [origin.host]: undefined })
    pause()
    return resume()
  }

  async function wake() {
    stopWatching ??= watchNetwork(expoNetwork, { heard: networkHeard, changed: networkChanged })
    stopHearingSockets ??= hearOpenings(socketOpened)
    await resume()
  }

  /** Where a sign-out goes: the address that proves itself, or once the pairing was cancelled, only one that proved itself already, without probing. With none, the app forgets the device and leaves it listed on the server. */
  async function signOutVia(): Promise<Fetch | null> {
    if (!cancelled()) {
      await pick()
      return addressedFetch
    }
    const proved = [trust.signedInAt(), origin.origin].find((at) => at !== null && trust.proved(at))
    return proved == null ? null : fetchAt(proved)
  }

  return {
    id: server.id,
    store,
    storage,
    probeFailure,
    probes,
    media,
    route: chosenRoute,
    direct,
    nearbyHost,
    groupedSessions: (group, cursor) => sessionsApi(serverFetch, storage, nodeOf(group)).grouped(group.sessions, cursor),
    request: async (path, init) => {
      const send = signedIn(serverFetch, storage)
      try {
        return await send(path, init)
      } catch (error) {
        if (!(error instanceof NoAnswer)) throw error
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
    wake,
    reconnect: () => {
      closestFirst = true
      return stopWatching === null ? wake() : restart()
    },
    suspend: () => {
      stopWatching?.()
      stopWatching = null
      stopHearingSockets?.()
      stopHearingSockets = null
      pause()
    },
    signOut: async () => {
      store.getState().incognito.discardAll()
      const send = await signOutVia()
      push?.bindAnswers(server.id, null)
      if (send === null) return
      const devices = devicesApi(send, storage)
      const current = (await devices.list()).find((device) => device.current)
      if (current) await devices.signOut(current.id)
    },
  }
}
