import { afterEach, expect, spyOn, test } from "bun:test"

import { ABNORMAL_CLOSURE, INVALID_STATE_ERROR, NORMAL_CLOSURE, offerNativeSockets, openSocket, READY_STATE, type Socket, type SocketEventMap } from "@/transport/socket"
import { BACKLOGGED, REFUSED, UNAVAILABLE, type QuicEvent, type QuicModule } from "../../modules/quic/protocol"
import { createQuicSockets, openPlatformSocket, type NearbyRoute, type SocketTransport } from "~/servers/quic-sockets"

const HOST = "quiet-otter.d.caudra.net"
const SOCKET_URL = `wss://${HOST}/api/acp?node=self`
const OTHER_SOCKET_URL = "wss://loud-heron.d.caudra.net/api/acp?node=self"
const PROTOCOLS = ["caudra.acp", "caudra.ticket.AAAA"]
const BYE = "bye"
const OPENED: QuicEvent = { id: 0, type: "opened", protocol: PROTOCOLS[0]! }
const UNANSWERED: QuicEvent = { id: 0, type: "unanswered", unreached: "timedOut", reason: "" }
const LOST: SocketEventMap["close"] = { code: ABNORMAL_CLOSURE, reason: "", wasClean: false }
const NOT_A_STRING = "The URL is not a string"
const HTTPS_PORT = 443
const NEARBY: NearbyRoute = { address: "100.64.0.2:41641", origin: "http://100.64.0.2:22837" }
const NEARBY_SOCKET_URL = `${NEARBY.origin.replace("http:", "ws:")}/api/acp?node=self`

const realWebSocket = globalThis.WebSocket

afterEach(() => {
  globalThis.WebSocket = realWebSocket
  offerNativeSockets(null)
})

/** A quic module the test answers for, as the native side would. */
function fakeQuic() {
  const calls = { opened: [] as string[], sent: [] as (string | number[])[], closed: [] as [number | null, string][], released: [] as number[], pinned: [] as [string, number, string[]][] }
  let refusal: unknown = null
  let sendRefusal: unknown = null
  let releaseRefused = false
  let socketEvents: (event: QuicEvent) => void = () => {}
  let networkEvents: () => void = () => {}
  const addListener = ((event: string, listener: never) => {
    if (event === "onSocketEvent") socketEvents = listener
    else networkEvents = listener
    return { remove: () => {} }
  }) as QuicModule["addListener"]
  const sent = (message: string | number[]) => {
    if (sendRefusal !== null) throw sendRefusal
    calls.sent.push(message)
  }
  const native: QuicModule = {
    open: (_, url) => {
      if (refusal !== null) throw refusal
      calls.opened.push(url)
    },
    sendText: (_, text) => sent(text),
    sendBinary: (_, data) => sent([...data]),
    close: (_, code, reason) => void calls.closed.push([code, reason]),
    release: (id) => {
      calls.released.push(id)
      if (releaseRefused) throw new Error("released twice")
    },
    pin: (host, port, candidates) => void calls.pinned.push([host, port, candidates]),
    addListener,
  }
  const coded = (code: string | null) => (code === null ? null : Object.assign(new Error(code), { code }))
  return {
    native,
    calls,
    refuse: (code: string | null) => {
      refusal = coded(code)
    },
    throwOnOpen: (error: unknown) => {
      refusal = error
    },
    refuseSends: (code: string | null) => {
      sendRefusal = coded(code)
    },
    refuseReleases: () => {
      releaseRefused = true
    },
    tell: (event: QuicEvent) => socketEvents(event),
    moved: () => networkEvents(),
  }
}

/** WebSockets the transport opened, by URL and protocols. */
function webSockets() {
  const opened: { url: string; protocols: readonly string[]; socket: Socket }[] = []
  const open = (url: URL, protocols: readonly string[]) => {
    const target = new EventTarget()
    const socket: Socket = {
      readyState: 0,
      binaryType: "blob",
      send: () => {},
      close: () => {},
      addEventListener: (type, listener) => target.addEventListener(type, (event) => listener((event as CustomEvent).detail)),
      removeEventListener: () => {},
    }
    opened.push({ url: url.href, protocols, socket: Object.assign(socket, { emit: (type: string, detail: unknown) => target.dispatchEvent(new CustomEvent(type, { detail })) }) })
    return socket
  }
  return { opened, open }
}

function transport(native: (quic: ReturnType<typeof fakeQuic>) => QuicModule | null = (quic) => quic.native) {
  const quic = fakeQuic()
  const web = webSockets()
  const heard: [string, SocketTransport, number][] = []
  const sockets = createQuicSockets(native(quic), web.open, (host, over, socket) => heard.push([host, over, socket]))
  return { quic, web, heard, nearby: sockets.nearby, begun: sockets.begun, open: (url = SOCKET_URL) => sockets.open(new URL(url), PROTOCOLS) }
}

/** Every event `socket` dispatches, in order. */
function recorded(socket: Socket) {
  const events: (keyof SocketEventMap | SocketEventMap["close"] | unknown)[] = []
  socket.addEventListener("open", () => events.push("open"))
  socket.addEventListener("message", (event) => events.push(event.data))
  socket.addEventListener("error", () => events.push("error"))
  socket.addEventListener("close", (event) => events.push(event))
  return events
}

function settled(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve))
}

/** A platform WebSocket that takes the URL as a string only, as React Native's does. */
class StrictWebSocket extends EventTarget {
  static made: string[] = []
  binaryType = "blob"
  constructor(url: unknown) {
    super()
    if (typeof url !== "string") throw new TypeError(NOT_A_STRING)
    StrictWebSocket.made.push(url)
  }
}

test.each([
  ["a connect address over wss", SOCKET_URL, true],
  ["a connect address over plain ws", `ws://${HOST}/api/acp`, false],
  ["a direct address", "wss://192.168.1.20:22837/api/acp", false],
  ["the user's own TLS host", "wss://caudra.example.com/api/acp", false],
  ["a Tailscale name", "wss://laptop.tail1234.ts.net/api/acp", false],
  ["a name that only ends like a connect address", "wss://evild.caudra.net/api/acp", false],
])("a socket to %s opens over QUIC only there", (_, url, native) => {
  const { quic, open } = transport()

  const socket = open(url)

  expect(socket !== null).toBe(native)
  expect(quic.calls.opened).toEqual(native ? [url] : [])
})

test("without the quic module every socket opens as a WebSocket", () => {
  expect(createQuicSockets(null, webSockets().open).open(new URL(SOCKET_URL), PROTOCOLS)).toBeNull()
})

test("a module that cannot start opens that socket and every later one as a WebSocket, whatever the network", () => {
  const { quic, open } = transport()
  quic.refuse(UNAVAILABLE)

  expect(open()).toBeNull()
  quic.refuse(null)
  quic.moved()
  expect(open()).toBeNull()
  expect(quic.calls.opened).toEqual([])
})

test.each([
  ["refuses the socket", Object.assign(new Error(REFUSED), { code: REFUSED })],
  ["fails in another way", new TypeError("unexpected")],
])("a module that %s fails it as a refused WebSocket fails, without a WebSocket, and later sockets still try QUIC", async (_, error) => {
  const { quic, web, open } = transport()
  quic.throwOnOpen(error)

  const socket = open()!
  const events = recorded(socket)
  expect(events).toEqual([])
  await settled()

  expect(events).toEqual(["error", LOST])
  expect(socket.readyState).toBe(READY_STATE.closed)
  expect(web.opened).toEqual([])
  quic.refuse(null)
  expect(open()).not.toBeNull()
})

test("an opening that never went out hands the socket to a WebSocket, and later sockets to that host skip QUIC until the network changes", () => {
  const { quic, web, open } = transport()
  const socket = open()!
  const events = recorded(socket)
  socket.binaryType = "arraybuffer"

  quic.tell(UNANSWERED)

  expect(quic.calls.released).toEqual([0])
  expect(web.opened.map(({ url, protocols }) => [url, protocols])).toEqual([[SOCKET_URL, PROTOCOLS]])
  const fallback = web.opened[0]!.socket as Socket & { emit: (type: string, detail: unknown) => void }
  expect(fallback.binaryType).toBe("arraybuffer")
  fallback.emit("open", {})
  expect(events).toEqual(["open"])
  expect(open()).toBeNull()
  expect(open(OTHER_SOCKET_URL)).not.toBeNull()
  quic.moved()
  expect(open()).not.toBeNull()
})

test("the app hears whether each socket to a connect host opened over QUIC or as a WebSocket, numbered as they began, and nothing for other hosts", () => {
  const { quic, heard, begun, open } = transport()
  open("wss://192.168.1.20:22837/api/acp")
  open()
  expect(heard).toEqual([])

  quic.tell(OPENED)
  open()
  quic.tell({ ...UNANSWERED, id: 1 })
  open()
  quic.refuse(UNAVAILABLE)
  open(OTHER_SOCKET_URL)

  expect(heard).toEqual([[HOST, "quic", 0], [HOST, "websocket", 1], [HOST, "websocket", 2], [new URL(OTHER_SOCKET_URL).host, "websocket", 3]])
  expect(begun()).toBe(4)
})

test("a socket that opened past the relay, through a hole a punch made, is heard as punched", () => {
  const { quic, heard, open } = transport()
  open()
  open()

  quic.tell({ ...OPENED, direct: true })
  quic.tell({ ...OPENED, id: 1, direct: false })

  expect(heard).toEqual([[HOST, "punched", 0], [HOST, "quic", 1]])
})

test("a socket after one that went unanswered opens as a platform WebSocket given its URL as a string", () => {
  const quic = fakeQuic()
  globalThis.WebSocket = StrictWebSocket as unknown as typeof WebSocket
  StrictWebSocket.made = []
  offerNativeSockets(createQuicSockets(quic.native, openPlatformSocket).open)

  openSocket(SOCKET_URL, PROTOCOLS)
  quic.tell(UNANSWERED)
  const second = openSocket(SOCKET_URL, PROTOCOLS)

  expect(second).toBeInstanceOf(StrictWebSocket)
  expect(StrictWebSocket.made).toEqual([SOCKET_URL, SOCKET_URL])
})

test.each([
  ["before", true],
  ["after", false],
])("an opening that goes unanswered %s the network changes falls back, and marks the host failed only on its own network", (_, beforeMove) => {
  const { quic, web, open } = transport()
  open()

  if (beforeMove) quic.tell(UNANSWERED)
  quic.moved()
  if (!beforeMove) quic.tell(UNANSWERED)

  expect(web.opened.map(({ url }) => url)).toEqual([SOCKET_URL])
  expect(open()).not.toBeNull()
})

test("a socket lost after its opening went out closes with 1006 and never falls back", () => {
  const { quic, web, open } = transport()
  const socket = open()!
  const events = recorded(socket)

  quic.tell(OPENED)
  quic.tell({ id: 0, type: "closed", code: ABNORMAL_CLOSURE, reason: "", clean: false })

  expect(events).toEqual(["open", "error", LOST])
  expect(socket.readyState).toBe(READY_STATE.closed)
  expect(quic.calls.released).toEqual([0])
  expect(web.opened).toEqual([])
  expect(open()).not.toBeNull()
})

test("a socket whose first event is a lost connection closes with 1006, without a WebSocket", () => {
  const { quic, web, open } = transport()
  const socket = open()!
  const events = recorded(socket)

  quic.tell({ id: 0, type: "closed", code: ABNORMAL_CLOSURE, reason: "", clean: false })

  expect(events).toEqual(["error", LOST])
  expect(web.opened).toEqual([])
  expect(open()).not.toBeNull()
})

test("a socket closed before it opened ends unclean, without a WebSocket", () => {
  const { quic, web, open } = transport()
  const socket = open()!
  const events = recorded(socket)

  socket.close()
  quic.tell({ id: 0, type: "unanswered", unreached: "connection", reason: "" })

  expect(quic.calls.closed).toEqual([[null, ""]])
  expect(events).toEqual(["error", LOST])
  expect(web.opened).toEqual([])
})

test("a socket closed while its opening is answered never opens", () => {
  const { quic, open } = transport()
  const socket = open()!
  const events = recorded(socket)

  socket.close()
  quic.tell(OPENED)
  quic.tell({ id: 0, type: "text", text: "late" })
  quic.tell({ id: 0, type: "closed", code: ABNORMAL_CLOSURE, reason: "", clean: false })

  expect(events).toEqual(["error", LOST])
})

test("a send the socket cannot hold closes it at once and ends it abnormally", async () => {
  const debug = spyOn(console, "debug").mockImplementation(() => {})
  const { quic, open } = transport()
  const socket = open()!
  const events = recorded(socket)
  quic.tell(OPENED)
  quic.refuseSends(BACKLOGGED)

  socket.send("too much")

  expect(socket.readyState).toBe(READY_STATE.closing)
  expect(quic.calls.released).toEqual([0])
  socket.send("more")
  await settled()
  expect(events).toEqual(["open", "error", LOST])
  expect(socket.readyState).toBe(READY_STATE.closed)
  expect(debug).toHaveBeenCalledTimes(1)
  expect(JSON.stringify(debug.mock.calls)).not.toContain(HOST)
  debug.mockRestore()
})

test("a socket ends once with its native close even when freeing it throws", () => {
  const { quic, open } = transport()
  const socket = open()!
  const events = recorded(socket)
  quic.tell(OPENED)
  quic.refuseReleases()

  quic.tell({ id: 0, type: "closed", code: NORMAL_CLOSURE, reason: BYE, clean: true })
  quic.tell({ id: 0, type: "closed", code: NORMAL_CLOSURE, reason: BYE, clean: true })

  expect(events).toEqual(["open", { code: NORMAL_CLOSURE, reason: BYE, wasClean: true }])
  expect(quic.calls.released).toEqual([0])
})

test("a socket whose backlog filled ends once even when freeing it throws", async () => {
  const debug = spyOn(console, "debug").mockImplementation(() => {})
  const { quic, open } = transport()
  const socket = open()!
  const events = recorded(socket)
  quic.tell(OPENED)
  quic.refuseSends(BACKLOGGED)
  quic.refuseReleases()

  socket.send("too much")
  quic.tell({ id: 0, type: "closed", code: ABNORMAL_CLOSURE, reason: "", clean: false })
  await settled()

  expect(events).toEqual(["open", "error", LOST])
  debug.mockRestore()
})

test.each([
  ["arraybuffer", "a typed array", new Uint8Array([9, 8, 7, 6]).subarray(1)],
  ["arraybuffer", "a data view", new DataView(new Uint8Array([9, 8, 7, 6]).buffer, 1)],
  ["blob", "an array buffer", new Uint8Array([8, 7, 6]).buffer],
])("a socket of binary type %s hands a binary message from %s over as an ArrayBuffer of its bytes", (binaryType, _, data) => {
  const { quic, open } = transport()
  const socket = open()!
  socket.binaryType = binaryType as Socket["binaryType"]
  const events = recorded(socket)

  quic.tell(OPENED)
  quic.tell({ id: 0, type: "binary", data })

  const [, binary] = events
  expect(binary).toBeInstanceOf(ArrayBuffer)
  expect([...new Uint8Array(binary as ArrayBuffer)]).toEqual([8, 7, 6])
})

test("an open socket carries text and binary messages both ways and closes cleanly", () => {
  const { quic, open } = transport()
  const socket = open()!
  socket.binaryType = "arraybuffer"
  const events = recorded(socket)
  expect(() => socket.send("early")).toThrow(expect.objectContaining({ name: INVALID_STATE_ERROR }))

  quic.tell(OPENED)
  socket.send("hello")
  socket.send(new Uint8Array([1, 2, 3]))
  quic.tell({ id: 0, type: "text", text: "hi" })
  socket.close(NORMAL_CLOSURE, BYE)
  quic.tell({ id: 0, type: "closed", code: NORMAL_CLOSURE, reason: BYE, clean: true })

  expect(quic.calls.sent).toEqual(["hello", [1, 2, 3]])
  expect(quic.calls.closed).toEqual([[NORMAL_CLOSURE, BYE]])
  expect(events).toEqual(["open", "hi", { code: NORMAL_CLOSURE, reason: BYE, wasClean: true }])
})

test("a host on a nearby route pins its sockets to the route's address before each, and they are heard over QUIC, not punched", () => {
  const { quic, heard, nearby, open } = transport()

  expect(nearby(HOST, NEARBY)).toBe(true)
  open()
  expect(nearby(HOST, NEARBY)).toBe(true)
  quic.tell({ ...OPENED, direct: true })

  expect(quic.calls.pinned).toEqual([[HOST, HTTPS_PORT, [NEARBY.address]], [HOST, HTTPS_PORT, [NEARBY.address]]])
  expect(quic.calls.opened).toEqual([SOCKET_URL])
  expect(heard).toEqual([[HOST, "quic", 0]])
})

test.each<[string, (quic: ReturnType<typeof fakeQuic>) => QuicModule | null]>([
  ["a module without pin, as on iOS", (quic) => ({ ...quic.native, pin: undefined })],
  ["no quic module", () => null],
])("with %s no route is nearby, so sockets open at the address the app picked", (_, native) => {
  const { quic, nearby } = transport(native)

  expect(nearby(HOST, NEARBY)).toBe(false)
  expect(quic.calls.pinned).toEqual([])
})

test("a nearby opening that never went out opens a WebSocket at the route's origin, never the relay, and later sockets skip the route until the network changes", () => {
  const { quic, web, nearby, open } = transport()
  nearby(HOST, NEARBY)
  open()

  quic.tell(UNANSWERED)

  expect(web.opened.map(({ url, protocols }) => [url, protocols])).toEqual([[NEARBY_SOCKET_URL, PROTOCOLS]])
  expect(nearby(HOST, NEARBY)).toBe(false)
  expect(quic.calls.pinned.at(-1)).toEqual([HOST, HTTPS_PORT, []])
  quic.moved()
  expect(nearby(HOST, NEARBY)).toBe(true)
})

test("a module that cannot start opens a nearby socket as a WebSocket at the route's origin", () => {
  const { quic, web, nearby, open } = transport()
  nearby(HOST, NEARBY)
  quic.refuse(UNAVAILABLE)

  open()

  expect(web.opened.map(({ url }) => url)).toEqual([NEARBY_SOCKET_URL])
  expect(nearby(HOST, NEARBY)).toBe(false)
})

test.each<[string, (sockets: ReturnType<typeof transport>) => void]>([
  ["a pin the module made after it moved, before it said so", ({ quic }) => quic.moved()],
  ["a pin made again after the network change", ({ quic, nearby }) => {
    quic.moved()
    nearby(HOST, NEARBY)
  }],
])("leaving a nearby route unpins %s", (_, between) => {
  const sockets = transport()
  sockets.nearby(HOST, NEARBY)
  between(sockets)

  expect(sockets.nearby(HOST, null)).toBe(false)
  expect(sockets.quic.calls.pinned.at(-1)).toEqual([HOST, HTTPS_PORT, []])
})

test("leaving a nearby route unpins its host each time, and a network change forgets the route", () => {
  const { quic, web, nearby, open } = transport()
  nearby(HOST, NEARBY)

  expect(nearby(HOST, null)).toBe(false)
  expect(nearby(HOST, null)).toBe(false)
  expect(quic.calls.pinned).toEqual([[HOST, HTTPS_PORT, [NEARBY.address]], [HOST, HTTPS_PORT, []], [HOST, HTTPS_PORT, []]])

  nearby(HOST, NEARBY)
  quic.moved()
  open()
  quic.tell(UNANSWERED)
  expect(web.opened.map(({ url }) => url)).toEqual([SOCKET_URL])
})
