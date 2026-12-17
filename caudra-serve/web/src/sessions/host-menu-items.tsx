import { CirclePauseIcon, PlayIcon, RotateCwIcon, type LucideIcon } from "lucide-react"
import { DropdownMenu } from "radix-ui"
import { useEffect } from "react"
import { toast } from "sonner"

import { nodeOf, SELF_NODE } from "@/lib/node"
import type { ListedSession } from "@/sessions/api"
import { HOST_ACTED, HOST_ACTIONS, hostActions, hostDetails, hostLabel, OLDER_BUILD, olderBuild, type HostAction } from "@/sessions/hosts"
import { actionFailed } from "#web/sessions/session-row"
import { sessionHostOf, useApp } from "@/store"

const ICONS: Record<HostAction, LucideIcon> = { start: PlayIcon, stop: CirclePauseIcon, restart: RotateCwIcon }
const HOST = "Session host"

/** A session row's menu items for its host: what it runs, and Start, Stop or
 * Restart. A saved local session open nowhere may start in a host of its own
 * while the server runs them. Nothing shows where the server runs no hosts. */
export function HostMenuItems({ session, itemClass }: { session: ListedSession; itemClass: string }) {
  const listing = useApp((state) => state.sessionHosts)
  const host = useApp((state) => sessionHostOf(state, session.id))
  const unowned = useApp((state) => state.statuses[session.id]?.holder == null)
  const actOn = useApp((state) => state.actOnSessionHosts)
  const refresh = useApp((state) => state.refreshSessionHosts)
  useEffect(() => {
    void refresh()
  }, [refresh])
  if (listing === null) return null
  const adoptable = host === null && listing.enabled && unowned && nodeOf(session) === SELF_NODE
  if (host === null && !adoptable) return null
  const allowed = hostActions(host)
  const actions: HostAction[] = host?.state === "running" ? ["stop", "restart"] : ["start"]
  const details = host === null ? null : [hostLabel(host), hostDetails(host), olderBuild(listing, host) ? OLDER_BUILD : null].filter((part) => part !== null).join(" · ")
  const act = (action: HostAction) =>
    void actOn({ action, session: session.id })
      .then((results) => {
        const refused = results.find((result) => result.session === session.id)?.error
        if (refused === undefined) toast.success(HOST_ACTED[action])
        else toast.error(refused)
      })
      .catch(actionFailed)
  return (
    <>
      <DropdownMenu.Separator className="my-1 h-px bg-border" />
      {details !== null && (
        <DropdownMenu.Label className="px-3 py-1 text-xs text-muted-foreground" data-testid="host-details">
          {`${HOST}: ${details}`}
        </DropdownMenu.Label>
      )}
      {actions.map((action) => {
        const Icon = ICONS[action]
        return (
          <DropdownMenu.Item key={action} className={itemClass} disabled={!allowed[action]} onSelect={() => act(action)} data-testid={`menu-host-${action}`}>
            <Icon aria-hidden />
            {HOST_ACTIONS[action]}
          </DropdownMenu.Item>
        )
      })}
    </>
  )
}
