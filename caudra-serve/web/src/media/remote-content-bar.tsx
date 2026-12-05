import { ShieldOffIcon } from "lucide-react"

import { Popover, PopoverContent, PopoverDescription, PopoverHeader, PopoverTitle, PopoverTrigger } from "#web/components/ui/popover"
import type { RemoteContentState } from "./remote-content"

export const LOAD_REMOTE = "Load remote content"
export const ALWAYS_REMOTE = "Always for this file"
export const BLOCK_REMOTE = "Block again"
export const REMOTE_ALLOWED_FILE = "Remote content is allowed for this file"
export const REMOTE_ALLOWED_VIEW = "Remote content is allowed for this view"
export const FETCH_BLOCKED = "This page tried to fetch data. Previews block network requests."
const SHOWN_HOSTS = 2

/** What a view of a file blocked: remote items, the hosts they came from, and network requests. */
export type BlockedContent = { blocked: number; hosts: readonly string[]; fetch: number }
type RemoteChoices = Pick<RemoteContentState, "allowed" | "remembered" | "busy" | "error" | "loadOnce" | "always" | "block">

export function blockedText(blocked: number, hosts: readonly string[]): string {
  const more = hosts.length - SHOWN_HOSTS
  const from = hosts.length > 0 ? ` from ${hosts.slice(0, SHOWN_HOSTS).join(", ")}${more > 0 ? ` (+${more} more)` : ""}` : ""
  return `Remote content blocked: ${blocked} ${blocked === 1 ? "item" : "items"}${from}. Loading it tells those servers you opened this file.`
}

/** Above a file's view, as a mail client shows it: what the view blocked from remote servers, and
 * the choice to load it, here or always for the file. */
export function RemoteContentBar({ blocked, hosts, fetch, remote }: BlockedContent & { remote: RemoteChoices }) {
  if ((blocked === 0 || remote.allowed) && fetch === 0 && !remote.error) return null
  return (
    <div className="media-remote-bar" role="status">
      {blocked > 0 && !remote.allowed && (
        <div className="flex flex-wrap items-center gap-2">
          <p className="min-w-0 flex-1">{blockedText(blocked, hosts)}</p>
          <button className="media-action border" disabled={remote.busy} onClick={remote.loadOnce}>
            {LOAD_REMOTE}
          </button>
          <button className="media-action border" disabled={remote.busy} onClick={remote.always}>
            {ALWAYS_REMOTE}
          </button>
        </div>
      )}
      {fetch > 0 && <p className="text-muted-foreground">{FETCH_BLOCKED}</p>}
      {remote.error && <p className="text-destructive">{remote.error}</p>}
    </div>
  )
}

/** A toolbar shield while a view loads remote content, which tells why and blocks it again. */
export function RemoteContentShield({ remote }: { remote: RemoteChoices }) {
  if (!remote.allowed) return null
  const said = remote.remembered ? REMOTE_ALLOWED_FILE : REMOTE_ALLOWED_VIEW
  return (
    <Popover>
      <PopoverTrigger className="media-action" aria-label={said} title={said}>
        <ShieldOffIcon className="size-4" />
      </PopoverTrigger>
      <PopoverContent align="end" className="w-72 max-w-[calc(100vw-1rem)]">
        <PopoverHeader>
          <PopoverTitle>{said}</PopoverTitle>
          <PopoverDescription className="text-xs">Servers it loads from can tell you opened this file.</PopoverDescription>
        </PopoverHeader>
        <button className="media-action border" disabled={remote.busy} onClick={remote.block}>
          {BLOCK_REMOTE}
        </button>
      </PopoverContent>
    </Popover>
  )
}
