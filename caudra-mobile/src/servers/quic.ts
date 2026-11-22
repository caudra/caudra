import { createStore } from "zustand/vanilla"

import { quic } from "../../modules/quic"
import { createQuicSockets, openPlatformSocket, type SocketTransport } from "~/servers/quic-sockets"

/** What the last socket to each `caudra connect` host opened over. */
export const socketTransports = createStore<Partial<Record<string, SocketTransport>>>(() => ({}))

/** Opens the app's sockets over QUIC where the build has the quic module and they go to a connect address. */
export const openQuicSocket = createQuicSockets(quic, openPlatformSocket, (host, transport) => {
  if (socketTransports.getState()[host] !== transport) socketTransports.setState({ [host]: transport })
})
