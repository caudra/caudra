import type { Connection, Integrations } from "@/integrations/schema"

export function normalizeHost(host: string): string { return host.trim().toLowerCase() }
export function sameHost(left: string | null | undefined, right: string | null | undefined): boolean {
  return !!left && !!right && normalizeHost(left) === normalizeHost(right)
}
export function connectionForHost(catalog: Integrations | null | undefined, host: string): Connection | undefined {
  return catalog?.connections.find(connection => sameHost(connection.host, host))
}
export function descriptorForHost(catalog: Integrations | null | undefined, host: string) {
  const connection = connectionForHost(catalog, host)
  return catalog?.integrations.find(descriptor => descriptor.id === connection?.integration)
}
export function issueConnections(catalog: Integrations) {
  return catalog.connections.filter(connection => catalog.integrations.some(descriptor => descriptor.id === connection.integration && descriptor.capabilities.issues))
}
