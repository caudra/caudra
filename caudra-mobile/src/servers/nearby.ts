import type { AddressKind, CandidateVia, DirectPaths } from "~/servers/address"
import type { NearbyRoute, QuicSockets } from "~/servers/quic-sockets"

const HTTP = "http:"
const HTTPS = "https:"
/** The way of the server's candidate on the network an address of each kind is on: `direct` is the app's word for LAN. */
const NEARBY_VIA: Partial<Record<AddressKind, CandidateVia>> = { tailscale: "tailscale", direct: "lan" }

/** Where the sockets whose tickets one origin handed out open, and the connect host they open at over nearby QUIC, if they do. */
export interface SocketOrigin {
  origin: URL
  nearbyHost: string | null
}

/** The IP of a UDP address such as `100.64.0.2:41641` or `[fd7a::2]:41641`, written as a URL writes its host. */
function hostOf(address: string): string | null {
  try {
    return new URL(`${HTTP}//${address}`).hostname
  } catch {
    return null
  }
}

/**
 * The nearby route from `at`, a Tailscale or LAN origin of kind `kind`, to the connect host the server named in
 * `direct`: its candidate on that network whose IP is `at`'s host, so QUIC goes only where the paired server already
 * proved itself. Null for an origin of another kind, or without such a candidate.
 */
export function nearbyRoute(at: URL, kind: AddressKind, direct: DirectPaths | null): NearbyRoute | null {
  const via = NEARBY_VIA[kind]
  if (direct === null || via === undefined) return null
  const candidate = direct.candidates.find((candidate) => candidate.via === via && hostOf(candidate.address) === at.hostname)
  return candidate === undefined ? null : { address: candidate.address, origin: at.origin }
}

/**
 * Where the sockets whose tickets `at` handed out open: at the server's connect host over QUIC on the nearby route to
 * `at`, while `sockets` carry them there, else at `at` itself. A ticket is not bound to the host it came from, so it
 * opens its socket at the connect host as well.
 */
export function socketOrigin(at: URL, kind: AddressKind, direct: DirectPaths | null, sockets: Pick<QuicSockets, "nearby">): SocketOrigin {
  if (direct === null) return { origin: at, nearbyHost: null }
  const nearby = sockets.nearby(direct.host, nearbyRoute(at, kind, direct))
  return nearby ? { origin: new URL(`${HTTPS}//${direct.host}`), nearbyHost: direct.host } : { origin: at, nearbyHost: null }
}
