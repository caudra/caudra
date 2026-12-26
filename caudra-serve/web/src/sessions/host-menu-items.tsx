import { CirclePauseIcon, PlayIcon, RotateCwIcon, type LucideIcon } from "lucide-react"
import { DropdownMenu } from "radix-ui"
import { useEffect } from "react"
import { toast } from "sonner"

import { nodeOf, SELF_NODE } from "@/lib/node"
import type { ListedSession } from "@/sessions/api"
import { HOST_ACTED, HOST_ACTIONS, forcedHostAction, hostActions, hostDetails, hostLabel, OLDER_BUILD, olderBuild, type ForcedHostAction, type HostAction } from "@/sessions/hosts"
import { ForceHost } from "#web/session-hosts/force-host"
import { actionFailed } from "#web/sessions/session-row"
import { sessionHostOf, useApp } from "@/store"

const ICONS: Record<HostAction, LucideIcon> = { start: PlayIcon, stop: CirclePauseIcon, restart: RotateCwIcon }
const HOST = "Session host"

/** Acts on the host of `sessionId`, and toasts what became of it. */
function useHostAction(sessionId: string): (action: HostAction, force?: boolean) => void {
  const actOn = useApp((state) => state.actOnSessionHosts)
  return (action, force) =>
    void actOn({ action, session: sessionId, force })
      .then((results) => {
        const refused = results.find((result) => result.session === sessionId)?.error
        if (refused === undefined) toast.success(HOST_ACTED[action])
        else toast.error(refused)
      })
      .catch(actionFailed)
}

/** Asks before `action`, chosen in the menu that has closed since, cancels the session's work. */
export function ForceSessionHost({ session, action, close }: { session: ListedSession; action: ForcedHostAction; close: () => void }) {
  const act = useHostAction(session.id)
  return <ForceHost action={action} force={() => act(action, true)} close={close} />
}

/** A session row's menu items for its host: what it runs, and Start, Stop or
 * Restart, which `force` takes over for a busy host. A saved local session open nowhere may start in a host of its own
 * while the server runs them. Nothing shows where the server runs no hosts. */
export function HostMenuItems({ session, itemClass, force }: { session: ListedSession; itemClass: string; force: (action: ForcedHostAction) => void }) {
  const listing = useApp((state) => state.sessionHosts)
  const host = useApp((state) => sessionHostOf(state, session.id))
  const unowned = useApp((state) => state.statuses[session.id]?.holder == null)
  const act = useHostAction(session.id)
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
  const choose = (action: HostAction) => {
    const forced = forcedHostAction(host, action)
    if (forced === null) act(action)
    else force(forced)
  }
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
          <DropdownMenu.Item key={action} className={itemClass} disabled={!allowed[action]} onSelect={() => choose(action)} data-testid={`menu-host-${action}`}>
            <Icon aria-hidden />
            {HOST_ACTIONS[action]}
          </DropdownMenu.Item>
        )
      })}
    </>
  )
}
