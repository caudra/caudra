import { z } from "zod"

/** How a client reaches the hub past the relay: a global IPv6 address of
 * the hub, the public address the relay saw, or an address both ends
 * punched through their NATs. */
export const directViaSchema = z.enum(["ipv6", "public", "punched"])
export type DirectVia = z.infer<typeof directViaSchema>

/** How a node or a device reaches the hub: the network it crosses, the
 * transport, the HTTP version, and since when (UTC milliseconds). */
export const routeSchema = z.object({
  path: z.enum(["local", "direct", "lan", "tailscale", "relay"]),
  /** How a direct route crossed the internet. */
  direct_via: directViaSchema.optional(),
  transport: z.enum(["quic", "tcp", "unix"]),
  protocol: z.enum(["http/1.1", "h2", "h3"]),
  since: z.number().int().nonnegative(),
})

export type Route = z.infer<typeof routeSchema>
export type RoutePath = Route["path"]

export const ROUTE_SEPARATOR = " · "

export const ROUTE_PATHS: Record<RoutePath, string> = {
  local: "This machine",
  direct: "Direct",
  lan: "LAN",
  tailscale: "Tailscale",
  relay: "Relay",
}

export const DIRECT_VIA: Record<DirectVia, string> = {
  ipv6: "IPv6",
  public: "Public address",
  punched: "Hole-punched",
}

export const TRANSPORTS: Record<Route["transport"], string> = {
  quic: "QUIC",
  tcp: "TCP",
  unix: "Unix socket",
}

export const PROTOCOLS: Record<Route["protocol"], string> = {
  "http/1.1": "HTTP/1.1",
  h2: "HTTP/2",
  h3: "HTTP/3",
}

/** The route's network, then how a direct one crossed, then its transport,
 * such as "Relay · QUIC". */
export function routeLabel(route: Route): string {
  const via = route.direct_via && DIRECT_VIA[route.direct_via]
  return [ROUTE_PATHS[route.path], via, TRANSPORTS[route.transport]].filter(Boolean).join(ROUTE_SEPARATOR)
}

/** `routes`, which the hub lists best first, as one line. */
export function routesLabel(routes: Route[]): string {
  return routes.map(routeLabel).join(", ")
}

/** What a device that holds no route open shows of its last one. */
export function lastRouteLabel(route: Route): string {
  return `Last via ${ROUTE_PATHS[route.path]}`
}

/** The route as a details dialog shows it, with its HTTP version. */
export function routeDetail(route: Route): string {
  return `${routeLabel(route)}${ROUTE_SEPARATOR}${PROTOCOLS[route.protocol]}`
}
