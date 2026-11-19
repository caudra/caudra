import type { Worktree } from "@/projects/api"
import { sameHost } from "@/integrations/connection"
import type { Integrations, Owner } from "@/integrations/schema"

export function repositoryConnections(data: Integrations | null) {
  return data?.connections.flatMap(connection => {
    const descriptor = data.integrations.find(item => item.id === connection.integration)
    return descriptor?.capabilities.repositories ? [{ connection, descriptor }] : []
  }) ?? []
}

export function publishConnections(data: Integrations | null, remote: Worktree["remote"]) {
  return remote && data?.connections.some(connection => sameHost(connection.host, remote.host)) ? [] : repositoryConnections(data)
}

export function orderedOwners(owners: Owner[]) {
  return [...owners].sort((a, b) => Number(b.kind === "user") - Number(a.kind === "user") || a.login.localeCompare(b.login))
}

export function publishFailure(path: string, remote: string, output: string) {
  return `Created ${path} and added it as remote "${remote}", but the push failed: ${output}`
}
