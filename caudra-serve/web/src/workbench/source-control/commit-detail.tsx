import { useEffect, useState } from "react"
import { ExternalLinkIcon } from "lucide-react"

import { Button } from "#web/components/ui/button"
import { ContextMenuItem } from "#web/components/ui/context-menu"
import type { workbenchClient } from "@/workbench/client"
import { errorMessage } from "@/lib/error-message"
import type { CommitDetail } from "@/workbench/schema"

/** How many commits' details each worktree keeps, the most recently read. */
const MAX_CACHED = 200

export type Client = ReturnType<typeof workbenchClient>
export type Loaded<T> = { kind: "loading" } | { kind: "error"; error: string } | { kind: "ready"; value: T }

type Cached = { read: Promise<CommitDetail>; value?: CommitDetail }

const caches = new WeakMap<Client, Map<string, Cached>>()

/** The detail of commit `id`, read once and shared by every view of the worktree. */
export function commitDetail(client: Client, id: string): Promise<CommitDetail> {
  let cache = caches.get(client)
  if (!cache) caches.set(client, cache = new Map())
  const cached = cache.get(id)
  if (cached) {
    cache.delete(id)
    cache.set(id, cached)
    return cached.read
  }
  const entry: Cached = { read: client.commitDetail(id) }
  entry.read.then(value => { entry.value = value }, () => { if (cache.get(id) === entry) cache.delete(id) })
  cache.set(id, entry)
  if (cache.size > MAX_CACHED) cache.delete(cache.keys().next().value!)
  return entry.read
}

/** The detail of commit `id` if a read of it already finished. */
export function knownCommitDetail(client: Client, id: string): CommitDetail | undefined {
  return caches.get(client)?.get(id)?.value
}

/** The detail of commit `id`, or null while there is no commit to read. A
 * detail read before is ready at once. */
export function useCommitDetail(client: Client | null, id: string | null): Loaded<CommitDetail> | null {
  const [state, setState] = useState<{ client: Client; id: string; loaded: Loaded<CommitDetail> } | null>(null)
  useEffect(() => {
    if (client === null || id === null) return
    let live = true
    commitDetail(client, id).then(
      value => { if (live) setState({ client, id, loaded: { kind: "ready", value } }) },
      error => { if (live) setState({ client, id, loaded: { kind: "error", error: errorMessage(error) } }) },
    )
    return () => { live = false }
  }, [client, id])
  if (client === null || id === null) return null
  if (state?.client === client && state.id === id) return state.loaded
  const known = knownCommitDetail(client, id)
  return known ? { kind: "ready", value: known } : { kind: "loading" }
}

/** "Open on github.com", for the code host `url` is on. */
export function openOnLabel(url: string): string {
  return `Open on ${new URL(url).host}`
}

function openOnHost(url: string) {
  window.open(url, "_blank", "noopener")
}

export function OpenOnHostButton({ url, className }: { url: string; className?: string }) {
  return <Button variant="outline" size="xs" className={className} onClick={() => openOnHost(url)}><ExternalLinkIcon />{openOnLabel(url)}</Button>
}

/** The commit menu's way to its page on the code host, once its detail says
 * where that is. A repository without a hosted remote has none. */
export function OpenOnHostItem({ client, id }: { client: Client; id: string }) {
  const detail = useCommitDetail(client, id)
  const url = detail?.kind === "ready" ? detail.value.web_url : null
  return url && <ContextMenuItem onSelect={() => openOnHost(url)}>{openOnLabel(url)}</ContextMenuItem>
}
