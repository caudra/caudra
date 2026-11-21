import { quic } from "../../modules/quic"
import { createQuicSockets, openPlatformSocket } from "~/servers/quic-sockets"

/** Opens the app's sockets over QUIC where the build has the quic module and they go to a connect address. */
export const openQuicSocket = createQuicSockets(quic, openPlatformSocket)
