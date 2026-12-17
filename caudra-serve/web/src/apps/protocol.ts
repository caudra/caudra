import { envelope, OPAQUE_ORIGIN } from "@/apps/protocol"

export * from "@/apps/protocol"

/** Whether `event` reached the page's window from the document in `frame`, whatever it says. */
export function fromFrame(event: Pick<MessageEvent, "source">, frame: Window | null): boolean {
  return frame !== null && event.source === frame
}

/** The port the frame's document handed over with `event`, when it is a valid `ready` from an
 * opaque origin, else null. */
export function handshake(event: Pick<MessageEvent, "data" | "origin" | "ports">): MessagePort | null {
  return event.origin === OPAQUE_ORIGIN && event.ports.length === 1 && envelope(event.data)?.kind === "ready" ? event.ports[0]! : null
}
