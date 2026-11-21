import type { EventSubscription } from "expo-modules-core"

/** The code `open` throws with when sockets over HTTP/3 cannot start in this process. */
export const UNAVAILABLE = "ERR_QUIC_UNAVAILABLE"
/** The code a call throws with when the socket refuses what it was given, as a WebSocket's does. */
export const REFUSED = "ERR_QUIC_REFUSED"
/** The code a send throws with when the socket already holds all it may of what it has not sent. The socket carries on. */
export const BACKLOGGED = "ERR_QUIC_BACKLOGGED"

/** Why an opening never went out, so a platform WebSocket may carry the socket. */
export type Unreached = "name" | "certificate" | "connection" | "noExtendedConnect" | "timedOut"

/** What one socket tells, in order: `opened`, `unanswered` or `closed` first, and at most one `closed`, never after `unanswered`. */
export type QuicEvent = { id: number } & (
  | { type: "opened"; protocol: string }
  | { type: "unanswered"; unreached: Unreached; reason: string }
  | { type: "text"; text: string }
  | { type: "binary"; data: ArrayBuffer | ArrayBufferView }
  | { type: "closed"; code: number; reason: string; clean: boolean }
)

/** WebSockets over HTTP/3, each named by the id the app gave it. */
export interface QuicModule {
  /** Opens socket `id` to the `wss:` URL `url`, offering `protocols`. */
  open(id: number, url: string, protocols: string[]): void
  sendText(id: number, text: string): void
  sendBinary(id: number, data: Uint8Array): void
  close(id: number, code: number | null, reason: string): void
  /** Frees socket `id` once it told its last event, or drops it before that, which ends its connection without another event. */
  release(id: number): void
  addListener(event: "onSocketEvent", listener: (event: QuicEvent) => void): EventSubscription
  /** The phone's network changed, and the sockets moved to it. */
  addListener(event: "onNetworkChanged", listener: () => void): EventSubscription
}
