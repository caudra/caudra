import { useEffect, useMemo, useState } from "react"

import type { ListeningPort } from "@/browser/schema"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Row, Section } from "#web/home/section"
import { errorMessage } from "@/lib/error-message"
import type { NodeId } from "@/lib/node"
import { within } from "@/lib/paths"
import { projectsOf, useApp } from "@/store"

export const PORTS_POLL_MS = 5000
export const PORT_ROWS = 6
export const THIS_PROJECT = "This project"
export const DEV_SERVERS = "Dev servers"
export const OTHER_DEV_SERVERS = "Other dev servers"
const OTHER_PORTS = "Other HTTP ports"

export interface PortGroups {
  /** Served from the project's root or one of its worktrees. */
  project: ListeningPort[]
  devServers: ListeningPort[]
  other: ListeningPort[]
}

/** Splits `ports` into those a process in one of `roots` serves, the other likely dev servers,
 * and the rest. */
export function groupPorts(ports: ListeningPort[], roots: string[]): PortGroups {
  const groups: PortGroups = { project: [], devServers: [], other: [] }
  for (const port of ports) {
    const { cwd } = port
    if (cwd && roots.some((root) => within(root, cwd))) groups.project.push(port)
    else if (port.likelyDevServer) groups.devServers.push(port)
    else groups.other.push(port)
  }
  return groups
}

/** The name of `project` on `node`, and the roots of its checkouts. */
export function useBrowserProject(node: NodeId, project: string) {
  const found = useApp((state) => projectsOf(state, node)?.find((listed) => listed.id === project) ?? null)
  return useMemo(
    () => ({
      name: found?.name ?? project,
      roots: found ? [found.root, ...(found.worktrees?.map((tree) => tree.root) ?? [])] : []
    }),
    [found, project]
  )
}

/** The ports `scan` finds, asked again {@link PORTS_POLL_MS} after each answer while mounted, so
 * scans never overlap. */
export function useLocalPorts(scan: () => Promise<ListeningPort[]>) {
  const [ports, setPorts] = useState<ListeningPort[] | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [loading, setLoading] = useState(true)
  const [round, setRound] = useState(0)
  useEffect(() => {
    let cancelled = false
    let timer: ReturnType<typeof setTimeout> | undefined
    setLoading(true)
    scan()
      .then(
        (found) => {
          if (cancelled) return
          setPorts(found)
          setError(null)
        },
        (failure: unknown) => {
          if (!cancelled) setError(errorMessage(failure))
        }
      )
      .finally(() => {
        if (cancelled) return
        setLoading(false)
        timer = setTimeout(() => setRound((count) => count + 1), PORTS_POLL_MS)
      })
    return () => {
      cancelled = true
      clearTimeout(timer)
    }
  }, [scan, round])
  const refresh = () => {
    if (!loading) setRound((count) => count + 1)
  }
  return { ports, error, loading, refresh }
}

function PortRow({ port, unavailable, open }: { port: ListeningPort; unavailable: string | null; open: (url: string) => void }) {
  return (
    <Row
      testId="browser-port"
      data-port={String(port.port)}
      title={port.title || port.url}
      details={[port.title ? port.url : null, port.command || port.server || "HTTP", port.pid ? `PID ${port.pid}` : null]}
      badge={port.framework && <StatusPill tone="muted" size="sm" label={port.framework} />}
      unavailable={unavailable}
      onOpen={() => open(port.url)}
    />
  )
}

/** The servers of each group, this project's first, and the other ports folded away. */
export function PortSections({ groups, unavailable, open }: { groups: PortGroups; unavailable: string | null; open: (url: string) => void }) {
  const rows = (ports: ListeningPort[]) => ports.map((port) => <PortRow key={port.port} port={port} unavailable={unavailable} open={open} />)
  return (
    <>
      <Section title={THIS_PROJECT} testId="browser-project-ports" rows={rows(groups.project)} limit={PORT_ROWS} />
      <Section title={groups.project.length ? OTHER_DEV_SERVERS : DEV_SERVERS} testId="browser-dev-servers" rows={rows(groups.devServers)} limit={PORT_ROWS} />
      {groups.other.length > 0 && (
        <details className="min-w-0" data-testid="browser-other-ports">
          <summary className="cursor-pointer py-1.5 text-sm font-medium text-muted-foreground">
            {OTHER_PORTS} ({groups.other.length})
          </summary>
          <ul className="mt-2 grid divide-y rounded-md border">{rows(groups.other)}</ul>
        </details>
      )}
    </>
  )
}
