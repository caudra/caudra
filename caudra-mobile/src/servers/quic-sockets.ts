import {
  ABNORMAL_CLOSURE,
  closingPayload,
  INVALID_STATE_ERROR,
  Listeners,
  namedError,
  READY_STATE,
  type Listener,
  type OpenNativeSocket,
  type Socket,
  type SocketEventMap,
} from "@/transport/socket"
import { BACKLOGGED, UNAVAILABLE, type QuicEvent, type QuicModule } from "../../modules/quic/protocol"
import { CONNECT_DOMAIN } from "~/servers/address"

const SECURE_SOCKETS = "wss:"

type SocketData = string | ArrayBuffer | ArrayBufferView<ArrayBuffer>

export type OpenWebSocket = (url: URL, protocols: readonly string[]) => Socket

/** What a socket to a `caudra connect` host runs over: HTTP/3 through the relay, HTTP/3 through a hole a punch made past it, or a platform WebSocket. */
export type SocketTransport = "quic" | "punched" | "websocket"

/** Hears what the last socket to `host` opened over. */
export type TransportHeard = (host: string, transport: SocketTransport) => void

/** A platform WebSocket, whose React Native constructor takes the URL as a string only. */
export const openPlatformSocket: OpenWebSocket = (url, protocols) => new WebSocket(url.href, [...protocols])

function errorCode(error: unknown): unknown {
  return typeof error === "object" && error !== null && "code" in error ? error.code : undefined
}

function bytesOf(data: ArrayBuffer | ArrayBufferView<ArrayBuffer>): Uint8Array {
  return data instanceof ArrayBuffer ? new Uint8Array(data) : new Uint8Array(data.buffer, data.byteOffset, data.byteLength)
}

/** The bytes of `data` alone, as a WebSocket hands an `ArrayBuffer` over. */
function bufferOf(data: ArrayBuffer | ArrayBufferView): ArrayBuffer {
  if (data instanceof ArrayBuffer) return data
  const bytes = new Uint8Array(data.buffer, data.byteOffset, data.byteLength)
  return bytes.byteOffset === 0 && bytes.byteLength === bytes.buffer.byteLength ? (bytes.buffer as ArrayBuffer) : bytes.slice().buffer
}

/**
 * Opens sockets to `caudra connect` addresses over HTTP/3 through the quic module `native`, and answers null so the
 * app opens a WebSocket elsewhere, without a module that works, or to a host where QUIC failed on this network. A
 * socket whose opening never went out opens as a WebSocket with `openWebSocket` instead, and so do later sockets to its
 * host until the phone's network changes, as QUIC may be blocked there. One that went out and then failed closes with
 * 1006, as the server may have spent its ticket. `heard` learns, for each socket to a `caudra connect` host, whether it
 * opened over QUIC or as a WebSocket.
 */
export function createQuicSockets(native: QuicModule | null, openWebSocket: OpenWebSocket, heard: TransportHeard = () => {}): OpenNativeSocket {
  const sockets = new Map<number, QuicSocket>()
  /** The hosts whose openings never went out on the network in use. */
  const failedHosts = new Set<string>()
  let network = 0
  let nextId = 0
  let unavailable = false
  native?.addListener("onSocketEvent", (event) => sockets.get(event.id)?.heard(event))
  native?.addListener("onNetworkChanged", () => {
    network++
    failedHosts.clear()
  })

  function connectHost(url: URL): boolean {
    return url.protocol === SECURE_SOCKETS && url.hostname.endsWith(CONNECT_DOMAIN)
  }

  return (url, protocols) => {
    if (!connectHost(url)) return null
    if (native === null || unavailable || failedHosts.has(url.host)) {
      heard(url.host, "websocket")
      return null
    }
    const id = nextId++
    const openedOn = network
    const socket = new QuicSocket(id, native, (direct) => heard(url.host, direct ? "punched" : "quic"), () => {
      sockets.delete(id)
      try {
        native.release(id)
      } catch {
        // The socket ends in JavaScript either way, and its id is never used again.
      }
    }, () => {
      // An opening that began on the network before marks no host failed on this one, so at worst a host blocked here
      // costs one more try of a few seconds.
      if (openedOn === network) failedHosts.add(url.host)
      heard(url.host, "websocket")
      return openWebSocket(url, protocols)
    })
    sockets.set(id, socket)
    try {
      native.open(id, url.href, [...protocols])
    } catch (error) {
      sockets.delete(id)
      if (errorCode(error) === UNAVAILABLE) {
        unavailable = true
        heard(url.host, "websocket")
        return null
      }
      socket.failSoon()
    }
    return socket
  }
}

/**
 * One socket over the quic module, WebSocket-shaped. Until it opens it may hand over to a WebSocket, which then carries
 * every call and event.
 */
class QuicSocket implements Socket {
  private state: number = READY_STATE.connecting
  /** Only for a WebSocket the socket hands over to: React Native makes no `Blob` from bytes, so the socket itself hands binary messages over as an `ArrayBuffer` either way. */
  private binary: "blob" | "arraybuffer" = "blob"
  private fallback: Socket | null = null
  private readonly listeners = new Listeners()

  constructor(
    private readonly id: number,
    private readonly native: QuicModule,
    private readonly opened: (direct: boolean) => void,
    private readonly release: () => void,
    private readonly fallBack: () => Socket,
  ) {}

  get readyState(): number {
    return this.fallback?.readyState ?? this.state
  }

  get binaryType() {
    return this.binary
  }

  set binaryType(binaryType: "blob" | "arraybuffer") {
    this.binary = binaryType
    if (this.fallback) this.fallback.binaryType = binaryType
  }

  addEventListener<K extends keyof SocketEventMap>(type: K, listener: Listener<K>) {
    this.listeners.add(type, listener)
  }

  removeEventListener<K extends keyof SocketEventMap>(type: K, listener: Listener<K>) {
    this.listeners.remove(type, listener)
  }

  send(data: SocketData) {
    if (this.fallback) {
      this.fallback.send(data)
      return
    }
    if (this.state === READY_STATE.connecting) throw namedError(INVALID_STATE_ERROR, "The socket is not open yet")
    if (this.state !== READY_STATE.open) return
    try {
      if (typeof data === "string") this.native.sendText(this.id, data)
      else this.native.sendBinary(this.id, bytesOf(data))
    } catch (error) {
      if (errorCode(error) !== BACKLOGGED) throw error
      console.debug("Caudra closed a QUIC socket that held too much it had not sent")
      this.state = READY_STATE.closing
      this.release()
      this.failSoon()
    }
  }

  close(code?: number, reason?: string) {
    if (this.fallback) {
      this.fallback.close(code, reason)
      return
    }
    closingPayload(code, reason)
    if (this.state !== READY_STATE.connecting && this.state !== READY_STATE.open) return
    this.state = READY_STATE.closing
    this.native.close(this.id, code ?? null, reason ?? "")
  }

  /** Takes one event of the module's, which tells each socket's events in order. */
  heard(event: QuicEvent) {
    switch (event.type) {
      case "opened":
        if (this.state !== READY_STATE.connecting) return
        this.state = READY_STATE.open
        this.opened(event.direct === true)
        this.listeners.dispatch("open", {})
        return
      case "text":
        if (this.state === READY_STATE.open) this.listeners.dispatch("message", { data: event.text })
        return
      case "binary":
        if (this.state === READY_STATE.open) this.listeners.dispatch("message", { data: bufferOf(event.data) })
        return
      case "unanswered":
        this.release()
        if (this.state === READY_STATE.connecting) this.handOver()
        else this.end(ABNORMAL_CLOSURE, "", false)
        return
      case "closed":
        this.release()
        this.end(event.code, event.reason, event.clean)
    }
  }

  /** Fails the socket once its caller has it, as a WebSocket fails that the platform refused or whose buffer filled. */
  failSoon() {
    setTimeout(() => this.end(ABNORMAL_CLOSURE, "", false))
  }

  private handOver() {
    let socket: Socket
    try {
      socket = this.fallBack()
    } catch {
      this.end(ABNORMAL_CLOSURE, "", false)
      return
    }
    socket.binaryType = this.binary
    this.fallback = socket
    socket.addEventListener("open", (event) => this.listeners.dispatch("open", event))
    socket.addEventListener("message", (event) => this.listeners.dispatch("message", event))
    socket.addEventListener("close", (event) => this.listeners.dispatch("close", event))
    socket.addEventListener("error", (event) => this.listeners.dispatch("error", event))
  }

  /** Ends the socket, with an `error` first when it did not close cleanly, as a WebSocket does. */
  private end(code: number, reason: string, wasClean: boolean) {
    this.state = READY_STATE.closed
    if (!wasClean) this.listeners.dispatch("error", {})
    this.listeners.dispatch("close", { code, reason, wasClean })
  }
}
