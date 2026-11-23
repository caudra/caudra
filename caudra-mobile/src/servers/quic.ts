import { createStore } from "zustand/vanilla"

import { quic } from "../../modules/quic"
import { createQuicSockets, openPlatformSocket, type SocketTransport, type TransportHeard } from "~/servers/quic-sockets"

/** What the last socket to each `caudra connect` host opened over. */
export const socketTransports = createStore<Partial<Record<string, SocketTransport>>>(() => ({}))

const openings = new Set<TransportHeard>()

/** Hears each socket to a `caudra connect` host as it opens, with what it opened over, until the call it returns runs. */
export function hearOpenings(heard: TransportHeard): () => void {
  openings.add(heard)
  return () => {
    openings.delete(heard)
  }
}

/** Opens the app's sockets over QUIC where the build has the quic module and they go to a connect address. */
export const quicSockets = createQuicSockets(quic, openPlatformSocket, (host, transport, socket) => {
  if (socketTransports.getState()[host] !== transport) socketTransports.setState({ [host]: transport })
  for (const heard of openings) heard(host, transport, socket)
})
