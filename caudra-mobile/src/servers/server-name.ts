import type { ServerRecord } from "~/servers/registry"

/** What the app calls a server: the name chosen on this phone, else the name the server gives itself, else the host it was paired at. */
export function serverName(server: Pick<ServerRecord, "name" | "label" | "hostName">): string {
  return server.label ?? server.hostName ?? server.name
}
