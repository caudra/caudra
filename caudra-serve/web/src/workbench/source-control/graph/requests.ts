import { useEffect, useSyncExternalStore } from "react"

import { requestNames } from "#web/integrations/change-requests/naming"
import { connectionForHost, descriptorForHost, normalizeHost } from "#web/integrations/connection"
import type { ChangeRequest, Integrations, Repo } from "@/integrations/schema"
import { useIntegrations } from "#web/integrations/use-integrations"
import type { Worktree } from "@/projects/api"
import { useApp } from "@/store"

/** How many pages of open, and of closed, change requests the graph reads from each repository. */
export const MAX_REQUEST_PAGES = 3

type RequestState = "open" | "closed"
type RequestClient = {
  changeRequests: (repo: Repo, query: { state: RequestState; cursor?: string }) => Promise<{ items: ChangeRequest[]; next_cursor: string | null }>
}
/** A repository of a remote with a connection, and how its service writes a request's number. */
export type RequestRepo = Repo & { sigil: string }
/** A change request of `repo`, found by the commit its head is at. */
export type GraphRequest = { repo: RequestRepo; request: ChangeRequest }
/** The open requests by their head commit, and the merged ones, newest first. */
export type GraphRequests = { open: ReadonlyMap<string, readonly GraphRequest[]>; merged: ReadonlyMap<string, GraphRequest> }

export const NO_GRAPH_REQUESTS: GraphRequests = { open: new Map(), merged: new Map() }

/** The repositories of `remotes` the catalog has a connection for, each once. */
export function connectedRepos(remotes: readonly { host: string; path: string }[], catalog: Integrations | null): RequestRepo[] {
  const repos = new Map<string, RequestRepo>()
  for (const { host, path } of remotes) {
    const key = `${normalizeHost(host)}/${path}`
    if (repos.has(key) || !connectionForHost(catalog, host)) continue
    repos.set(key, { host, repo: path, sigil: requestNames(descriptorForHost(catalog, host)?.capabilities).sigil })
  }
  return [...repos.values()]
}

async function pages(client: RequestClient, repo: Repo, state: RequestState): Promise<ChangeRequest[]> {
  const items: ChangeRequest[] = []
  let cursor: string | undefined
  for (let page = 0; page < MAX_REQUEST_PAGES; page++) {
    const result = await client.changeRequests(repo, cursor === undefined ? { state } : { state, cursor })
    items.push(...result.items)
    if (result.next_cursor === null) break
    cursor = result.next_cursor
  }
  return items
}

const settled = (result: PromiseSettledResult<ChangeRequest[]>) => result.status === "fulfilled" ? result.value : []

/** The open and merged requests of `repos`, leaving out any read that fails. */
export async function readGraphRequests(client: RequestClient, repos: readonly RequestRepo[]): Promise<GraphRequests> {
  const read = await Promise.all(repos.map(async repo => {
    const [open, closed] = await Promise.allSettled([pages(client, repo, "open"), pages(client, repo, "closed")])
    return { repo, open: settled(open), closed: settled(closed) }
  }))
  const open = new Map<string, GraphRequest[]>()
  const merged = new Map<string, GraphRequest>()
  for (const { repo, open: opened, closed } of read) {
    for (const request of opened) open.set(request.head_sha, [...open.get(request.head_sha) ?? [], { repo, request }])
    for (const request of closed) if (request.state === "merged" && !merged.has(request.head_sha)) merged.set(request.head_sha, { repo, request })
  }
  return { open, merged }
}

/** How long after a read of a worktree's requests the next one waits, however often the repository moves. */
export const REQUESTS_INTERVAL_MS = 30_000

/** A read of some repositories' requests that every graph of them shares. Moves
 * while it is `busy`, reading or waiting out the interval, read once after. */
type Reading = { requests: GraphRequests; busy: boolean; again: boolean }

const readings = new WeakMap<RequestClient, Map<string, Reading>>()
const listeners = new Set<() => void>()

function subscribe(listener: () => void) {
  listeners.add(listener)
  return () => { listeners.delete(listener) }
}

function readingsOf(client: RequestClient): Map<string, Reading> {
  let found = readings.get(client)
  if (!found) readings.set(client, found = new Map())
  return found
}

function refresh(client: RequestClient, key: string) {
  const all = readingsOf(client)
  const reading = all.get(key) ?? { requests: NO_GRAPH_REQUESTS, busy: false, again: false }
  all.set(key, reading)
  if (reading.busy) { reading.again = true; return }
  reading.busy = true
  void readGraphRequests(client, JSON.parse(key) as RequestRepo[]).then(requests => {
    reading.requests = requests
    for (const listener of listeners) listener()
    setTimeout(() => {
      reading.busy = false
      if (reading.again) { reading.again = false; refresh(client, key) }
    }, REQUESTS_INTERVAL_MS)
  })
}

/** The change requests of the worktree's connected remotes, read again when
 * the repository moves, at most once every `REQUESTS_INTERVAL_MS`. */
export function useGraphRequests(worktree: Pick<Worktree, "remote" | "remotes">, moved: number): GraphRequests {
  const client = useApp(state => state.integrationsClient)
  const { data: catalog } = useIntegrations()
  const remotes = worktree.remotes ?? (worktree.remote ? [worktree.remote] : [])
  const repos = connectedRepos(remotes, catalog)
  const key = repos.length === 0 ? null : JSON.stringify(repos)
  const requests = useSyncExternalStore(subscribe, () => key === null ? NO_GRAPH_REQUESTS : readingsOf(client).get(key)?.requests ?? NO_GRAPH_REQUESTS)
  useEffect(() => { if (key !== null) refresh(client, key) }, [client, key, moved])
  return requests
}
