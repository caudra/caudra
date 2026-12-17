import { frameCalls, type FrameHost } from "@/apps/frame-calls"
import { fromFrame, handshake, type ParentMessage } from "./protocol"

export * from "@/apps/frame-calls"

/** The page's side of one frame document's lifetime: its port, what it says there, checked, and
 * the calls it made. */
export interface FrameBridge {
  /** A message to the page's window. Only the document's first `ready`, which hands over its
   * port, is welcome: anything else the frame posts there after it means another document. */
  receive: (event: Pick<MessageEvent, "data" | "source" | "origin" | "ports">) => void
  /** Says `message` to the document that handed over the port, once it has. */
  send: (message: ParentMessage) => void
  /** Drops every call in flight and ignores the frame from then on. */
  close: () => void
}

export interface BridgeHost extends Omit<FrameHost, "send"> {
  /** The frame's window, which alone may hand over a port. */
  frame: () => Window | null
  ready: () => void
  /** Another document speaks from the frame; the bridge has closed. */
  left: () => void
}

export function frameBridge(host: BridgeHost): FrameBridge {
  let port: MessagePort | null = null
  let closed = false
  const send = (message: ParentMessage) => {
    if (!closed) port?.postMessage(message)
  }
  const calls = frameCalls({ ...host, send })
  const close = () => {
    closed = true
    calls.close()
    port?.close()
  }
  return {
    receive(event) {
      if (closed || !fromFrame(event, host.frame())) return
      if (port !== null) {
        close()
        host.left()
        return
      }
      port = handshake(event)
      if (port === null) return
      port.onmessage = (event) => calls.hear(event.data)
      host.ready()
    },
    send,
    close,
  }
}
