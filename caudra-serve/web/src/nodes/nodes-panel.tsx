import { useEffect, useState, type FormEvent } from "react"
import { CircleAlertIcon, CloudOffIcon, InfoIcon, MonitorIcon, NetworkIcon, OctagonXIcon, PauseIcon, PencilIcon, UnlinkIcon } from "lucide-react"

import { ConfirmAction, DangerZone, type ConfirmActionProps } from "#web/components/surfaces/confirm-action"
import { DetailList, DetailRow, DetailSection } from "#web/components/surfaces/details"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { ListCard, RowMenu, type RowAction } from "#web/components/surfaces/list-card"
import { Notice } from "#web/components/surfaces/notice"
import { PanelHeader } from "#web/components/surfaces/panel-header"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { Sheet, SheetBody, SheetContent, SheetFooter } from "#web/components/ui/sheet"
import type { PanelSheet } from "#web/devices/devices-panel"
import { useFocusReturn } from "#web/hooks/use-focus-return"
import { formatTime } from "@/devices/text"
import { TUI_GRANT, type LinkedNode, type NodeInstance, type NodePolicy } from "@/nodes/api"
import { routeDetail, routeLabel, type Route } from "@/lib/route"
import { PairDialog } from "#web/nodes/pair-dialog"
import type { ProcessKind } from "@/events/stream"
import { OFFLINE, ONLINE, PAUSED, useApp } from "@/store"

export const NODES_DETAIL = "Caudra processes linked to this server, whose sessions show here as its own do."
export const NO_NODES = "No node is linked. Pair one to work with its sessions here."
export const UNAVAILABLE = "This server links no processes now."
export const THIS_MACHINE = "This machine"
export { OFFLINE, ONLINE, PAUSED }
export const REVOKED = "Revoked"
export const REVOKE_DETAIL =
  "Its links and sockets close, and it cannot link again, even with a new invitation. Its sessions keep running where it runs."
export const TUI_ACCESS = "Its TUI can open sessions through this server"
export const PROCESS_KINDS: Record<ProcessKind, string> = { tui: "Terminal UI", headless: "Headless", server: "Server" }

/** How the instance's Caudra differs from the hub's, or null when it runs the same. */
export function versionSkew(instance: Pick<NodeInstance, "app_version">, hubVersion: string | null): string | null {
  return hubVersion === null || instance.app_version === hubVersion ? null : `Server runs ${hubVersion}`
}

function count(total: number, noun: string, nouns = `${noun}s`): string {
  return `${total} ${total === 1 ? noun : nouns}`
}

function nodeActions(label: string): string {
  return `Actions for ${label}`
}

function paired(node: LinkedNode): boolean {
  return node.kind === "remote" && node.revoked_at === null
}

/** When the node paired, was last seen, and was revoked, as far as the hub knows. */
function history(node: LinkedNode): string {
  const told = [
    node.created_at !== null && `Paired ${formatTime(node.created_at)}`,
    !node.online && node.last_seen !== null && `Last seen ${formatTime(node.last_seen)}`,
    node.revoked_at !== null && `${REVOKED} ${formatTime(node.revoked_at)}`,
  ].filter((part) => part !== false)
  return told.length > 0 ? told.join(" · ") : THIS_MACHINE
}

function Reach({ node }: { node: LinkedNode }) {
  if (node.revoked_at !== null) return <StatusPill size="sm" tone="error" icon={OctagonXIcon} label={REVOKED} title={`${REVOKED} ${formatTime(node.revoked_at)}`} />
  if (node.online) return <StatusPill size="sm" tone="ok" live label={ONLINE} />
  return <StatusPill size="sm" icon={CloudOffIcon} label={OFFLINE} title={node.last_seen === null ? undefined : `Last seen ${formatTime(node.last_seen)}`} />
}

/** Since when the route was taken, beside how it runs. */
export function connectionText(route: Route): string {
  return `${routeDetail(route)}, since ${formatTime(route.since)}`
}

/** The labels of `node`'s instances' routes, each once. */
function nodeRouteLabels(node: LinkedNode): string[] {
  return [...new Set(node.instances.flatMap(({ route }) => (route ? [routeLabel(route)] : [])))]
}

function Instance({ node, instance }: { node: LinkedNode; instance: NodeInstance }) {
  const skew = useApp((state) => versionSkew(instance, state.info?.version ?? null))
  const tabs = useApp((state) => Object.values(state.statuses).filter((status) => status.held_by?.node === node.id && status.held_by.instance === instance.instance).length)
  return (
    <li className="flex flex-col gap-2 rounded-lg border p-2.5" data-testid="node-instance" data-instance-id={instance.instance}>
      <div className="flex flex-wrap items-center gap-2 text-sm">
        <span className="font-medium">{PROCESS_KINDS[instance.process_kind]}</span>
        {instance.route && <StatusPill size="sm" label={routeLabel(instance.route)} title={routeDetail(instance.route)} data-testid="instance-route" />}
        {instance.policy.paused && <StatusPill size="sm" tone="warn" icon={PauseIcon} label={PAUSED} />}
        {skew && <StatusPill size="sm" tone="warn" icon={CircleAlertIcon} label={skew} />}
      </div>
      <DetailList>
        <DetailRow name="Process">PID {instance.pid}</DetailRow>
        <DetailRow name="Sessions">{count(tabs, "session")}</DetailRow>
        <DetailRow name="Version">Caudra {instance.app_version}</DetailRow>
        <DetailRow name="Linked">{formatTime(instance.linked_at)}</DetailRow>
        {instance.route && <DetailRow name="Connection" testId="node-connection">{connectionText(instance.route)}</DetailRow>}
      </DetailList>
      <Policy policy={instance.policy} />
    </li>
  )
}

function Policy({ policy }: { policy: NodePolicy }) {
  return (
    <DetailList testId="node-policy">
      <DetailRow name="Roots">{policy.roots.length ? policy.roots.join(", ") : "None"}</DetailRow>
      <DetailRow name="New sessions">{policy.allow_new_sessions ? "Allowed" : "Not allowed"}</DetailRow>
      <DetailRow name="Permission cap">{policy.max_permission_mode}</DetailRow>
      <DetailRow name="Services">{policy.services.length ? policy.services.join(", ") : "None"}</DetailRow>
    </DetailList>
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
    <form className="mt-2 flex gap-2" onSubmit={(event) => void submit(event)} data-testid="rename-node-form">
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

function RevokeNode({ node, ...props }: { node: LinkedNode } & Pick<ConfirmActionProps, "open" | "onOpenChange" | "children">) {
  const revoke = useApp((state) => state.revokeNode)
  return <ConfirmAction title={`Revoke ${node.label}?`} detail={REVOKE_DETAIL} confirm="Revoke" onConfirm={() => void revoke(node.id)} testId="confirm-revoke-node" {...props} />
}

function TuiAccess({ node }: { node: LinkedNode }) {
  const grant = useApp((state) => state.grantNodeTui)
  return (
    <label className="flex min-h-11 items-center gap-2 text-sm">
      <input
        type="checkbox"
        className="size-4 accent-primary"
        checked={node.scopes.includes(TUI_GRANT)}
        onChange={(event) => void grant(node.id, event.target.checked)}
        data-testid="node-tui-grant"
      />
      {TUI_ACCESS}
    </label>
  )
}

function NodeCard({ node, onDetails }: { node: LinkedNode; onDetails: () => void }) {
  const skew = useApp((state) => node.instances.map((instance) => versionSkew(instance, state.info?.version ?? null)).find((shown) => shown !== null) ?? null)
  const [renaming, setRenaming] = useState(false)
  const [revoking, setRevoking] = useState(false)
  const actions: RowAction[] = [
    { label: "Details…", icon: InfoIcon, onSelect: onDetails, movesFocus: true },
    ...(paired(node)
      ? [
          { label: "Rename", icon: PencilIcon, onSelect: () => setRenaming(true), movesFocus: true, testId: "rename-node" },
          { label: "Revoke…", icon: UnlinkIcon, onSelect: () => setRevoking(true), destructive: true, movesFocus: true, testId: "revoke-node" },
        ]
      : []),
  ]
  return (
    <ListCard
      icon={node.kind === "local" ? MonitorIcon : NetworkIcon}
      title={<span data-testid="node-label">{node.label}</span>}
      onOpen={onDetails}
      data-testid="node-card"
      data-node-id={node.id}
      pills={
        <>
          {node.kind === "local" && <StatusPill size="sm" label={THIS_MACHINE} />}
          <Reach node={node} />
          {node.online && nodeRouteLabels(node).map((label) => <StatusPill key={label} size="sm" label={label} data-testid="node-route" />)}
          {node.instances.some((instance) => instance.policy.paused) && <StatusPill size="sm" tone="warn" icon={PauseIcon} label={PAUSED} />}
          {skew && <StatusPill size="sm" tone="warn" icon={CircleAlertIcon} label={skew} data-testid="version-skew" />}
        </>
      }
      meta={
        <span data-testid="node-sessions">
          {count(node.sessions.total, "session")}
          {node.sessions.offline > 0 && `, ${node.sessions.offline} offline`}
          {node.instances.length > 0 && ` · ${count(node.instances.length, "process", "processes")}`}
        </span>
      }
      menu={<RowMenu label={nodeActions(node.label)} actions={actions} />}
    >
      {renaming && <Rename node={node} done={() => setRenaming(false)} />}
      <RevokeNode node={node} open={revoking} onOpenChange={setRevoking} />
    </ListCard>
  )
}

/** A node's processes with their policies, its TUI access, and its revocation. */
function NodeDetails({ node, onOpenChange }: { node: LinkedNode | undefined; onOpenChange: (open: boolean) => void }) {
  const returnFocus = useFocusReturn(node !== undefined)
  return (
    <Dialog open={node !== undefined} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-md" onCloseAutoFocus={returnFocus} data-testid="node-details">
        {node && (
          <>
            <DialogHeader>
              <div className="flex flex-wrap items-center gap-2">
                <DialogTitle>{node.label}</DialogTitle>
                <Reach node={node} />
              </div>
              <DialogDescription>{history(node)}</DialogDescription>
            </DialogHeader>
            <DialogBody className="flex flex-col gap-5">
              {node.instances.length > 0 && (
                <DetailSection title="Processes">
                  <ul className="flex flex-col gap-2">
                    {node.instances.map((instance) => (
                      <Instance key={instance.instance} node={node} instance={instance} />
                    ))}
                  </ul>
                </DetailSection>
              )}
              {paired(node) && (
                <DetailSection title="Access">
                  <TuiAccess node={node} />
                </DetailSection>
              )}
            </DialogBody>
            <DangerZone>
              {paired(node) && (
                <RevokeNode node={node}>
                  <Button size="sm" variant="outline" className="text-destructive hover:text-destructive" data-testid="node-details-revoke">
                    <UnlinkIcon />
                    Revoke
                  </Button>
                </RevokeNode>
              )}
            </DangerZone>
          </>
        )}
      </DialogContent>
    </Dialog>
  )
}

export function NodeList() {
  const listing = useApp((state) => state.nodeListing)
  const error = useApp((state) => state.nodesError)
  const [shown, setShown] = useState<string | null>(null)
  const nodes = listing?.kind === "listed" ? listing.nodes : []
  return (
    <SheetBody className="flex flex-col gap-3">
      {listing?.kind === "unavailable" && (
        <Notice tone="warning" role="alert" data-testid="nodes-unavailable">
          <p className="font-medium">{UNAVAILABLE}</p>
          <p className="whitespace-pre-wrap">{listing.reason}</p>
        </Notice>
      )}
      {error && <Notice tone="danger" role="alert" data-testid="nodes-error">{error}</Notice>}
      {listing?.kind === "listed" && nodes.length === 0 && <EmptyState icon={NetworkIcon}>{NO_NODES}</EmptyState>}
      {nodes.length > 0 && (
        <ul className="flex flex-col gap-2">
          {nodes.map((node) => (
            <NodeCard key={node.id} node={node} onDetails={() => setShown(node.id)} />
          ))}
        </ul>
      )}
      <NodeDetails node={nodes.find((node) => node.id === shown)} onOpenChange={(open) => { if (!open) setShown(null) }} />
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
        <PanelHeader title="Nodes" topic="nodes" description={NODES_DETAIL} />
        <NodeList />
        <SheetFooter>
          <PairDialog />
        </SheetFooter>
      </SheetContent>
    </Sheet>
  )
}
