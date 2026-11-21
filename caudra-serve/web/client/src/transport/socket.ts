import { closePayload, encodeFrame, FrameError, MAX_REASON_BYTES, MessageReader, NO_STATUS, OPCODE, type Opcode } from "@/transport/frames"

/** How long a WebTransport session may take to open before the socket
 * opens as a WebSocket instead, as the server's tunnel gives QUIC. */
export const WEBTRANSPORT_TIMEOUT_MS = 3_000
/** How long a closing socket waits for the server's close frame. */
export const CLOSE_TIMEOUT_MS = 5_000
/** The query parameter the server reads a WebTransport opening's
 * subprotocols from, as a page cannot set fields on one. */
export const PROTOCOLS_PARAMETER = "sec-websocket-protocol"
/** The page's meta tag that says the server takes HTTP/3, so its sockets
 * may open over WebTransport, and what it says then. */
export const HTTP3_META = "caudra-http3"
export const HTTP3_OFFERED = "on"
/** A socket that ended without a close frame. */
export const ABNORMAL_CLOSURE = 1006
export const NORMAL_CLOSURE = 1000
/** Codes a page closes a socket with, as `close` takes only 1000 and 3000
 * to 4999: the server sent a message the page cannot read, or a protocol
 * newer than the page speaks. */
export const INVALID_MESSAGE_CLOSE = 4007
export const NEWER_PROTOCOL_CLOSE = 4002
export const INVALID_ACCESS_ERROR = "InvalidAccessError"
export const SYNTAX_ERROR = "SyntaxError"
export const INVALID_STATE_ERROR = "InvalidStateError"
const FIRST_APPLICATION_CODE = 3000
const LAST_APPLICATION_CODE = 4999
const MASK_BYTES = 4
const PROTOCOL_SEPARATOR = ", "
export const READY_STATE = { connecting: 0, open: 1, closing: 2, closed: 3 } as const
const TIMED_OUT = new Error("The WebTransport session did not open in time")
const ABANDONED = new Error("The socket closed while it opened")

export interface SocketEventMap {
  open: object
  message: { data: unknown }
  close: { code: number; reason: string; wasClean: boolean }
  error: object
}

export type Listener<K extends keyof SocketEventMap> = (event: SocketEventMap[K]) => void

/** What the page's sockets use of a WebSocket, which a socket over
 * WebTransport offers too. */
export interface Socket {
  readonly readyState: number
  binaryType: "blob" | "arraybuffer"
  send(data: string | ArrayBuffer | ArrayBufferView<ArrayBuffer>): void
  close(code?: number, reason?: string): void
  addEventListener<K extends keyof SocketEventMap>(type: K, listener: Listener<K>): void
  removeEventListener<K extends keyof SocketEventMap>(type: K, listener: Listener<K>): void
}

export interface BidirectionalStream {
  readonly readable: ReadableStream<Uint8Array>
  readonly writable: WritableStream<Uint8Array>
}

/** What a socket uses of a WebTransport session. */
export interface Session {
  readonly ready: Promise<unknown>
  createBidirectionalStream(): Promise<BidirectionalStream>
  close(): void
}

export type OpenSession = (url: string) => Session

/** Opens a socket to `url` over the app's own transport, or answers null
 * when that transport does not carry it. */
export type OpenNativeSocket = (url: URL, protocols: readonly string[]) => Socket | null

let openSession: OpenSession | null = null
let openNative: OpenNativeSocket | null = null
let failed = false

/** Lets sockets open over WebTransport with `open` from now on, or only as
 * WebSockets with `null`. A page offers it only where the server takes
 * HTTP/3. */
export function offerWebTransport(open: OpenSession | null) {
  openSession = open
  failed = false
}

/** Lets an app open sockets with `open` first from now on, or no longer
 * with `null`. A page has no transport of its own. */
export function offerNativeSockets(open: OpenNativeSocket | null) {
  openNative = open
}

/** Whether a socket to `url` tries WebTransport first: offered, never
 * failed on this page, and to an `https:` server. */
export function triesWebTransport(url: URL): boolean {
  return openSession !== null && !failed && url.protocol === "wss:"
}

/** The WebTransport opening a socket to `url` with `protocols` sends. */
export function sessionUrl(url: URL, protocols: readonly string[]): string {
  const session = new URL(url)
  session.protocol = "https:"
  if (protocols.length > 0) session.searchParams.append(PROTOCOLS_PARAMETER, protocols.join(PROTOCOL_SEPARATOR))
  return session.toString()
}

/** Opens a socket to `url`, a `ws:` or `wss:` URL, offering `protocols`:
 * over the app's own transport where it carries it, over WebTransport where
 * the page offers it, else, or once that fails, as a WebSocket, which takes
 * the URL as a string, the only form React Native's takes. */
export function openSocket(url: string | URL, protocols: readonly string[]): Socket {
  const target = new URL(url)
  const native = openNative?.(target, protocols)
  if (native) return native
  if (!openSession || !triesWebTransport(target)) return new WebSocket(target.href, [...protocols])
  return new ChosenSocket(target, protocols, openSession)
}

export class Listeners {
  private readonly listeners = new Map<keyof SocketEventMap, Set<Listener<never>>>()

  add<K extends keyof SocketEventMap>(type: K, listener: Listener<K>) {
    let set = this.listeners.get(type)
    if (!set) this.listeners.set(type, set = new Set())
    set.add(listener as Listener<never>)
  }

  remove<K extends keyof SocketEventMap>(type: K, listener: Listener<K>) {
    this.listeners.get(type)?.delete(listener as Listener<never>)
  }

  dispatch<K extends keyof SocketEventMap>(type: K, event: SocketEventMap[K]) {
    for (const listener of [...this.listeners.get(type) ?? []]) {
      try {
        (listener as Listener<K>)(event)
      } catch (error) {
        setTimeout(() => { throw error })
      }
    }
  }
}

function bytesOf(data: string | ArrayBuffer | ArrayBufferView<ArrayBuffer>): [Opcode, Uint8Array] {
  if (typeof data === "string") return [OPCODE.text, new TextEncoder().encode(data)]
  if (data instanceof ArrayBuffer) return [OPCODE.binary, new Uint8Array(data)]
  return [OPCODE.binary, new Uint8Array(data.buffer, data.byteOffset, data.byteLength)]
}

function mask(): Uint8Array {
  return crypto.getRandomValues(new Uint8Array(MASK_BYTES))
}

/** An error named as a WebSocket's `DOMException` of the same kind is. */
export function namedError(name: string, message: string): Error {
  return Object.assign(new Error(message), { name })
}

/** The close frame `close(code, reason)` sends, refused as a WebSocket's
 * `close` refuses it. A reason without a code closes normally. */
export function closingPayload(code?: number, reason = ""): Uint8Array<ArrayBuffer> {
  if (code !== undefined && code !== NORMAL_CLOSURE && (code < FIRST_APPLICATION_CODE || code > LAST_APPLICATION_CODE)) {
    throw namedError(INVALID_ACCESS_ERROR, `The close code ${code} is neither 1000 nor in 3000 to 4999`)
  }
  if (new TextEncoder().encode(reason).length > MAX_REASON_BYTES) {
    throw namedError(SYNTAX_ERROR, `The close reason is longer than ${MAX_REASON_BYTES} bytes`)
  }
  if (code === undefined && reason === "") return closePayload()
  return closePayload(code ?? NORMAL_CLOSURE, reason)
}

function closeQuietly(session: Session) {
  try {
    session.close()
  } catch {
    // A session that never opened, or already ended, has nothing to close.
  }
}

/**
 * A WebSocket over one bidirectional stream of a WebTransport session: the
 * same frames, masked as a client masks them, so the server's socket routes
 * read them as they read a WebSocket's. It is open once made. Closing it
 * closes the session, as the server learns of a close only from the close
 * frame or the session ending.
 */
export class WebTransportSocket implements Socket {
  readyState: number = READY_STATE.open
  binaryType: "blob" | "arraybuffer" = "blob"
  private readonly listeners = new Listeners()
  private readonly writer: WritableStreamDefaultWriter<Uint8Array>
  private closeTimer: ReturnType<typeof setTimeout> | null = null
  private readonly session: Session
  private sessionOpen = true

  constructor(session: Session, stream: BidirectionalStream) {
    this.session = session
    this.writer = stream.writable.getWriter()
    void this.read(stream.readable.getReader())
  }

  /** Sends a ping first, so the server sees the stream before the page
   * sends anything, as some routes speak first. */
  start() {
    this.frame(OPCODE.ping, new Uint8Array(0))
  }

  addEventListener<K extends keyof SocketEventMap>(type: K, listener: Listener<K>) {
    this.listeners.add(type, listener)
  }

  removeEventListener<K extends keyof SocketEventMap>(type: K, listener: Listener<K>) {
    this.listeners.remove(type, listener)
  }

  send(data: string | ArrayBuffer | ArrayBufferView<ArrayBuffer>) {
    if (this.readyState !== READY_STATE.open) return
    this.frame(...bytesOf(data))
  }

  close(code?: number, reason?: string) {
    const payload = closingPayload(code, reason)
    if (this.readyState !== READY_STATE.open) return
    this.readyState = READY_STATE.closing
    this.frame(OPCODE.close, payload)
    this.closeTimer = setTimeout(() => this.finish(ABNORMAL_CLOSURE, "", false), CLOSE_TIMEOUT_MS)
  }

  private frame(opcode: Opcode, payload: Uint8Array) {
    this.writer.write(encodeFrame(opcode, payload, mask())).catch(() => this.finish(ABNORMAL_CLOSURE, "", false))
  }

  private async read(reader: ReadableStreamDefaultReader<Uint8Array>) {
    const messages = new MessageReader()
    try {
      for (let chunk = await reader.read(); !chunk.done; chunk = await reader.read()) {
        for (const message of messages.push(chunk.value)) {
          if (this.readyState === READY_STATE.closed) return
          switch (message.kind) {
            case "text":
              this.listeners.dispatch("message", { data: message.data })
              break
            case "binary":
              this.listeners.dispatch("message", {
                data: this.binaryType === "arraybuffer" ? message.data.buffer : new Blob([message.data]),
              })
              break
            case "ping":
              this.frame(OPCODE.pong, message.payload)
              break
            case "pong":
              break
            case "close":
              if (this.readyState === READY_STATE.open) {
                this.frame(OPCODE.close, message.code === NO_STATUS ? closePayload() : closePayload(message.code))
              }
              this.finish(message.code, message.reason, true)
              return
          }
        }
      }
    } catch (error) {
      if (error instanceof FrameError) {
        this.frame(OPCODE.close, closePayload(error.code))
        this.finish(error.code, error.message, false, true)
        return
      }
    }
    this.finish(ABNORMAL_CLOSURE, "", false)
  }

  /** Ends the socket. With `flush`, the stream finishes first, so a close
   * frame it carries gets out, within [`CLOSE_TIMEOUT_MS`]. Otherwise the
   * session ends at once, as a stream that will not finish must not hold
   * it. A socket that did not close cleanly says so with an `error` first,
   * as a WebSocket does. */
  private finish(code: number, reason: string, wasClean: boolean, flush = wasClean) {
    if (this.readyState === READY_STATE.closed) return
    this.readyState = READY_STATE.closed
    if (this.closeTimer !== null) clearTimeout(this.closeTimer)
    if (flush) {
      this.closeTimer = setTimeout(() => this.endSession(), CLOSE_TIMEOUT_MS)
      void this.writer.close().catch(() => {}).finally(() => this.endSession())
    } else {
      this.endSession()
    }
    if (!wasClean) this.listeners.dispatch("error", {})
    this.listeners.dispatch("close", { code, reason, wasClean })
  }

  private endSession() {
    if (!this.sessionOpen) return
    this.sessionOpen = false
    if (this.closeTimer !== null) clearTimeout(this.closeTimer)
    closeQuietly(this.session)
  }
}

/**
 * A socket that opens over WebTransport, or as a WebSocket when WebTransport
 * cannot carry it. A page cannot read the status of a refused opening
 * (w3c/webtransport#777), so a refusal and a failed handshake look alike:
 * either falls back for this socket only, and the WebSocket learns the
 * status. Only a page without WebTransport, or a session that does not open
 * in time, keeps later sockets of the page from trying WebTransport again.
 * Once the server took the opening, it may have spent the ticket, so a
 * session that fails then fails the socket as a refused WebSocket fails,
 * and its owner opens another with a fresh ticket.
 */
class ChosenSocket implements Socket {
  private binary: "blob" | "arraybuffer" = "blob"
  private socket: Socket | null = null
  private ended = false
  private cancel: (() => void) | null = null
  private readonly listeners = new Listeners()
  private readonly url: URL
  private readonly protocols: readonly string[]

  constructor(url: URL, protocols: readonly string[], open: OpenSession) {
    this.url = url
    this.protocols = protocols
    void this.open(open)
  }

  get readyState(): number {
    if (this.socket) return this.socket.readyState
    return this.ended ? READY_STATE.closed : READY_STATE.connecting
  }

  get binaryType() {
    return this.binary
  }

  set binaryType(binaryType: "blob" | "arraybuffer") {
    this.binary = binaryType
    if (this.socket) this.socket.binaryType = binaryType
  }

  addEventListener<K extends keyof SocketEventMap>(type: K, listener: Listener<K>) {
    this.listeners.add(type, listener)
  }

  removeEventListener<K extends keyof SocketEventMap>(type: K, listener: Listener<K>) {
    this.listeners.remove(type, listener)
  }

  send(data: string | ArrayBuffer | ArrayBufferView<ArrayBuffer>) {
    if (this.socket) {
      this.socket.send(data)
      return
    }
    if (!this.ended) throw namedError(INVALID_STATE_ERROR, "The socket is not open yet")
  }

  close(code?: number, reason?: string) {
    if (this.socket) {
      this.socket.close(code, reason)
      return
    }
    closingPayload(code, reason)
    if (this.ended) return
    this.fail()
    this.cancel?.()
  }

  private async open(open: OpenSession) {
    let session: Session
    try {
      session = open(sessionUrl(this.url, this.protocols))
    } catch {
      this.fallBack(true)
      return
    }
    let timer: ReturnType<typeof setTimeout> | undefined
    const deadline = new Promise<never>((_, reject) => {
      timer = setTimeout(() => reject(TIMED_OUT), WEBTRANSPORT_TIMEOUT_MS)
      this.cancel = () => reject(ABANDONED)
    })
    let answered = false
    try {
      await Promise.race([session.ready, deadline])
      answered = true
      const stream = await Promise.race([session.createBidirectionalStream(), deadline])
      if (this.ended) {
        closeQuietly(session)
        return
      }
      const socket = new WebTransportSocket(session, stream)
      this.attach(socket)
      socket.start()
      this.listeners.dispatch("open", {})
    } catch (error) {
      closeQuietly(session)
      if (this.ended) return
      if (answered) this.fail()
      else this.fallBack(error === TIMED_OUT)
    } finally {
      clearTimeout(timer)
      this.cancel = null
    }
  }

  /** Opens the socket as a WebSocket, and with `wholePage` keeps the page's
   * later sockets from trying WebTransport. */
  private fallBack(wholePage: boolean) {
    if (wholePage) failed = true
    let socket: WebSocket
    try {
      socket = new WebSocket(this.url.href, [...this.protocols])
    } catch {
      this.fail()
      return
    }
    this.attach(socket)
  }

  /** Fails the socket as a WebSocket that never opened fails. */
  private fail() {
    this.ended = true
    setTimeout(() => {
      this.listeners.dispatch("error", {})
      this.listeners.dispatch("close", { code: ABNORMAL_CLOSURE, reason: "", wasClean: false })
    })
  }

  private attach(socket: Socket) {
    socket.binaryType = this.binary
    this.socket = socket
    socket.addEventListener("open", (event) => this.listeners.dispatch("open", event))
    socket.addEventListener("message", (event) => this.listeners.dispatch("message", event))
    socket.addEventListener("close", (event) => this.listeners.dispatch("close", event))
    socket.addEventListener("error", (event) => this.listeners.dispatch("error", event))
  }
}
