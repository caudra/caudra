import { useEffect, useState, type FormEvent } from "react"

import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
  AlertDialogTrigger,
} from "#web/components/ui/alert-dialog"
import { Badge } from "#web/components/ui/badge"
import { Button } from "#web/components/ui/button"
import { Input } from "#web/components/ui/input"
import {
  Sheet,
  SheetBody,
  SheetClose,
  SheetContent,
  SheetDescription,
  SheetFooter,
  SheetHeader,
  SheetTitle,
} from "#web/components/ui/sheet"
import { HelpButton } from "#web/docs/help-button"
import type { PanelSheet } from "#web/devices/devices-panel"
import { formatTime } from "@/devices/text"
import { TUI_GRANT, type LinkedNode, type NodeInstance, type NodePolicy } from "@/nodes/api"
import { PairDialog } from "#web/nodes/pair-dialog"
import type { ProcessKind } from "@/events/stream"
import { OFFLINE, ONLINE, PAUSED, useApp } from "@/store"

export const NODES_DETAIL =
  "Caudra processes linked to this server. Their sessions, projects, files, and terminals show here as the server's own do."
export const NO_NODES = "No node is linked. Pair one to work with its sessions here."
export const UNAVAILABLE = "This server links no processes now."
export const THIS_MACHINE = "This machine"
export { OFFLINE, ONLINE, PAUSED }
export const REVOKE_DETAIL =
  "Its links and sockets close, and it cannot link again, even with a new invitation. Its sessions keep running where it runs."
export const TUI_ACCESS = "Its TUI can open sessions through this server"
export const PROCESS_KINDS: Record<ProcessKind, string> = { tui: "Terminal UI", headless: "Headless", server: "Server" }

/** How the instance's Caudra differs from the hub's, or null when it runs the same. */
export function versionSkew(instance: Pick<NodeInstance, "app_version">, hubVersion: string | null): string | null {
  return hubVersion === null || instance.app_version === hubVersion ? null : `Server runs ${hubVersion}`
}

function count(total: number, noun: string): string {
  return `${total} ${noun}${total === 1 ? "" : "s"}`
}

function Instance({ node, instance }: { node: LinkedNode; instance: NodeInstance }) {
  const skew = useApp((state) => versionSkew(instance, state.info?.version ?? null))
  const tabs = useApp((state) => Object.values(state.statuses).filter((status) => status.held_by?.node === node.id && status.held_by.instance === instance.instance).length)
  return (
    <li className="flex flex-wrap items-center gap-x-2 text-xs" data-testid="node-instance" data-instance-id={instance.instance}>
      <span className="font-medium">{PROCESS_KINDS[instance.process_kind]}</span>
      <span>PID {instance.pid}</span>
      <span>{count(tabs, "session")}</span>
      <span className="text-muted-foreground">Caudra {instance.app_version}</span>
      {skew && (
        <Badge variant="outline" className="text-amber-600 dark:text-amber-400" data-testid="version-skew">
          {skew}
        </Badge>
      )}
      <span className="text-muted-foreground">linked {formatTime(instance.linked_at)}</span>
      {instance.policy.paused && <Badge variant="outline">{PAUSED}</Badge>}
      <div className="w-full py-2"><Policy policy={instance.policy} /></div>
    </li>
  )
}

function Policy({ policy }: { policy: NodePolicy }) {
  return (
    <dl className="grid grid-cols-[auto_1fr] gap-x-3 text-xs" data-testid="node-policy">
      <dt className="text-muted-foreground">Roots</dt>
      <dd className="break-all">{policy.roots.length ? policy.roots.join(", ") : "None"}</dd>
      <dt className="text-muted-foreground">New sessions</dt>
      <dd>{policy.allow_new_sessions ? "Allowed" : "Not allowed"}</dd>
      <dt className="text-muted-foreground">Permission cap</dt>
      <dd>{policy.max_permission_mode}</dd>
      <dt className="text-muted-foreground">Services</dt>
      <dd>{policy.services.length ? policy.services.join(", ") : "None"}</dd>
    </dl>
  )
}

function Rename({ node, done }: { node: LinkedNode; done: () => void }) {
  const rename = useApp((state) => state.renameNode)
  const [label, setLabel] = useState(node.label)
  const submit = async (event: FormEvent) => {
    event.preventDefault()
    if (await rename(node.id, label)) done()
  }
  return (
    <form className="flex gap-2" onSubmit={(event) => void submit(event)} data-testid="rename-node-form">
      <Input value={label} onChange={(event) => setLabel(event.target.value)} aria-label="Node name" autoFocus />
      <Button size="sm" type="submit" disabled={label.trim() === ""}>
        Save
      </Button>
      <Button size="sm" type="button" variant="ghost" onClick={done}>
        Cancel
      </Button>
    </form>
  )
}

function Revoke({ node }: { node: LinkedNode }) {
  const revoke = useApp((state) => state.revokeNode)
  return (
    <AlertDialog>
      <AlertDialogTrigger asChild>
        <Button size="sm" variant="outline" data-testid="revoke-node">
          Revoke
        </Button>
      </AlertDialogTrigger>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>Revoke {node.label}?</AlertDialogTitle>
          <AlertDialogDescription>{REVOKE_DETAIL}</AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel>Cancel</AlertDialogCancel>
          <AlertDialogAction variant="destructive" onClick={() => void revoke(node.id)} data-testid="confirm-revoke-node">
            Revoke
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  )
}

function TuiAccess({ node }: { node: LinkedNode }) {
  const grant = useApp((state) => state.grantNodeTui)
  return (
    <label className="flex min-h-11 items-center gap-2 text-xs">
      <input
        type="checkbox"
        checked={node.scopes.includes(TUI_GRANT)}
        onChange={(event) => void grant(node.id, event.target.checked)}
        data-testid="node-tui-grant"
      />
      {TUI_ACCESS}
    </label>
  )
}

function Reach({ node }: { node: LinkedNode }) {
  if (node.revoked_at !== null) {
    return <Badge variant="destructive">Revoked {formatTime(node.revoked_at)}</Badge>
  }
  if (node.online) {
    return <Badge variant="secondary">{ONLINE}</Badge>
  }
  return (
    <Badge variant="outline">
      {node.last_seen === null ? OFFLINE : `${OFFLINE}, last seen ${formatTime(node.last_seen)}`}
    </Badge>
  )
}

function NodeCard({ node }: { node: LinkedNode }) {
  const [renaming, setRenaming] = useState(false)
  const paired = node.kind === "remote" && node.revoked_at === null
  return (
    <li className="flex flex-col gap-2 rounded-lg border p-3" data-testid="node-card" data-node-id={node.id}>
      <div className="flex flex-wrap items-center gap-2">
        <span className="font-medium" data-testid="node-label">
          {node.label}
        </span>
        {node.kind === "local" && <Badge variant="secondary">{THIS_MACHINE}</Badge>}
        <Reach node={node} />
      </div>
      {node.instances.length > 0 && (
        <ul className="flex flex-col gap-1">
          {node.instances.map((instance) => (
            <Instance key={instance.instance} node={node} instance={instance} />
          ))}
        </ul>
      )}
      <p className="text-xs text-muted-foreground" data-testid="node-sessions">
        {count(node.sessions.total, "session")}
        {node.sessions.offline > 0 && `, ${node.sessions.offline} offline`}
        {node.created_at !== null && ` · paired ${formatTime(node.created_at)}`}
      </p>
      {paired &&
        (renaming ? (
          <Rename node={node} done={() => setRenaming(false)} />
        ) : (
          <div className="flex gap-2">
            <Button size="sm" variant="outline" onClick={() => setRenaming(true)} data-testid="rename-node">
              Rename
            </Button>
            <Revoke node={node} />
          </div>
        ))}
      {paired && <TuiAccess node={node} />}
    </li>
  )
}

export function NodeList() {
  const listing = useApp((state) => state.nodeListing)
  const error = useApp((state) => state.nodesError)
  return (
    <SheetBody className="flex flex-col gap-3">
      {listing?.kind === "unavailable" && (
        <div role="alert" className="flex flex-col gap-1 text-sm" data-testid="nodes-unavailable">
          <p className="font-medium">{UNAVAILABLE}</p>
          <p className="whitespace-pre-wrap text-muted-foreground">{listing.reason}</p>
        </div>
      )}
      {error && (
        <p role="alert" className="text-xs text-destructive" data-testid="nodes-error">
          {error}
        </p>
      )}
      {listing?.kind === "listed" && listing.nodes.length === 0 && <p className="text-muted-foreground">{NO_NODES}</p>}
      {listing?.kind === "listed" && listing.nodes.length > 0 && (
        <ul className="flex flex-col gap-3">
          {listing.nodes.map((node) => (
            <NodeCard key={node.id} node={node} />
          ))}
        </ul>
      )}
    </SheetBody>
  )
}

/** The nodes linked to the server, read fresh each time it opens. */
export function NodesPanel({ open, onOpenChange, onCloseAutoFocus }: PanelSheet) {
  const refresh = useApp((state) => state.refreshNodes)
  useEffect(() => {
    if (open) void refresh()
  }, [open, refresh])
  return (
    <Sheet open={open} onOpenChange={onOpenChange}>
      <SheetContent className="sm:max-w-lg" onCloseAutoFocus={onCloseAutoFocus}>
        <SheetHeader>
          <div className="flex items-center gap-1">
            <SheetTitle>Nodes</SheetTitle>
            <SheetClose asChild>
              <HelpButton topic="nodes" label="Nodes" />
            </SheetClose>
          </div>
          <SheetDescription>{NODES_DETAIL}</SheetDescription>
        </SheetHeader>
        <NodeList />
        <SheetFooter>
          <PairDialog />
        </SheetFooter>
      </SheetContent>
    </Sheet>
  )
}
