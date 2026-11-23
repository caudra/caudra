import { DIRECT_VIA, ROUTE_PATHS, ROUTE_SEPARATOR, TRANSPORTS, type RoutePath } from "@/lib/route"
import { CONNECT_DOMAIN, type AddressKind } from "~/servers/address"
import type { SocketTransport } from "~/servers/quic-sockets"
import type { UpgradeState } from "~/servers/upgrade"

export const PROTOCOLS: Record<SocketTransport, string> = { quic: "QUIC/HTTP/3", punched: "QUIC/HTTP/3", websocket: "WebSocket/TCP" }

/** Whether the app looks for a closer address than the one it uses, and what it found. */
export type Reach = UpgradeState | "closest"

export const REACH_TEXT: Record<Reach, string> = {
  checking: "Checking for a closer route…",
  closest: "Using the closest route",
  "relay-only": "Only reachable through the relay",
}

/** The address the app reaches its server at, of which kind, and whether a closer one may exist. */
export interface Route {
  url: string
  kind: AddressKind
  reach: Reach
}

const HTTPS = "https:"
const MDNS_SUFFIX = ".local"
const LOOPBACK_NAMES = new Set(["localhost", "[::1]"])
const IPV4 = /^(\d{1,3})\.(\d{1,3})\.\d{1,3}\.\d{1,3}$/
/** IPv6 unique local (fc00::/7) and link-local (fe80::/10) addresses, as a URL writes their host. */
const PRIVATE_IPV6 = /^\[(f[cd]|fe[89ab])[0-9a-f]{0,2}:/i

function isLoopback(hostname: string): boolean {
  return LOOPBACK_NAMES.has(hostname) || IPV4.exec(hostname)?.[1] === "127"
}

/** A host only a local network reaches: RFC 1918, link-local, unique local, or an mDNS name. */
function isPrivate(hostname: string): boolean {
  if (hostname.endsWith(MDNS_SUFFIX) || PRIVATE_IPV6.test(hostname)) return true
  const octets = IPV4.exec(hostname)
  if (octets === null) return false
  const [first, second] = [Number(octets[1]), Number(octets[2])]
  return first === 10 || (first === 192 && second === 168) || (first === 172 && second >= 16 && second <= 31) || (first === 169 && second === 254)
}

function isRelay(url: URL): boolean {
  return url.protocol === HTTPS && url.hostname.endsWith(CONNECT_DOMAIN)
}

/** The network the app crosses to reach `url`, as the hub names a route's path. */
export function routePath({ url, kind }: Pick<Route, "url" | "kind">): RoutePath {
  const parsed = new URL(url)
  if (isLoopback(parsed.hostname)) return "local"
  if (kind === "tailscale") return "tailscale"
  if (isRelay(parsed)) return "relay"
  return kind === "direct" && isPrivate(parsed.hostname) ? "lan" : "direct"
}

/** How the app reaches `url`, in the web's words: directly once its sockets run over a hole a punch made. */
export function routeLabel(route: Pick<Route, "url" | "kind">, transport?: SocketTransport): string {
  return ROUTE_PATHS[transport === "punched" ? "direct" : routePath(route)]
}

/** How a direct route crossed the internet, when the app knows. */
export function directVia(transport: SocketTransport | undefined): string | null {
  return transport === "punched" ? DIRECT_VIA.punched : null
}

/** The host the sockets of the route to `url` open at: the connect host while they run over QUIC on a nearby route to it, else `url`'s. */
export function socketHost(url: string, nearbyHost: string | null): string {
  return nearbyHost ?? new URL(url).host
}

/** What the sockets of the route to `url` run over: what the quic layer `heard` for their host when that is a connect host, which it may not have yet, and WebSocket anywhere else. */
export function socketTransport(url: string, nearbyHost: string | null, heard: SocketTransport | undefined): SocketTransport | undefined {
  return nearbyHost !== null || isRelay(new URL(url)) ? heard : "websocket"
}

/** The route's label, with the protocol when its sockets run over QUIC. */
export function routeTitle(route: Pick<Route, "url" | "kind">, transport: SocketTransport | undefined): string {
  const label = routeLabel(route, transport)
  return transport === undefined || transport === "websocket" ? label : [label, TRANSPORTS.quic].join(ROUTE_SEPARATOR)
}
