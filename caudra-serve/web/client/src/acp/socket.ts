import type { AnyMessage, Stream } from "@agentclientprotocol/sdk"

import { ACP_PATH, ACP_PROTOCOL, TICKET_PROTOCOL_PREFIX } from "@/acp/wire"
import type { SocketTarget } from "@/nodes/routing"
import { openSocket } from "@/transport/socket"

/** The code a socket closes with when the server had a frame too large to
 * send it. */
export const TOO_BIG_CLOSE = 1009
/** The code a socket the page closed itself counts as closed with. */
export const GOING_AWAY_CLOSE = 1001

/** One WebSocket to the server's ACP host: each text message is one frame. */
export interface AcpSocket {
  stream: Stream
  /** Settles with its close code once the socket has closed, from either side. */
  closed: Promise<number>
  close: () => void
}

export type OpenSocket = (ticket: string, target: SocketTarget) => Promise<AcpSocket>

/** The server a page or app reaches: the page's own location on the web. */
export interface ServerAddress {
  readonly protocol: string
  readonly host: string
}

export function socketUrl(server: ServerAddress, { node, session }: SocketTarget): string {
  const scheme = server.protocol === "https:" ? "wss:" : "ws:"
  const query = new URLSearchParams(session === undefined ? { node } : { node, session })
  return `${scheme}//${server.host}${ACP_PATH}?${query}`
}

/** Opens the socket with a one-time ticket, offered as a subprotocol. A
 * WebTransport opening carries its subprotocols in its URL's query, which
 * the server never logs. */
export function openAcpSocket(url: string, ticket: string): Promise<AcpSocket> {
  const socket = openSocket(url, [ACP_PROTOCOL, TICKET_PROTOCOL_PREFIX + ticket])
  let settle!: (code: number) => void
  const closed = new Promise<number>((resolve) => {
    settle = resolve
    socket.addEventListener("close", (event) => resolve(event.code))
  })
  /** Closes the socket and counts it closed at once, as the transport's own close may wait on a peer that is gone. */
  const close = () => {
    socket.close()
    settle(GOING_AWAY_CLOSE)
  }
  let cancelled = false
  const readable = new ReadableStream<AnyMessage>({
    cancel() {
      cancelled = true
    },
    start(controller) {
      socket.addEventListener("message", (event) => {
        try {
          controller.enqueue(JSON.parse(String(event.data)) as AnyMessage)
        } catch (error) {
          console.warn("Caudra sent a frame that is not JSON", error)
        }
      })
      void closed.then(() => {
        if (!cancelled && controller.desiredSize !== null) controller.close()
      })
    },
  })
  const writable = new WritableStream<AnyMessage>({
    write(message) {
      if (socket.readyState === WebSocket.OPEN) {
        socket.send(JSON.stringify(message))
      }
    },
    close,
  })
  return new Promise((resolve, reject) => {
    socket.addEventListener("open", () =>
      resolve({ stream: { readable, writable }, closed, close })
    )
    void closed.then(() => reject(new Error("The Caudra server refused the chat socket")))
  })
}
