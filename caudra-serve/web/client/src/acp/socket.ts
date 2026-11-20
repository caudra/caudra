import type { AnyMessage, Stream } from "@agentclientprotocol/sdk"

import { ACP_PATH, ACP_PROTOCOL, TICKET_PROTOCOL_PREFIX } from "@/acp/wire"
import type { NodeId } from "@/lib/node"
import { instancePath } from "@/nodes/routing"
import { openSocket } from "@/transport/socket"

/** The code a socket closes with when the server had a frame too large to
 * send it. */
export const TOO_BIG_CLOSE = 1009

/** One WebSocket to the server's ACP host: each text message is one frame. */
export interface AcpSocket {
  stream: Stream
  /** Settles with its close code once the socket has closed, from either side. */
  closed: Promise<number>
  close: () => void
}

export type OpenSocket = (ticket: string, node: NodeId, instance?: string) => Promise<AcpSocket>

/** The server a page or app reaches: the page's own location on the web. */
export interface ServerAddress {
  readonly protocol: string
  readonly host: string
}

export function socketUrl(server: ServerAddress, node: NodeId, instance?: string): string {
  const scheme = server.protocol === "https:" ? "wss:" : "ws:"
  return instancePath(`${scheme}//${server.host}${ACP_PATH}?node=${node}`, instance)
}

/** Opens the socket with a one-time ticket, offered as a subprotocol. A
 * WebTransport opening carries its subprotocols in its URL's query, which
 * the server never logs. */
export function openAcpSocket(url: string, ticket: string): Promise<AcpSocket> {
  const socket = openSocket(url, [ACP_PROTOCOL, TICKET_PROTOCOL_PREFIX + ticket])
  const closed = new Promise<number>((resolve) =>
    socket.addEventListener("close", (event) => resolve(event.code))
  )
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
    close() {
      socket.close()
    },
  })
  return new Promise((resolve, reject) => {
    socket.addEventListener("open", () =>
      resolve({ stream: { readable, writable }, closed, close: () => socket.close() })
    )
    void closed.then(() => reject(new Error("The Caudra server refused the chat socket")))
  })
}
