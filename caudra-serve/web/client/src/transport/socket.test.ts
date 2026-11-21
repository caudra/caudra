import { afterEach, expect, jest, test } from "bun:test"

import { closePayload, MAX_REASON_BYTES, MessageReader, NO_STATUS, PROTOCOL_ERROR, type Received } from "@/transport/frames"
import {
  ABNORMAL_CLOSURE,
  CLOSE_TIMEOUT_MS,
  INVALID_ACCESS_ERROR,
  NORMAL_CLOSURE,
  offerNativeSockets,
  offerWebTransport,
  openSocket,
  sessionUrl,
  SYNTAX_ERROR,
  triesWebTransport,
  WEBTRANSPORT_TIMEOUT_MS,
  type BidirectionalStream,
  type Session,
  type Socket,
  type SocketEventMap,
} from "@/transport/socket"

const URL_TEXT = "wss://quiet-otter.d.caudra.net/api/acp?node=self"
const PROTOCOLS = ["caudra.acp", "caudra.ticket.AAAA"]
const SESSION_URL = "https://quiet-otter.d.caudra.net/api/acp?node=self&sec-websocket-protocol=caudra.acp%2C+caudra.ticket.AAAA"
const BYE = "bye"
const GOING_AWAY = 1001
const encoder = new TextEncoder()

/** A session whose one stream the test reads and writes as the server. */
class FakeSession implements Session {
  readonly ready: Promise<unknown>
  readonly closed: Promise<void>
  private closing!: () => void
  protected readonly toServer = new TransformStream<Uint8Array, Uint8Array>()
  protected readonly toPage = new TransformStream<Uint8Array, Uint8Array>()
  private readonly received: Received[] = []
  private readonly frames = new MessageReader("client")
  private readonly reader = this.toServer.readable.getReader()
  private readonly writer = this.toPage.writable.getWriter()

  constructor(ready: Promise<unknown>) {
    this.ready = ready
    this.closed = new Promise((resolve) => { this.closing = resolve })
  }

  async createBidirectionalStream(): Promise<BidirectionalStream> {
    return { readable: this.toPage.readable, writable: this.toServer.writable }
  }

  close() {
    this.closing()
  }

  /** The next message the page sent. */
  async next(): Promise<Received> {
    while (this.received.length === 0) {
      const chunk = await this.reader.read()
      if (chunk.done) throw new Error("The page ended its stream")
      this.received.push(...this.frames.push(chunk.value))
    }
    return this.received.shift()!
  }

  /** Sends one unmasked frame, as a server does. */
  send(first: number, payload: Uint8Array) {
    void this.writer.write(new Uint8Array([first, payload.length, ...payload]))
  }

  /** Closes as the server does, with `code` on the wire whatever it is. */
  sendClose(code: number) {
    const payload = new Uint8Array(2)
    new DataView(payload.buffer).setUint16(0, code)
    this.send(0x88, payload)
  }

  end() {
    void this.writer.close()
  }
}

/** A session the server took, whose stream then never opens. */
class StreamlessSession extends FakeSession {
  override async createBidirectionalStream(): Promise<BidirectionalStream> {
    throw new Error("The session ended")
  }
}

/** A session whose stream to the server takes frames but never finishes. */
class StuckSession extends FakeSession {
  override async createBidirectionalStream(): Promise<BidirectionalStream> {
    const writable = new WritableStream<Uint8Array>({ close: () => new Promise(() => {}) })
    return { readable: this.toPage.readable, writable }
  }
}

/** A session that hands over its stream when the test says. */
class HeldStreamSession extends FakeSession {
  private asked!: () => void
  readonly streamAsked = new Promise<void>((resolve) => { this.asked = resolve })
  private give!: (stream: BidirectionalStream) => void

  override createBidirectionalStream(): Promise<BidirectionalStream> {
    this.asked()
    return new Promise((resolve) => { this.give = resolve })
  }

  giveStream() {
    this.give({ readable: this.toPage.readable, writable: this.toServer.writable })
  }
}

class FakeSocket extends EventTarget {
  static created: ((socket: FakeSocket) => void) | null = null
  readonly OPEN = 1
  readyState = 0
  binaryType = "blob"
  readonly url: string
  readonly protocols: string[]
  /** Takes the URL as a string only, as React Native's WebSocket does. */
  constructor(url: string, protocols: string[]) {
    super()
    if (typeof url !== "string") throw new TypeError("The URL is not a string")
    this.url = url
    this.protocols = protocols
    FakeSocket.created?.(this)
  }
  send() {}
  close() {}
}

const realWebSocket = globalThis.WebSocket

afterEach(() => {
  globalThis.WebSocket = realWebSocket
  FakeSocket.created = null
  offerWebTransport(null)
  offerNativeSockets(null)
  jest.useRealTimers()
})

function next<K extends keyof SocketEventMap>(socket: Socket, type: K): Promise<SocketEventMap[K]> {
  return new Promise((resolve) => socket.addEventListener(type, resolve))
}

function failed(socket: Socket): Promise<SocketEventMap["close"]> {
  return new Promise((resolve) => {
    socket.addEventListener("error", () => socket.addEventListener("close", resolve))
  })
}

function webSocketCreated(): Promise<FakeSocket> {
  globalThis.WebSocket = FakeSocket as unknown as typeof WebSocket
  return new Promise((resolve) => { FakeSocket.created = resolve })
}

/** A socket over a session that opened, with the ping the page sends
 * first already read. */
async function opened(): Promise<{ socket: Socket; session: FakeSession; url: string }> {
  const session = new FakeSession(Promise.resolve())
  let url = ""
  offerWebTransport((opening) => {
    url = opening
    return session
  })
  const socket = openSocket(URL_TEXT, PROTOCOLS)
  await next(socket, "open")
  expect(await session.next()).toEqual({ kind: "ping", payload: new Uint8Array(0) })
  return { socket, session, url }
}

test.each([
  ["it carries", true],
  ["it does not carry", false],
])("an app's own transport opens the sockets %s, and a WebSocket the others", async (_, carries) => {
  const native = new FakeSocket(URL_TEXT, PROTOCOLS) as unknown as Socket
  const opened: [string, readonly string[]][] = []
  offerNativeSockets((url, protocols) => {
    opened.push([url.href, protocols])
    return carries ? native : null
  })
  const webSocket = webSocketCreated()

  const socket = openSocket(URL_TEXT, PROTOCOLS)

  expect(opened).toEqual([[URL_TEXT, PROTOCOLS]])
  if (carries) expect(socket).toBe(native)
  else expect(socket).toBe((await webSocket) as unknown as Socket)
})

test("a WebTransport opening names the subprotocols in its query", () => {
  expect(sessionUrl(new URL(URL_TEXT), PROTOCOLS)).toBe(SESSION_URL)
})

test.each([
  ["offered over wss", true, URL_TEXT, true],
  ["not offered", false, URL_TEXT, false],
  ["offered over plain ws", true, "ws://127.0.0.1:4000/api/acp?node=self", false],
])("a socket %s tries WebTransport as it should", (_, offered, url, expected) => {
  offerWebTransport(offered ? () => new FakeSession(new Promise(() => {})) : null)

  expect(triesWebTransport(new URL(url))).toBe(expected)
})

test("a socket over WebTransport carries WebSocket frames both ways", async () => {
  const { socket, session, url } = await opened()
  socket.binaryType = "arraybuffer"

  socket.send("hello")
  expect(await session.next()).toEqual({ kind: "text", data: "hello" })
  const message = next(socket, "message")
  session.send(0x82, new Uint8Array([1, 2, 3]))
  expect(new Uint8Array((await message).data as ArrayBuffer)).toEqual(new Uint8Array([1, 2, 3]))
  session.send(0x89, encoder.encode("are you there"))
  expect(await session.next()).toEqual({ kind: "pong" })

  expect(url).toBe(SESSION_URL)
  expect(socket.readyState).toBe(WebSocket.OPEN)
})

test("the server's close frame is answered and closes the socket and its session", async () => {
  const { socket, session } = await opened()
  const closed = next(socket, "close")

  session.send(0x88, closePayload(NORMAL_CLOSURE, BYE))

  expect(await closed).toEqual({ code: NORMAL_CLOSURE, reason: BYE, wasClean: true })
  expect(await session.next()).toEqual({ kind: "close", code: NORMAL_CLOSURE, reason: "" })
  await session.closed
  expect(socket.readyState).toBe(WebSocket.CLOSED)
})

test("the page's close sends a close frame and ends once the server answers", async () => {
  const { socket, session } = await opened()
  const closed = next(socket, "close")

  socket.close(NORMAL_CLOSURE, BYE)
  expect(socket.readyState).toBe(WebSocket.CLOSING)
  expect(await session.next()).toEqual({ kind: "close", code: NORMAL_CLOSURE, reason: BYE })
  session.send(0x88, closePayload(NORMAL_CLOSURE))

  expect(await closed).toEqual({ code: NORMAL_CLOSURE, reason: "", wasClean: true })
})

test("a stream that ends without a close frame fails the socket", async () => {
  const { socket, session } = await opened()
  const closed = failed(socket)

  session.end()

  expect(await closed).toEqual({ code: ABNORMAL_CLOSURE, reason: "", wasClean: false })
})

test("a refused session falls back to a WebSocket for that socket only", async () => {
  const created = webSocketCreated()
  offerWebTransport(() => new FakeSession(Promise.reject(new Error("refused"))))

  const socket = openSocket(URL_TEXT, PROTOCOLS)
  const fallback = await created
  const opening = next(socket, "open")
  fallback.dispatchEvent(new Event("open"))
  await opening

  expect(fallback.url.toString()).toBe(URL_TEXT)
  expect(fallback.protocols).toEqual(PROTOCOLS)
  expect(triesWebTransport(new URL(URL_TEXT))).toBe(true)
})

test("a page that cannot make a WebTransport session falls back and stops trying", async () => {
  const created = webSocketCreated()
  offerWebTransport(() => {
    throw new TypeError("WebTransport is not defined")
  })

  openSocket(URL_TEXT, PROTOCOLS)

  expect((await created).url.toString()).toBe(URL_TEXT)
  expect(triesWebTransport(new URL(URL_TEXT))).toBe(false)
  expect(openSocket(URL_TEXT, PROTOCOLS)).toBeInstanceOf(FakeSocket)
})

test("a session the server took that then fails fails the socket without a WebSocket", async () => {
  let webSockets = 0
  globalThis.WebSocket = FakeSocket as unknown as typeof WebSocket
  FakeSocket.created = () => webSockets++
  offerWebTransport(() => new StreamlessSession(Promise.resolve()))

  const socket = openSocket(URL_TEXT, PROTOCOLS)

  expect(await failed(socket)).toEqual({ code: ABNORMAL_CLOSURE, reason: "", wasClean: false })
  expect(socket.readyState).toBe(realWebSocket.CLOSED)
  expect(webSockets).toBe(0)
  expect(triesWebTransport(new URL(URL_TEXT))).toBe(true)
})

test("a fallback WebSocket that cannot be made fails the socket", async () => {
  globalThis.WebSocket = class {
    constructor() {
      throw new SyntaxError("The URL is not valid")
    }
  } as unknown as typeof WebSocket
  offerWebTransport(() => new FakeSession(Promise.reject(new Error("refused"))))

  const socket = openSocket(URL_TEXT, PROTOCOLS)

  expect(await failed(socket)).toEqual({ code: ABNORMAL_CLOSURE, reason: "", wasClean: false })
  expect(socket.readyState).toBe(realWebSocket.CLOSED)
})

test("a session that does not open in time falls back to a WebSocket", async () => {
  jest.useFakeTimers()
  const created = webSocketCreated()
  let session: FakeSession | null = null
  offerWebTransport(() => session = new FakeSession(new Promise(() => {})))

  openSocket(URL_TEXT, PROTOCOLS)
  jest.advanceTimersByTime(WEBTRANSPORT_TIMEOUT_MS)

  expect((await created).url.toString()).toBe(URL_TEXT)
  await session!.closed
  expect(triesWebTransport(new URL(URL_TEXT))).toBe(false)
})

test("a socket closed while its session opens closes abnormally and never opens", async () => {
  offerWebTransport(() => new FakeSession(new Promise(() => {})))
  const socket = openSocket(URL_TEXT, PROTOCOLS)
  let opens = 0
  socket.addEventListener("open", () => opens++)
  const closed = next(socket, "close")

  socket.close()

  expect(await closed).toEqual({ code: ABNORMAL_CLOSURE, reason: "", wasClean: false })
  expect(socket.readyState).toBe(WebSocket.CLOSED)
  expect(opens).toBe(0)
})

test.each([
  ["code 1005", NO_STATUS, "", INVALID_ACCESS_ERROR],
  ["code 2999", 2999, "", INVALID_ACCESS_ERROR],
  ["code 5000", 5000, "", INVALID_ACCESS_ERROR],
  ["a reason over 123 bytes", NORMAL_CLOSURE, "x".repeat(MAX_REASON_BYTES + 1), SYNTAX_ERROR],
])("closing with %s throws as a WebSocket does and leaves the socket open", async (_, code, reason, name) => {
  const { socket } = await opened()

  expect(() => socket.close(code, reason)).toThrow(expect.objectContaining({ name }))
  expect(socket.readyState).toBe(WebSocket.OPEN)
})

test("closing a socket that is still opening checks its code too", () => {
  offerWebTransport(() => new FakeSession(new Promise(() => {})))
  const socket = openSocket(URL_TEXT, PROTOCOLS)

  expect(() => socket.close(NO_STATUS)).toThrow(expect.objectContaining({ name: INVALID_ACCESS_ERROR }))
  expect(socket.readyState).toBe(WebSocket.CONNECTING)
})

test("a reason without a code closes normally", async () => {
  const { socket, session } = await opened()
  const reason = "é".repeat(MAX_REASON_BYTES / 2)

  socket.close(undefined, reason)

  expect(await session.next()).toEqual({ kind: "close", code: NORMAL_CLOSURE, reason })
})

test("an empty close frame from the server is answered with an empty one", async () => {
  const { socket, session } = await opened()
  const closed = next(socket, "close")

  session.send(0x88, new Uint8Array(0))

  expect(await closed).toEqual({ code: NO_STATUS, reason: "", wasClean: true })
  expect(await session.next()).toEqual({ kind: "close", code: NO_STATUS, reason: "" })
})

test("a close code the server may not send fails the socket as a protocol error", async () => {
  const { socket, session } = await opened()
  const closed = failed(socket)

  session.sendClose(NO_STATUS)

  expect(await closed).toMatchObject({ code: PROTOCOL_ERROR, wasClean: false })
  expect(await session.next()).toEqual({ kind: "close", code: PROTOCOL_ERROR, reason: "" })
  await session.closed
})

test("a protocol error lets its close frame out before the session ends, within the close timeout", async () => {
  const session = new StuckSession(Promise.resolve())
  offerWebTransport(() => session)
  const socket = openSocket(URL_TEXT, PROTOCOLS)
  await next(socket, "open")
  const closed = failed(socket)
  let ended = false
  void session.closed.then(() => { ended = true })
  jest.useFakeTimers()

  session.sendClose(NO_STATUS)
  expect((await closed).code).toBe(PROTOCOL_ERROR)
  expect(ended).toBe(false)
  jest.advanceTimersByTime(CLOSE_TIMEOUT_MS)

  await session.closed
})

test("a socket closed as its stream arrives never opens and ends its session", async () => {
  const session = new HeldStreamSession(Promise.resolve())
  offerWebTransport(() => session)
  const socket = openSocket(URL_TEXT, PROTOCOLS)
  let opens = 0
  socket.addEventListener("open", () => opens++)
  const closed = failed(socket)
  await session.streamAsked

  session.giveStream()
  socket.close()

  expect(await closed).toEqual({ code: ABNORMAL_CLOSURE, reason: "", wasClean: false })
  expect(opens).toBe(0)
  await session.closed
})

test.each([
  ["the page's close gets no answer", (socket: Socket) => socket.close(NORMAL_CLOSURE), ABNORMAL_CLOSURE],
  ["the server closes", (_: Socket, session: FakeSession) => session.sendClose(GOING_AWAY), GOING_AWAY],
])("a stream that never finishes still ends its session when %s", async (_, closing, code) => {
  const session = new StuckSession(Promise.resolve())
  offerWebTransport(() => session)
  const socket = openSocket(URL_TEXT, PROTOCOLS)
  await next(socket, "open")
  const closed = next(socket, "close")
  jest.useFakeTimers()

  closing(socket, session)
  await Promise.resolve()
  jest.advanceTimersByTime(CLOSE_TIMEOUT_MS)

  expect((await closed).code).toBe(code)
  await session.closed
})
