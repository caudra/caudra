import { CONNECT_DOMAIN, type AddressKind } from "~/servers/address"
import type { SocketTransport } from "~/servers/quic-sockets"
import type { UpgradeState } from "~/servers/upgrade"

/** The web's words for how a machine is reached. */
export const THIS_MACHINE = "This machine"
export const LAN = "LAN"
export const TAILSCALE = "Tailscale"
export const RELAY = "Relay"
export const DIRECT = "Direct"
export const QUIC_SUFFIX = " · QUIC"
export const PROTOCOLS: Record<SocketTransport, string> = { quic: "QUIC/HTTP/3", websocket: "WebSocket/TCP" }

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

/** How the app reaches `url`, in the web's words. */
export function routeLabel({ url, kind }: Pick<Route, "url" | "kind">): string {
  const parsed = new URL(url)
  if (isLoopback(parsed.hostname)) return THIS_MACHINE
  if (kind === "tailscale") return TAILSCALE
  if (isRelay(parsed)) return RELAY
  return kind === "direct" && isPrivate(parsed.hostname) ? LAN : DIRECT
}

/** What the sockets to `url` run over: what the quic layer `heard` for a relay host, which it may not have yet, and WebSocket anywhere else. */
export function socketTransport(url: string, heard: SocketTransport | undefined): SocketTransport | undefined {
  return isRelay(new URL(url)) ? heard : "websocket"
}

/** The route's label, with the protocol when its sockets run over QUIC. */
export function routeTitle(route: Pick<Route, "url" | "kind">, transport: SocketTransport | undefined): string {
  return `${routeLabel(route)}${transport === "quic" ? QUIC_SUFFIX : ""}`
}
